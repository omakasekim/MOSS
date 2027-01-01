//! What the keyboard, the pointer, and fingers do.

use crate::{
    bindings::{console, Action},
    config::TRANSFORMS,
    grabs::Drag,
    handlers::wayland::{BackendRequest, WaylandState},
};
use moss_ipc::Command;
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent,
        GestureEndEvent, GesturePinchUpdateEvent as _, GestureSwipeUpdateEvent as _, InputBackend,
        InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
        PointerMotionEvent, TouchEvent, TouchSlot,
    },
    input::{
        keyboard::{FilterResult, Keycode},
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
            RelativeMotionEvent,
        },
        touch::{DownEvent, MotionEvent as TouchMotion, UpEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Size, SERIAL_COUNTER},
    wayland::{
        compositor::get_parent,
        pointer_constraints::{with_pointer_constraint, PointerConstraint},
    },
};

// Linux input-event codes.
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;

/// How far one notch of a mouse wheel scrolls, in logical pixels.
const WHEEL_STEP: f64 = 15.0;

enum KeyOutcome {
    Nothing,
    Run(Action),
    Console(i32),
}

impl WaylandState {
    /// A key with its XKB keycode, which is 8 higher than the input-event code.
    pub fn key(&mut self, code: Keycode, key_state: KeyState, time: u32) {
        self.note_activity();
        let keyboard = self.keyboard.clone();
        let serial = SERIAL_COUNTER.next_serial();
        let outcome = keyboard.input(
            self,
            code,
            key_state,
            serial,
            time,
            |state, modifiers, key| {
                if key_state == KeyState::Released {
                    // The release belongs to the press, even when Super is let go first.
                    let held = state.held_bindings.iter().position(|held| *held == code);
                    return match held {
                        Some(index) => {
                            state.held_bindings.remove(index);
                            FilterResult::Intercept(KeyOutcome::Nothing)
                        }
                        None => FilterResult::Forward,
                    };
                }
                let plain = key.raw_syms();
                let outcome = if let Some(number) = console(modifiers, &plain, key.modified_sym()) {
                    KeyOutcome::Console(number)
                } else {
                    let latin = key.raw_latin_sym_or_raw_current_sym();
                    let action = state.bindings.action(modifiers, &plain, latin);
                    match action {
                        // Behind the lock, the only thing to start is another locker.
                        Some(action) if state.lock.is_locked() => match action {
                            Action::Command(Command::Lock) => KeyOutcome::Run(action.clone()),
                            _ => return FilterResult::Forward,
                        },
                        Some(action) => KeyOutcome::Run(action.clone()),
                        None => return FilterResult::Forward,
                    }
                };
                // A key that runs a binding is not typed into the focused window as well.
                state.held_bindings.push(code);
                FilterResult::Intercept(outcome)
            },
        );
        match outcome {
            Some(KeyOutcome::Run(action)) => self.run_action(action),
            Some(KeyOutcome::Console(number)) => self
                .backend_requests
                .push(BackendRequest::SwitchConsole(number)),
            Some(KeyOutcome::Nothing) | None => {}
        }
    }

    fn run_action(&mut self, action: Action) {
        let spawn = match action {
            Action::Terminal => self.layout.terminal.clone(),
            Action::Launcher => self.layout.launcher.clone(),
            Action::Command(Command::Spawn(command)) => command,
            Action::Command(Command::ReloadConfig) => {
                match crate::config::Config::load() {
                    Ok(config) => {
                        let events = self.layout.reconfigure(&config);
                        self.layout.publish(&events);
                    }
                    Err(error) => eprintln!("moss: {error}"),
                }
                return;
            }
            Action::Command(command) => return self.run_command(&command),
        };
        if spawn.trim().is_empty() {
            return;
        }
        if let Err(error) = crate::process::spawn_shell(&spawn) {
            eprintln!("moss: could not spawn '{spawn}': {error}");
        }
    }

    // --- Pointer -------------------------------------------------------------------------

