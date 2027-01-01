//! The locked screen, and what happens when nobody is there.
//!
//! A locker is an ordinary program that speaks ext-session-lock-v1 and checks the password.
//! MOSS never sees it. While the screen is locked, only the locker's surfaces are drawn and
//! get input. If the locker dies, the screen stays locked and black until another one starts.

use crate::{
    handlers::wayland::{has_buffer, SceneItem, WaylandState},
    state::OutputModel,
};
use smithay::{
    delegate_idle_inhibit, delegate_idle_notify, delegate_session_lock,
    desktop::PopupUngrabStrategy,
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
        wayland_server::{
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
            Resource,
        },
    },
    utils::SERIAL_COUNTER,
    wayland::{
        idle_inhibit::IdleInhibitHandler,
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
    },
};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

/// The state of the lock.
#[derive(Debug, Default)]
pub struct Lock {
    locked: bool,
    /// The locker that waits to hear that nothing else is on the screens any more, and the
    /// screens that have yet to show that.
    waiting: Option<(SessionLocker, HashSet<String>)>,
    /// The locker's side of the lock, to notice when it is gone.
    holder: Option<ExtSessionLockV1>,
    surfaces: Vec<(LockSurface, Output)>,
}

impl Lock {
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Whether the program that locked the screen is still there to unlock it.
    fn is_held(&self) -> bool {
        self.holder.as_ref().is_some_and(|holder| holder.is_alive())
    }
}

/// How long a locker waits at most. A screen that is off or gone shows no frame at all.
const LOCK_TIMEOUT: Duration = Duration::from_secs(1);

impl WaylandState {
    /// Starts the configured locker, unless one holds the lock already.
    pub fn start_locker(&mut self) {
        if !self.lock.is_held() {
            let command = self.layout.lock_command.clone();
            if let Err(error) = crate::process::spawn_shell(&command) {
                eprintln!("moss: could not start the screen locker '{command}': {error}");
            }
        }
    }

    /// The surface of the locker that gets the keys.
    pub fn lock_focus(&self) -> Option<WlSurface> {
        let active = self.output(self.layout.active_output);
        let surfaces = &self.lock.surfaces;
        surfaces
            .iter()
            .find(|(_, output)| Some(output) == active)
            .or(surfaces.first())
            .map(|(surface, _)| surface.wl_surface().clone())
    }

    pub fn push_lock_surfaces(&self, output: &OutputModel, items: &mut Vec<SceneItem>) {
        for (surface, on) in &self.lock.surfaces {
            if on.name() == output.name && has_buffer(surface.wl_surface()) {
                items.push(SceneItem::Surface {
                    surface: surface.wl_surface().clone(),
                    location: (output.rect.x, output.rect.y).into(),
                    clip: Some(output.rect),
                    window: None,
                    private: false,
                });
            }
        }
    }

    pub fn configure_lock_surfaces(&mut self) {
        for (surface, output) in &self.lock.surfaces {
            let name = output.name();
            let model = self.layout.outputs.iter().find(|o| o.name == name);
            if let Some(model) = model {
                let size = (model.rect.width, model.rect.height);
                surface.with_pending_state(|state| state.size = Some(size.into()));
                surface.send_configure();
            }
        }
    }

    /// Takes note that an output has shown a frame of the locked screen, or shows none at all.
    pub fn lock_shown_on(&mut self, output: &str) {
        let Some((_, missing)) = &mut self.lock.waiting else {
            return;
        };
        missing.remove(output);
        if missing.is_empty() {
            self.confirm_lock();
        }
    }

    fn confirm_lock(&mut self) {
        if let Some((locker, _)) = self.lock.waiting.take() {
            locker.lock();
        }
    }

    fn tell_lock_changed(&mut self) {
        let locked = self.lock.locked;
        self.layout.locked = locked;
        self.layout
            .publish(&[moss_ipc::Event::LockChanged { locked }]);
        self.needs_redraw = true;
    }

    /// Stops whatever is being dragged or chosen, so that none of it goes on behind the lock.
    fn cancel_interaction(&mut self) {
        if let Some(mut grab) = self.popup_grab.take() {
            grab.ungrab(PopupUngrabStrategy::All);
        }
        let (keyboard, pointer, touch) = (
            self.keyboard.clone(),
            self.pointer.clone(),
            self.touch.clone(),
        );
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.time();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        if pointer.is_grabbed() {
            pointer.unset_grab(self, serial, time);
        }
        if touch.is_grabbed() {
            touch.unset_grab(self);
        }
        touch.cancel(self);
        self.resizing = None;
        self.dnd_icon = None;
        self.layer_focus = None;
        self.cursor = CursorImageStatus::default_named();
    }

    // --- Idle ----------------------------------------------------------------------------