    /// A mouse or touchpad that has moved by this much.
    pub fn pointer_moved_by(
        &mut self,
        delta: Point<f64, Logical>,
        unaccelerated: Point<f64, Logical>,
        time_usec: u64,
    ) {
        let position = self.pointer.current_location() + delta;
        self.pointer_moved(position, delta, unaccelerated, time_usec);
    }

    /// A device that says where the pointer is, such as the one of a virtual machine.
    pub fn pointer_moved_to(&mut self, position: Point<f64, Logical>, time_usec: u64) {
        let delta = position - self.pointer.current_location();
        self.pointer_moved(position, delta, delta, time_usec);
    }

    fn pointer_moved(
        &mut self,
        position: Point<f64, Logical>,
        delta: Point<f64, Logical>,
        delta_unaccel: Point<f64, Logical>,
        time_usec: u64,
    ) {
        self.note_activity();
        self.cursor_away = false;
        let pointer = self.pointer.clone();
        let time = (time_usec / 1000) as u32;
        let mut position = self.clamp_to_outputs(position);
        let current = self.hit(pointer.current_location()).surface;
        pointer.relative_motion(
            self,
            current.clone(),
            &RelativeMotionEvent {
                delta,
                delta_unaccel,
                utime: time_usec,
            },
        );
        if let Some((surface, origin)) = &current {
            if pointer.current_focus().as_ref() == Some(surface) {
                match self.constrained(surface, *origin, position) {
                    Constrained::Free => {}
                    Constrained::Held => {
                        pointer.frame(self);
                        return;
                    }
                    Constrained::To(allowed) => position = allowed,
                }
            }
        }
        let hit = self.hit(position);
        pointer.motion(
            self,
            hit.surface,
            &MotionEvent {
                location: position,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
        self.activate_pointer_constraint();
        if self.config.general.focus_follows_mouse
            && !pointer.is_grabbed()
            && !self.lock.is_locked()
        {
            let focused = self.layout.focused_window().map(|window| window.id.clone());
            if let Some(id) = hit.window.filter(|id| Some(id) != focused.as_ref()) {
                if let Some(events) = self.layout.focus_window(&id) {
                    self.layout.publish(&events);
                }
            }
        }
        self.needs_redraw = true;
    }

    /// Where the pointer may go, if its surface holds it.
    fn constrained(
        &self,
        surface: &WlSurface,
        origin: Point<f64, Logical>,
        wanted: Point<f64, Logical>,
    ) -> Constrained {
        let pointer = self.pointer.clone();
        let inside = self
            .hit(wanted)
            .surface
            .is_some_and(|(under, _)| under == *surface);
        with_pointer_constraint(surface, &pointer, |constraint| {
            let Some(constraint) = constraint.filter(|constraint| constraint.is_active()) else {
                return Constrained::Free;
            };
            let in_region = |at: Point<f64, Logical>| {
                let region = constraint.region();
                region.is_none_or(|region| region.contains((at - origin).to_i32_floor()))
            };
            match &*constraint {
                PointerConstraint::Locked(_) => Constrained::Held,
                PointerConstraint::Confined(_) if inside && in_region(wanted) => Constrained::Free,
                PointerConstraint::Confined(_) => {
                    // Along an edge it still moves in the other direction.
                    let current = pointer.current_location();
                    let sliding = [
                        Point::from((wanted.x, current.y)),
                        Point::from((current.x, wanted.y)),
                    ];
                    let stays = |at: &Point<f64, Logical>| {
                        let under = self.hit(*at).surface;
                        under.is_some_and(|(under, _)| under == *surface) && in_region(*at)
                    };
                    match sliding.into_iter().find(stays) {
                        Some(at) => Constrained::To(at),
                        None => Constrained::Held,
                    }
                }
            }
        })
    }

    /// Lets the surface under the pointer hold it, if it has asked for that.
    pub fn activate_pointer_constraint(&mut self) {
        if self.lock.is_locked() {
            return;
        }
        let pointer = self.pointer.clone();
        let Some((surface, origin)) = self.hit(pointer.current_location()).surface else {
            return;
        };
        if pointer.current_focus().as_ref() != Some(&surface) {
            return;
        }
        // Only the window in use can take the pointer.
        let in_use = self
            .keyboard
            .current_focus()
            .is_some_and(|focus| Self::same_client(&focus, &surface));
        let at = pointer.current_location() - origin;
        with_pointer_constraint(&surface, &pointer, |constraint| {
            if let Some(constraint) = constraint {
                let within = constraint
                    .region()
                    .is_none_or(|region| region.contains(at.to_i32_floor()));
                if in_use && within && !constraint.is_active() {
                    constraint.activate();
                }
            }
        });
    }

    /// Updates what is under the pointer after windows have moved below it.
    pub fn refresh_pointer_focus(&mut self) {
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() {
            return;
        }
        let location = pointer.current_location();
        let under = self.hit(location).surface;
        if under.as_ref().map(|(surface, _)| surface) != pointer.current_focus().as_ref() {
            let time = self.time();
            pointer.motion(
                self,
                under,
                &MotionEvent {
                    location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            pointer.frame(self);
            if pointer.current_focus().is_none() {
                // Nobody is there to choose the cursor.
                self.cursor = smithay::input::pointer::CursorImageStatus::default_named();
                self.needs_redraw = true;
            }
        }
    }

    pub fn pointer_button(&mut self, button: u32, button_state: ButtonState, time: u32) {
        self.note_activity();
        let pointer = self.pointer.clone();
        let serial = SERIAL_COUNTER.next_serial();
        if button_state == ButtonState::Pressed && !self.lock.is_locked() {
            let location = pointer.current_location();
            let logo = self.keyboard.modifier_state().logo;
            if logo && !pointer.is_grabbed() {
                if let Some(drag) = self.grip(button, location) {
                    self.start_pointer_drag(drag, button, serial);
                }
            }
            if !pointer.is_grabbed() || self.popup_grab.is_some() {
                self.focus_at(location);
            }
        }
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state: button_state,
                serial,
                time,
            },
        );
        pointer.frame(self);
        self.needs_redraw = true;
    }

    /// Takes hold of the window under the pointer: to move it with the left button, or to
    /// resize it at the closest corner with the right one.
    fn grip(&mut self, button: u32, at: Point<f64, Logical>) -> Option<Drag> {
        let id = self.hit(at).window?;
        if let Some(events) = self.layout.focus_window(&id) {
            self.layout.publish(&events);
        }
        match button {
            BTN_LEFT => Drag::moving(self, &id, at),
            BTN_RIGHT => {
                let (x, y) = self.layout.window(&id)?.rect.center();
                let side = |position: f64, center: i32| {
                    if position < f64::from(center) {
                        -1
                    } else {
                        1
                    }
                };
                Drag::resizing(self, &id, at, (side(at.x, x), side(at.y, y)))
            }
            _ => None,
        }
    }

    /// Focuses what was clicked or touched.
    fn focus_at(&mut self, at: Point<f64, Logical>) {
        let hit = self.hit(at);
        let events = match &hit.window {
            Some(id) => self.layout.focus_window(id).unwrap_or_default(),
            None => self.layout.activate_output_at(at.x, at.y),
        };
        self.layout.publish(&events);
        self.layer_focus = hit
            .surface
            .filter(|_| hit.window.is_none())
            .map(|(surface, _)| {
                let mut root = surface;
                while let Some(parent) = get_parent(&root) {
                    root = parent;
                }
                root
            })
            .filter(|root| self.layer_takes_keys(root));
    }

    pub fn pointer_axis(&mut self, frame: AxisFrame) {
        self.note_activity();
        let pointer = self.pointer.clone();
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    // --- Touch ---------------------------------------------------------------------------

    pub fn touch_down(&mut self, slot: TouchSlot, location: Point<f64, Logical>, time: u32) {
        self.note_activity();
        self.cursor_away = true;
        self.needs_redraw = true;
        let touch = self.touch.clone();
        let under = self.hit(location).surface;
        self.dismiss_popups_unless(under.as_ref().map(|(surface, _)| surface));
        if !self.lock.is_locked() && !touch.is_grabbed() {
            self.focus_at(location);
            // The client must have the keyboard before it reacts, for example with a menu.
            self.refresh();
        }
        let serial = SERIAL_COUNTER.next_serial();
        touch.down(
            self,
            under,
            &DownEvent {
                slot,
                location,
                serial,
                time,
            },
        );
    }

    pub fn touch_motion(&mut self, slot: TouchSlot, location: Point<f64, Logical>, time: u32) {
        self.note_activity();
        let touch = self.touch.clone();
        let under = self.hit(location).surface;
        touch.motion(
            self,
            under,
            &TouchMotion {
                slot,
                location,
                time,
            },
        );
    }

    pub fn touch_up(&mut self, slot: TouchSlot, time: u32) {
        let touch = self.touch.clone();
        let serial = SERIAL_COUNTER.next_serial();
        touch.up(self, &UpEvent { slot, serial, time });
    }

    pub fn touch_frame(&mut self) {
        let touch = self.touch.clone();
        touch.frame(self);
    }

    pub fn touch_cancel(&mut self) {
        let touch = self.touch.clone();
        touch.cancel(self);
    }

    /// Where a position on a touch screen is. It belongs to the built-in screen, if there is
    /// one, as the device itself does not say.
    fn absolute_position<B: InputBackend>(
        &self,
        event: &impl AbsolutePositionEvent<B>,
    ) -> Point<f64, Logical> {
        let built_in = |name: &str| ["eDP", "LVDS", "DSI"].iter().any(|k| name.starts_with(k));
        let outputs = &self.layout.outputs;
        let index = outputs.iter().position(|output| built_in(&output.name));
        let output = &outputs[index.unwrap_or(0)];
        let rect = output.rect;
        let (width, height) = (f64::from(rect.width), f64::from(rect.height));
        let unit = Size::from((1_000_000, 1_000_000));
        let raw = event.position_transformed(unit);
        let (u, v) = (raw.x / 1e6, raw.y / 1e6);
        // A turned screen has its touch panel turned with it.
        let transform = self.config.output(&output.name).transform;
        let turned = TRANSFORMS.iter().position(|known| *known == transform);
        let (u, v) = match turned.unwrap_or(0) {
            1 => (1.0 - v, u),
            2 => (1.0 - u, 1.0 - v),
            3 => (v, 1.0 - u),
            4 => (1.0 - u, v),
            5 => (v, u),
            6 => (u, 1.0 - v),
            7 => (1.0 - v, 1.0 - u),
            _ => (u, v),
        };
        let position = (
            f64::from(rect.x) + u * width,
            f64::from(rect.y) + v * height,
        );
        self.clamp_to_outputs(position.into())
    }

    // --- Devices -------------------------------------------------------------------------

    pub fn process_input<B: InputBackend>(&mut self, event: InputEvent<B>) {
        let serial = || SERIAL_COUNTER.next_serial();
        let pointer = self.pointer.clone();
        match event {
            InputEvent::Keyboard { event } => {
                self.key(event.key_code(), event.state(), event.time_msec());
            }
            InputEvent::PointerMotion { event } => {
                self.pointer_moved_by(event.delta(), event.delta_unaccel(), event.time());
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let position = self.absolute_position(&event);
                self.pointer_moved_to(position, event.time());
            }
            InputEvent::PointerButton { event } => {
                self.pointer_button(event.button_code(), event.state(), event.time_msec());
            }
            InputEvent::PointerAxis { event } => self.pointer_axis(axis_frame::<B>(&event)),
            InputEvent::TouchDown { event } => {
                let position = self.absolute_position(&event);
                self.touch_down(event.slot(), position, event.time_msec());
            }
            InputEvent::TouchMotion { event } => {
                let position = self.absolute_position(&event);
                self.touch_motion(event.slot(), position, event.time_msec());
            }
            InputEvent::TouchUp { event } => self.touch_up(event.slot(), event.time_msec()),
            InputEvent::TouchFrame { .. } => self.touch_frame(),
            InputEvent::TouchCancel { .. } => self.touch_cancel(),
            InputEvent::GestureSwipeBegin { event } => {
                let event = GestureSwipeBeginEvent {
                    serial: serial(),
                    time: event.time_msec(),
                    fingers: event.fingers(),
                };
                pointer.gesture_swipe_begin(self, &event);
            }
            InputEvent::GestureSwipeUpdate { event } => {
                let event = GestureSwipeUpdateEvent {
                    time: event.time_msec(),
                    delta: event.delta(),
                };
                pointer.gesture_swipe_update(self, &event);
            }
            InputEvent::GestureSwipeEnd { event } => {
                let event = GestureSwipeEndEvent {
                    serial: serial(),
                    time: event.time_msec(),
                    cancelled: event.cancelled(),
                };
                pointer.gesture_swipe_end(self, &event);
            }
            InputEvent::GesturePinchBegin { event } => {
                let event = GesturePinchBeginEvent {
                    serial: serial(),
                    time: event.time_msec(),
                    fingers: event.fingers(),
                };
                pointer.gesture_pinch_begin(self, &event);
            }
            InputEvent::GesturePinchUpdate { event } => {
                let event = GesturePinchUpdateEvent {
                    time: event.time_msec(),
                    delta: event.delta(),
                    scale: event.scale(),
                    rotation: event.rotation(),
                };
                pointer.gesture_pinch_update(self, &event);
            }
            InputEvent::GesturePinchEnd { event } => {
                let event = GesturePinchEndEvent {
                    serial: serial(),
                    time: event.time_msec(),
                    cancelled: event.cancelled(),
                };
                pointer.gesture_pinch_end(self, &event);
            }
            InputEvent::GestureHoldBegin { event } => {
                let event = GestureHoldBeginEvent {
                    serial: serial(),
                    time: event.time_msec(),
                    fingers: event.fingers(),
                };
                pointer.gesture_hold_begin(self, &event);
            }
            InputEvent::GestureHoldEnd { event } => {
                let event = GestureHoldEndEvent {
                    serial: serial(),
                    time: event.time_msec(),
                    cancelled: event.cancelled(),
                };
                pointer.gesture_hold_end(self, &event);
            }
            // Drawing tablets and special switches have no meaning here.
            InputEvent::DeviceAdded { .. }
            | InputEvent::DeviceRemoved { .. }
            | InputEvent::TabletToolAxis { .. }
            | InputEvent::TabletToolProximity { .. }
            | InputEvent::TabletToolTip { .. }
            | InputEvent::TabletToolButton { .. }
            | InputEvent::SwitchToggle { .. }
            | InputEvent::Special(_) => {}
        }
    }
}

enum Constrained {
    Free,
    Held,
    To(Point<f64, Logical>),
}

fn axis_frame<B: InputBackend>(event: &B::PointerAxisEvent) -> AxisFrame {
    let source = event.source();
    let mut frame = AxisFrame::new(event.time_msec()).source(source);
    for axis in [Axis::Horizontal, Axis::Vertical] {
        let notches = event.amount_v120(axis);
        let amount = event
            .amount(axis)
            .or_else(|| notches.map(|notches| notches / 120.0 * WHEEL_STEP))
            .unwrap_or(0.0);
        if amount != 0.0 {
            frame = frame
                .relative_direction(axis, event.relative_direction(axis))
                .value(axis, amount);
            if let Some(notches) = notches {
                frame = frame.v120(axis, notches as i32);
            }
        } else if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
            // The fingers were lifted, which lets lists coast to a halt.
            frame = frame.stop(axis);
        }
    }
    frame
}