    /// Takes note that somebody is there.
    pub fn note_activity(&mut self) {
        self.last_activity = Instant::now();
        self.idle_done = (false, false);
        let seat = self.seat.clone();
        self.protocols.idle_notifier.notify_activity(&seat);
        self.set_outputs_asleep(false);
    }

    /// Whether something on the screen, such as a video, keeps it from being locked.
    fn is_inhibited(&self) -> bool {
        !self.lock.is_locked()
            && self.idle_inhibitors.iter().any(|surface| {
                let mut root = surface.clone();
                while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
                    root = parent;
                }
                let window = self.window_entry(&root);
                window.is_some_and(|entry| self.layout.output_of_window(&entry.id).is_some())
                    || self.layer_entry(&root).is_some()
            })
    }

    pub fn update_idle_inhibition(&mut self) {
        self.idle_inhibitors.retain(|surface| surface.is_alive());
        let inhibited = self.is_inhibited();
        self.protocols.idle_notifier.set_is_inhibited(inhibited);
    }

    /// Starts the clock that locks the screen and switches it off after a while.
    pub fn watch_idleness(&self) -> Result<(), String> {
        const STEP: Duration = Duration::from_secs(1);
        let step = |_, _: &mut (), state: &mut Self| {
            state.check_idleness();
            TimeoutAction::ToDuration(STEP)
        };
        self.loop_handle
            .insert_source(Timer::from_duration(STEP), step)
            .map(|_| ())
            .map_err(|error| format!("could not start the idle timer: {error}"))
    }

    pub fn check_idleness(&mut self) {
        if self.is_inhibited() {
            self.last_activity = Instant::now();
            return;
        }
        let idle = self.last_activity.elapsed().as_secs();
        let settings = self.config.idle.clone();
        let due = |after: u64, done: bool| after > 0 && idle >= after && !done;
        let (locked, asleep) = self.idle_done;
        if due(settings.lock_after, locked) {
            self.idle_done.0 = true;
            if !self.lock.is_locked() {
                self.start_locker();
            }
        }
        if due(settings.screens_off_after, asleep) {
            self.idle_done.1 = true;
            self.set_outputs_asleep(true);
        }
    }
}

impl SessionLockHandler for WaylandState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.protocols.session_lock
    }

    fn lock(&mut self, locker: SessionLocker) {
        if self.lock.is_held() {
            // Dropping it tells the client that somebody else has locked the screen.
            return;
        }
        let holder = locker.ext_session_lock().clone();
        self.lock.surfaces.clear();
        self.lock.holder = Some(holder);
        self.lock.locked = true;
        self.cancel_interaction();
        let shown = self.outputs.iter().filter(|_| !self.outputs_asleep);
        let missing: HashSet<String> = shown.map(Output::name).collect();
        let nothing_to_wait_for = missing.is_empty();
        self.lock.waiting = Some((locker, missing));
        if nothing_to_wait_for {
            self.confirm_lock();
        } else {
            let timer = Timer::from_duration(LOCK_TIMEOUT);
            let inserted = self.loop_handle.insert_source(timer, |_, _, state| {
                state.confirm_lock();
                TimeoutAction::Drop
            });
            if let Err(error) = inserted {
                eprintln!("moss: could not start a timer: {error}");
                self.confirm_lock();
            }
        }
        self.tell_lock_changed();
    }

    fn unlock(&mut self) {
        self.lock = Lock::default();
        self.cursor = CursorImageStatus::default_named();
        self.tell_lock_changed();
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        let Some(output) = Output::from_resource(&output) else {
            return;
        };
        self.lock.surfaces.push((surface, output));
        self.configure_lock_surfaces();
    }
}

impl WaylandState {
    /// Forgets lock surfaces whose locker is gone. The lock itself stays.
    pub fn clean_up_lock(&mut self) {
        let before = self.lock.surfaces.len();
        self.lock.surfaces.retain(|(surface, _)| surface.alive());
        if self.lock.surfaces.len() != before {
            self.needs_redraw = true;
        }
        if self.lock.locked && !self.lock.is_held() && self.lock.holder.take().is_some() {
            self.lock.surfaces.clear();
            self.lock.waiting = None;
            self.needs_redraw = true;
            eprintln!(
                "moss: the screen locker ended without unlocking; the screen stays locked, and \
                 the lock keybinding starts another one"
            );
        }
    }
}

impl IdleNotifierHandler for WaylandState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.protocols.idle_notifier
    }
}

impl IdleInhibitHandler for WaylandState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.insert(surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.remove(&surface);
    }
}

delegate_session_lock!(WaylandState);
delegate_idle_notify!(WaylandState);
delegate_idle_inhibit!(WaylandState);
