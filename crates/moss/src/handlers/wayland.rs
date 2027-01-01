//! The state behind the Wayland display, and how it is kept in line with the layout.

use crate::{
    bindings::Bindings,
    config::Config,
    handlers::{
        layers::LayerEntry,
        lock::Lock,
        security::{is_trusted, ClientState},
        shell::WindowEntry,
    },
    ipc_server::IpcState,
    state::{CompositorState as LayoutState, OutputModel, Rect, Request, MAX_SIDE},
};
use calloop::{
    timer::{TimeoutAction, Timer},
    LoopHandle,
};
use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        input::KeyState,
        renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state},
    },
    delegate_compositor, delegate_dmabuf, delegate_fractional_scale, delegate_output,
    delegate_presentation, delegate_shm, delegate_single_pixel_buffer, delegate_viewporter,
    desktop::{
        utils::{bbox_from_surface_tree, output_update, under_from_surface_tree},
        PopupGrab, PopupManager, PopupUngrabStrategy, WindowSurfaceType,
    },
    input::{
        keyboard::{KeyboardHandle, Keycode, XkbConfig},
        pointer::{CursorImageStatus, PointerHandle},
        touch::TouchHandle,
        Seat, SeatState,
    },
    output::{Output, Scale as OutputScale},
    reexports::wayland_server::{
        backend::GlobalId,
        protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
        Client, DisplayHandle, Resource,
    },
    utils::{Clock, Logical, Monotonic, Point, Rectangle, Size, Transform, SERIAL_COUNTER},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            get_parent, is_sync_subsurface, send_surface_state, with_states,
            with_surface_tree_downward, CompositorClientState, CompositorHandler, CompositorState,
            TraversalAction,
        },
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        fractional_scale::{
            with_fractional_scale, FractionalScaleHandler, FractionalScaleManagerState,
        },
        idle_inhibit::IdleInhibitManagerState,
        idle_notify::IdleNotifierState,
        input_method::InputMethodManagerState,
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::PointerConstraintsState,
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        security_context::SecurityContextState,
        selection::{data_device::DataDeviceState, primary_selection::PrimarySelectionState},
        session_lock::SessionLockManagerState,
        shell::{
            kde::decoration::KdeDecorationState,
            wlr_layer::WlrLayerShellState,
            xdg::{decoration::XdgDecorationState, SurfaceCachedState, XdgShellState},
        },
        shm::{ShmHandler, ShmState},
        single_pixel_buffer::SinglePixelBufferState,
        text_input::TextInputManagerState,
        viewporter::ViewporterState,
        virtual_keyboard::VirtualKeyboardManagerState,
        xdg_activation::XdgActivationState,
        xdg_foreign::XdgForeignState,
    },
};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

/// The largest number in a client's rectangle that is worth calculating with.
const COORDINATE_LIMIT: i32 = 1 << 20;

/// Globals that stay alive with the display, and the state that some of them need.
#[allow(dead_code)]
pub struct Protocols {
    pub compositor: CompositorState,
    pub xdg_shell: XdgShellState,
    pub layer_shell: WlrLayerShellState,
    pub shm: ShmState,
    pub dmabuf: DmabufState,
    pub data_device: DataDeviceState,
    pub primary_selection: PrimarySelectionState,
    pub activation: XdgActivationState,
    pub foreign: XdgForeignState,
    pub session_lock: SessionLockManagerState,
    pub idle_notifier: IdleNotifierState<WaylandState>,
    pub kde_decoration: KdeDecorationState,
    xdg_decoration: XdgDecorationState,
    output_manager: OutputManagerState,
    viewporter: ViewporterState,
    fractional_scale: FractionalScaleManagerState,
    single_pixel_buffer: SinglePixelBufferState,
    presentation: PresentationState,
    cursor_shape: CursorShapeManagerState,
    idle_inhibit: IdleInhibitManagerState,
    relative_pointer: RelativePointerManagerState,
    pointer_constraints: PointerConstraintsState,
    pointer_gestures: PointerGesturesState,
    security_context: SecurityContextState,
    text_input: TextInputManagerState,
    input_method: InputMethodManagerState,
    virtual_keyboard: VirtualKeyboardManagerState,
}

/// What only the backend can do. It takes these after each round of events.
#[derive(Debug)]
pub enum BackendRequest {
    #[cfg_attr(not(feature = "drm-backend"), allow(dead_code))]
    SwitchConsole(i32),
    /// The input settings have changed.
    ConfigureInput,
    /// The settings of the outputs have changed.
    ConfigureOutputs,
}

/// A surface, or the frame around a window, at its place on the screen.
#[derive(Debug, Clone)]
pub enum SceneItem {
    Surface {
        surface: WlSurface,
        /// Where the surface's top left corner goes, which can differ from its window's.
        location: Point<i32, Logical>,
        /// What may be seen of it. Popups and layer surfaces are not cut.
        clip: Option<Rect>,
        window: Option<String>,
        /// Whether screenshots leave it blank.
        private: bool,
    },
    Border {
        window: String,
        /// What the frame goes around.
        inner: Rect,
        look: BorderLook,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderLook {
    Active,
    Inactive,
    Urgent,
}

/// What lies at a position of the screen.
#[derive(Debug, Default)]
pub struct Hit {
    /// The surface that gets the input, and where its top left corner is.
    pub surface: Option<(WlSurface, Point<f64, Logical>)>,
    /// The window there, also where its client takes no input.
    pub window: Option<String>,
}

pub struct WaylandState {
    pub layout: LayoutState,
    pub config: Config,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, WaylandState>,
    pub clock: Clock<Monotonic>,
    pub protocols: Protocols,
    pub seat_state: SeatState<Self>,
    pub seat: Seat<Self>,
    pub keyboard: KeyboardHandle<Self>,
    pub pointer: PointerHandle<Self>,
    pub touch: TouchHandle<Self>,
    pub bindings: Bindings,
    /// Keys whose press ran a keybinding, so their release is not for the client either.
    pub held_bindings: Vec<Keycode>,
    pub popups: PopupManager,
    pub popup_grab: Option<PopupGrab<Self>>,
    pub outputs: Vec<Output>,
    output_globals: Vec<(String, GlobalId)>,
    pub windows: Vec<WindowEntry>,
    /// Windows that have not shown anything yet.
    pub unmapped: Vec<WindowEntry>,
    pub layers: Vec<LayerEntry>,
    /// The layer surface that was clicked last, if it takes keys on demand.
    pub layer_focus: Option<WlSurface>,
    /// The window being resized with the pointer or a finger.
    pub resizing: Option<String>,
    pub lock: Lock,
    pub cursor: CursorImageStatus,
    /// Whether fingers were used last, which need no cursor.
    pub cursor_away: bool,
    pub dnd_icon: Option<WlSurface>,
    pub idle_inhibitors: HashSet<WlSurface>,
    pub last_activity: Instant,
    /// What has been done about the present absence: locked, and switched the screens off.
    pub idle_done: (bool, bool),
    /// Whether the screens are off because nobody uses them, or on command.
    pub outputs_asleep: bool,
    pub needs_redraw: bool,
    pub backend_requests: Vec<BackendRequest>,
    /// Buffers in graphics memory that the renderer has yet to accept.
    pub pending_dmabufs: Vec<(Dmabuf, ImportNotifier)>,
    /// Whether clients may act as input methods. Shared with the filters of the globals.
    allow_input_methods: Arc<AtomicBool>,
    /// The focused window as of the last round, to notice when it changes.
    last_focus: Option<WlSurface>,
}

/// The smallest and largest window sizes a client has set. 0 means no limit.
pub fn size_limits(surface: &WlSurface) -> ((u32, u32), (u32, u32)) {
    with_states(surface, |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        let side = |length: i32| length.max(0) as u32;
        let pair = |size: Size<i32, Logical>| (side(size.w), side(size.h));
        (pair(current.min_size), pair(current.max_size))
    })
}

/// The part of a surface that counts as the window, without shadows, relative to the surface.
pub fn window_geometry(surface: &WlSurface) -> Rectangle<i32, Logical> {
    let all = bbox_from_surface_tree(surface, (0, 0));
    let wanted = with_states(surface, |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        cached.current().geometry
    });
    // Clients can claim any size, but only what they drew exists.
    wanted
        .map(bounded_rectangle)
        .and_then(|wanted| wanted.intersection(all))
        .filter(|wanted| !wanted.is_empty())
        .unwrap_or(all)
}

/// Keeps the numbers in a client's rectangle small enough to calculate with.
pub fn bounded_rectangle(rectangle: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let limit = |value: i32| value.clamp(-COORDINATE_LIMIT, COORDINATE_LIMIT);
    Rectangle::new(
        (limit(rectangle.loc.x), limit(rectangle.loc.y)).into(),
        (limit(rectangle.size.w), limit(rectangle.size.h)).into(),
    )
}

pub fn has_buffer(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false)
}

impl WaylandState {
    pub fn new(
        display: DisplayHandle,
        loop_handle: LoopHandle<'static, Self>,
        config: Config,
    ) -> Result<Self, String> {
        let bindings = Bindings::new(&config.keybindings)?;
        let mut layout = LayoutState::from_config(&config);
        // The first real screen takes the place of the one that the layout starts with.
        layout.outputs[0].connected = false;
        let clock = Clock::<Monotonic>::new();
        let allow_input_methods = Arc::new(AtomicBool::new(config.security.allow_input_methods));
        let input_method_filter = || {
            let allowed = allow_input_methods.clone();
            move |client: &Client| is_trusted(client) && allowed.load(Ordering::Relaxed)
        };

        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display, "moss");
        let input = &config.input;
        let keyboard = seat
            .add_keyboard(XkbConfig::default(), input.repeat_delay, input.repeat_rate)
            .map_err(|error| format!("could not set up the keyboard: {error}"))?;
        let pointer = seat.add_pointer();
        let touch = seat.add_touch();

        let protocols = Protocols {
            compositor: CompositorState::new_v6::<Self>(&display),
            xdg_shell: XdgShellState::new_with_capabilities::<Self>(
                &display,
                crate::handlers::shell::CAPABILITIES,
            ),
            layer_shell: WlrLayerShellState::new_with_filter::<Self, _>(&display, is_trusted),
            shm: ShmState::new::<Self>(&display, vec![]),
            dmabuf: DmabufState::new(),
            data_device: DataDeviceState::new::<Self>(&display),
            primary_selection: PrimarySelectionState::new::<Self>(&display),
            activation: XdgActivationState::new::<Self>(&display),
            foreign: XdgForeignState::new::<Self>(&display),
            session_lock: SessionLockManagerState::new::<Self, _>(&display, is_trusted),
            idle_notifier: IdleNotifierState::new(&display, loop_handle.clone()),
            kde_decoration: KdeDecorationState::new::<Self>(
                &display,
                crate::handlers::shell::KDE_SERVER_SIDE,
            ),
            xdg_decoration: XdgDecorationState::new::<Self>(&display),
            output_manager: OutputManagerState::new_with_xdg_output::<Self>(&display),
            viewporter: ViewporterState::new::<Self>(&display),
            fractional_scale: FractionalScaleManagerState::new::<Self>(&display),
            single_pixel_buffer: SinglePixelBufferState::new::<Self>(&display),
            presentation: PresentationState::new::<Self>(&display, clock.id() as u32),
            cursor_shape: CursorShapeManagerState::new::<Self>(&display),
            idle_inhibit: IdleInhibitManagerState::new::<Self>(&display),
            relative_pointer: RelativePointerManagerState::new::<Self>(&display),
            pointer_constraints: PointerConstraintsState::new::<Self>(&display),
            pointer_gestures: PointerGesturesState::new::<Self>(&display),
            security_context: SecurityContextState::new::<Self, _>(&display, is_trusted),
            text_input: TextInputManagerState::new::<Self>(&display),
            input_method: InputMethodManagerState::new::<Self, _>(&display, input_method_filter()),
            virtual_keyboard: VirtualKeyboardManagerState::new::<Self, _>(
                &display,
                input_method_filter(),
            ),
        };

        let mut state = Self {
            layout,
            display_handle: display,
            loop_handle,
            clock,
            protocols,
            seat_state,
            seat,
            keyboard,
            pointer,
            touch,
            bindings,
            held_bindings: Vec::new(),
            popups: PopupManager::default(),
            popup_grab: None,
            outputs: Vec::new(),
            output_globals: Vec::new(),
            windows: Vec::new(),
            unmapped: Vec::new(),
            layers: Vec::new(),
            layer_focus: None,
            resizing: None,
            lock: Lock::default(),
            cursor: CursorImageStatus::default_named(),
            cursor_away: false,
            dnd_icon: None,
            idle_inhibitors: HashSet::new(),
            last_activity: Instant::now(),
            idle_done: (false, false),
            outputs_asleep: false,
            needs_redraw: true,
            backend_requests: Vec::new(),
            pending_dmabufs: Vec::new(),
            allow_input_methods,
            last_focus: None,
            config,
        };
        state.apply_keymap()?;
        Ok(state)
    }

    fn apply_keymap(&mut self) -> Result<(), String> {
        let input = self.config.input.clone();
        let options = Some(input.xkb_options).filter(|options| !options.is_empty());
        let xkb = XkbConfig {
            rules: "",
            model: &input.xkb_model,
            layout: &input.xkb_layout,
            variant: &input.xkb_variant,
            options,
        };
        let keyboard = self.keyboard.clone();
        keyboard.change_repeat_info(input.repeat_rate, input.repeat_delay);
        keyboard.set_xkb_config(self, xkb).map_err(|_| {
            format!(
                "there is no keymap for layout '{}', variant '{}'",
                input.xkb_layout, input.xkb_variant
            )
        })
    }

    /// Takes over a configuration that was just read again.
    fn take_over(&mut self, config: Config) {
        match Bindings::new(&config.keybindings) {
            Ok(bindings) => self.bindings = bindings,
            Err(error) => eprintln!("moss: {error}"),
        }
        self.allow_input_methods
            .store(config.security.allow_input_methods, Ordering::Relaxed);
        let previous = std::mem::replace(&mut self.config, config);
        if previous.input != self.config.input {
            if let Err(error) = self.apply_keymap() {
                eprintln!("moss: {error}");
            }
            self.backend_requests.push(BackendRequest::ConfigureInput);
        }
        if previous.outputs != self.config.outputs {
            self.backend_requests.push(BackendRequest::ConfigureOutputs);
        }
    }

    // --- Outputs -------------------------------------------------------------------------

    /// Tells the clients and the layout about a new output. It goes to the right of the others
    /// unless the configuration says where.
    pub fn add_output(&mut self, output: Output) {
        let settings = self.config.output(&output.name());
        let position = settings.position.unwrap_or_else(|| {
            let connected = self.layout.outputs.iter().filter(|o| o.connected);
            (connected.map(|o| o.rect.right()).max().unwrap_or(0), 0)
        });
        output.change_current_state(
            None,
            Some(transform_by_name(&settings.transform)),
            Some(OutputScale::Fractional(settings.scale)),
            Some(position.into()),
        );
        let global = output.create_global::<Self>(&self.display_handle);
        self.output_globals.push((output.name(), global));
        let model = OutputModel {
            scale: settings.scale,
            refresh: output.current_mode().map_or(60_000, |mode| mode.refresh),
            ..OutputModel::new(output.name(), output_rect(&output))
        };
        if self.outputs.is_empty() {
            let (x, y) = model.rect.center();
            self.pointer
                .set_location((f64::from(x), f64::from(y)).into());
        }
        self.outputs.push(output);
        let events = self.layout.add_output(model);
        self.layout.publish(&events);
        self.arrange_layers();
        self.configure_lock_surfaces();
        self.needs_redraw = true;
    }

    /// Takes an output away. Only real screens can go.
    #[cfg_attr(not(feature = "drm-backend"), allow(dead_code))]
    pub fn remove_output(&mut self, output: &Output) {
        self.outputs.retain(|known| known != output);
        for layer in self.layers.iter().filter(|layer| layer.output == *output) {
            layer.surface.send_close();
        }
        self.layers.retain(|layer| layer.output != *output);
        for window in &self.windows {
            output.leave(window.toplevel.wl_surface());
        }
        self.withdraw_global(&output.name());
        self.lock_shown_on(&output.name());
        let events = self.layout.remove_output(&output.name());
        self.layout.publish(&events);
        self.arrange_layers();
        // The pointer must not stay where no screen is.
        let location = self.clamp_to_outputs(self.pointer.current_location());
        self.pointer.set_location(location);
        self.needs_redraw = true;
    }

    /// Takes an output back from the clients. One that is just about to use it must not be
    /// punished for that, so it only goes for good after a while.
    #[cfg_attr(not(feature = "drm-backend"), allow(dead_code))]
    fn withdraw_global(&mut self, name: &str) {
        const GRACE: Duration = Duration::from_secs(10);
        let Some(index) = self
            .output_globals
            .iter()
            .position(|(known, _)| known == name)
        else {
            return;
        };
        let (_, global) = self.output_globals.remove(index);
        self.display_handle.disable_global::<Self>(global.clone());
        let timer = Timer::from_duration(GRACE);
        let removed = self.loop_handle.insert_source(timer, move |_, _, state| {
            state.display_handle.remove_global::<Self>(global.clone());
            TimeoutAction::Drop
        });
        if let Err(error) = removed {
            eprintln!("moss: could not start a timer: {error}");
        }
    }

    /// Gives an output the scale, the turn, and the place that the configuration says.
    pub fn configure_output(&mut self, output: &Output) {
        let settings = self.config.output(&output.name());
        output.change_current_state(
            None,
            Some(transform_by_name(&settings.transform)),
            Some(OutputScale::Fractional(settings.scale)),
            settings.position.map(Point::from),
        );
        self.output_changed(output);
    }

    /// Passes a new size, scale, or position of an output on.
    pub fn output_changed(&mut self, output: &Output) {
        let scale = output.current_scale().fractional_scale();
        let refresh = output.current_mode().map_or(60_000, |mode| mode.refresh);
        let rect = output_rect(output);
        if self
            .layout
            .update_output(&output.name(), rect, scale, refresh)
        {
            self.arrange_layers();
            self.configure_lock_surfaces();
            self.layout.publish(&[moss_ipc::Event::OutputsChanged]);
            self.needs_redraw = true;
        }
    }

    /// The output that the layout knows under this number.
    pub fn output(&self, index: usize) -> Option<&Output> {
        let name = &self.layout.outputs.get(index)?.name;
        self.outputs.iter().find(|output| output.name() == *name)
    }

    /// The closest position that is on a screen.
    pub fn clamp_to_outputs(&self, position: Point<f64, Logical>) -> Point<f64, Logical> {
        let rect = self.layout.outputs[self.layout.output_at(position.x, position.y)].rect;
        let along = |value: f64, start: i32, length: u32| {
            let start = f64::from(start);
            // The edge itself belongs to the next screen.
            value.clamp(start, start + (f64::from(length) - 1.0 / 256.0).max(0.0))
        };
        (
            along(position.x, rect.x, rect.width),
            along(position.y, rect.y, rect.height),
        )
            .into()
    }

    // --- Rounds of events ------------------------------------------------------------------

    /// Brings the clients in line with the layout, whatever changed it: a key, a command from
    /// the socket, or a window that opened or closed. Called after each round of events.
    pub fn refresh(&mut self) {
        self.clean_up_lock();
        self.handle_requests();
        self.popups.cleanup();
        self.update_focus();
        self.update_windows();
        self.update_surface_outputs();
        self.refresh_pointer_focus();
        self.update_idle_inhibition();
    }

    fn handle_requests(&mut self) {
        let mut later = Vec::new();
        for request in std::mem::take(&mut self.layout.requests) {
            match request {
                Request::Close(id) => {
                    if let Some(window) = self.windows.iter().find(|window| window.id == id) {
                        window.toplevel.send_close();
                    }
                }
                Request::ClearClipboard => self.clear_selections(),
                Request::Lock => self.start_locker(),
                Request::Reload(config) => self.take_over(*config),
                Request::OutputsPower(on) => self.set_outputs_asleep(!on),
                // The backend takes the pictures.
                Request::Screenshot { .. } => later.push(request),
            }
        }
        self.layout.requests = later;
    }

    /// Switches the screens off or on.
    pub fn set_outputs_asleep(&mut self, asleep: bool) {
        if self.outputs_asleep != asleep {
            self.outputs_asleep = asleep;
            self.needs_redraw = true;
        }
    }

    /// The surface that should get the keys.
    fn wanted_keyboard_focus(&self) -> Option<WlSurface> {
        if self.lock.is_locked() {
            return self.lock_focus();
        }
        self.exclusive_layer()
            .or_else(|| {
                let clicked = self.layer_focus.as_ref()?;
                self.layer_takes_keys(clicked).then(|| clicked.clone())
            })
            .or_else(|| self.focused_surface())
    }

    /// The surface of the focused window.
    pub fn focused_surface(&self) -> Option<WlSurface> {
        let id = &self.layout.focused_window()?.id;
        let entry = self.windows.iter().find(|window| window.id == *id)?;
        Some(entry.toplevel.wl_surface().clone())
    }

    fn update_focus(&mut self) {
        if let Some(surface) = &self.layer_focus {
            if !surface.is_alive() || !self.layer_takes_keys(surface) {
                self.layer_focus = None;
            }
        }
        let wanted = self.wanted_keyboard_focus();
        if wanted != self.last_focus {
            // A menu belongs to the window that had the focus.
            if let Some(mut grab) = self.popup_grab.take() {
                if !grab.has_ended() {
                    grab.ungrab(PopupUngrabStrategy::All);
                    self.release_popup_grabs();
                }
            }
            self.last_focus.clone_from(&wanted);
        }
        if self
            .popup_grab
            .as_ref()
            .is_some_and(|grab| grab.has_ended())
        {
            self.popup_grab = None;
            self.release_popup_grabs();
        }
        let keyboard = self.keyboard.clone();
        if self.popup_grab.is_none() && keyboard.current_focus() != wanted {
            keyboard.set_focus(self, wanted, SERIAL_COUNTER.next_serial());
        }
    }

    /// Ends the grabs that a menu had on the input devices.
    fn release_popup_grabs(&mut self) {
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.time();
        let (keyboard, pointer) = (self.keyboard.clone(), self.pointer.clone());
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let on_popup = pointer.with_grab(|_, grab| {
            grab.downcast_ref::<smithay::desktop::PopupPointerGrab<Self>>()
                .is_some()
        });
        if on_popup == Some(true) {
            pointer.unset_grab(self, serial, time);
        }
    }

    /// Milliseconds, as input events and frame callbacks give them.
    pub fn time(&self) -> u32 {
        Duration::from(self.clock.now()).as_millis() as u32
    }

    /// Sends the surfaces to the outputs they are on, with the scale they should draw in.
    fn update_surface_outputs(&mut self) {
        let mut visible: Vec<(usize, WlSurface, Rectangle<i32, Logical>)> = Vec::new();
        for index in 0..self.layout.outputs.len() {
            for item in self.scene(index) {
                if let SceneItem::Surface {
                    surface, location, ..
                } = item
                {
                    visible.push((index, surface, Rectangle::new(location, (0, 0).into())));
                }
            }
        }
        for (index, surface, at) in visible {
            let Some(output) = self.output(index).cloned() else {
                continue;
            };
            let rect = self.layout.outputs[index].rect;
            let overlap = Rectangle::new(
                Point::from((rect.x, rect.y)) - at.loc,
                Size::from((rect.width as i32, rect.height as i32)),
            );
            for other in &self.outputs {
                let overlap = (*other == output).then_some(overlap);
                output_update(other, overlap, &surface);
            }
            let scale = output.current_scale();
            let transform = output.current_transform();
            with_surface_tree_downward(
                &surface,
                (),
                |_, _, ()| TraversalAction::DoChildren(()),
                |surface, states, ()| {
                    send_surface_state(surface, states, scale.integer_scale(), transform);
                    with_fractional_scale(states, |fractional| {
                        fractional.set_preferred_scale(scale.fractional_scale());
                    });
                },
                |_, _, ()| true,
            );
        }
    }

    // --- Scene ---------------------------------------------------------------------------

    /// Everything that an output shows, from front to back. What is drawn and what gets the
    /// input are both decided here, so they cannot disagree.
    pub fn scene(&self, output: usize) -> Vec<SceneItem> {
        use smithay::wayland::shell::wlr_layer::Layer;
        let mut items = Vec::new();
        let Some(model) = self.layout.outputs.get(output) else {
            return items;
        };
        if self.lock.is_locked() {
            self.push_lock_surfaces(model, &mut items);
            return items;
        }
        self.push_layers(model, Layer::Overlay, &mut items);
        let workspace = &self.layout.workspaces[&model.workspace];
        let windows = workspace.front_to_back();
        if let Some(window) = windows.first().filter(|window| window.fullscreen) {
            // Nothing shines through a window in fullscreen, even if it is transparent.
            self.push_window(window, workspace.floats(window), &mut items);
            return items;
        }
        self.push_layers(model, Layer::Top, &mut items);
        // The one in use is in front, also while it is dragged over from the next screen.
        let focused = self.layout.focused_window().map(|window| &window.id);
        let (first, visitors): (Vec<_>, Vec<_>) = self
            .visitors(output)
            .into_iter()
            .partition(|window| Some(&window.id) == focused);
        let (floating, others): (Vec<_>, Vec<_>) = windows
            .into_iter()
            .partition(|window| workspace.floats(window) && !window.fullscreen);
        for window in first.into_iter().chain(floating).chain(visitors) {
            self.push_window(window, true, &mut items);
        }
        for window in others {
            self.push_window(window, workspace.floats(window), &mut items);
        }
        self.push_layers(model, Layer::Bottom, &mut items);
        self.push_layers(model, Layer::Background, &mut items);
        items
    }

    /// The floating windows that reach over from other screens.
    fn visitors(&self, output: usize) -> Vec<&crate::state::Window> {
        let here = self.layout.outputs[output].rect;
        let others = self.layout.outputs.iter().enumerate();
        let others = others.filter(|(index, _)| *index != output);
        others
            .flat_map(|(_, other)| {
                let workspace = &self.layout.workspaces[&other.workspace];
                let windows = workspace.front_to_back().into_iter();
                windows.filter(|window| workspace.floats(window) && !window.fullscreen)
            })
            .filter(|window| window.rect.outset(self.layout.border_width).overlaps(&here))
            .collect()
    }

    fn push_window(&self, window: &crate::state::Window, floats: bool, items: &mut Vec<SceneItem>) {
        let Some(entry) = self.windows.iter().find(|entry| entry.id == window.id) else {
            return;
        };
        let surface = entry.toplevel.wl_surface();
        let geometry = window_geometry(surface);
        let area = entry.area(window, floats, geometry.size);
        let origin = Point::<i32, Logical>::from((area.x, area.y));
        self.push_popups(surface, origin, Some(window), items);
        items.push(SceneItem::Surface {
            surface: surface.clone(),
            location: origin - geometry.loc,
            clip: Some(area),
            window: Some(window.id.clone()),
            private: window.private,
        });
        if self.layout.border_width > 0 && !window.fullscreen {
            let focused = self.layout.focused_window();
            let look = if focused.is_some_and(|focused| focused.id == window.id) {
                BorderLook::Active
            } else if window.urgent {
                BorderLook::Urgent
            } else {
                BorderLook::Inactive
            };
            items.push(SceneItem::Border {
                window: window.id.clone(),
                inner: area,
                look,
            });
        }
    }

    /// What lies at a position.
    pub fn hit(&self, position: Point<f64, Logical>) -> Hit {
        let output = self.layout.output_at(position.x, position.y);
        if !self.layout.outputs[output]
            .rect
            .contains(position.x, position.y)
        {
            return Hit::default();
        }
        for item in self.scene(output) {
            match item {
                SceneItem::Surface {
                    surface,
                    location,
                    clip,
                    window,
                    ..
                } => {
                    if clip.is_some_and(|clip| !clip.contains(position.x, position.y)) {
                        continue;
                    }
                    let found = under_from_surface_tree(
                        &surface,
                        position,
                        location,
                        WindowSurfaceType::ALL,
                    );
                    let inside = clip.is_some();
                    if found.is_some() || inside {
                        return Hit {
                            surface: found.map(|(surface, at)| (surface, at.to_f64())),
                            window,
                        };
                    }
                }
                SceneItem::Border { window, inner, .. } => {
                    let outer = inner.outset(self.layout.border_width);
                    if outer.contains(position.x, position.y) {
                        return Hit {
                            surface: None,
                            window: Some(window),
                        };
                    }
                }
            }
        }
        Hit::default()
    }

    /// Lets a key through that was pressed before something took the keyboard away.
    pub fn release_all_keys(&mut self) {
        let keyboard = self.keyboard.clone();
        let time = self.time();
        for key in keyboard.pressed_keys() {
            self.key(key, KeyState::Released, time);
        }
        self.held_bindings.clear();
    }
}

/// The place of an output among the others, in logical pixels.
pub fn output_rect(output: &Output) -> Rect {
    let size = output
        .current_mode()
        .map_or(Size::from((1, 1)), |mode| mode.size);
    let scale = output.current_scale().fractional_scale();
    let size = output
        .current_transform()
        .transform_size(size)
        .to_f64()
        .to_logical(scale)
        .to_i32_round::<i32>();
    let location = output.current_location();
    let side = |length: i32| (length.max(1) as u32).min(4 * MAX_SIDE);
    Rect {
        x: location.x,
        y: location.y,
        width: side(size.w),
        height: side(size.h),
    }
}

pub fn transform_by_name(name: &str) -> Transform {
    match name {
        "90" => Transform::_90,
        "180" => Transform::_180,
        "270" => Transform::_270,
        "flipped" => Transform::Flipped,
        "flipped-90" => Transform::Flipped90,
        "flipped-180" => Transform::Flipped180,
        "flipped-270" => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

impl IpcState for WaylandState {
    fn compositor_state(&mut self) -> &mut LayoutState {
        self.needs_redraw = true;
        &mut self.layout
    }
}

impl BufferHandler for WaylandState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl CompositorHandler for WaylandState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.protocols.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("every client was registered with its state")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.needs_redraw = true;
        if is_sync_subsurface(surface) {
            return;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.popup_committed(surface);
        self.window_committed(&root, &root == surface);
        if &root == surface {
            self.layer_committed(surface);
        }
    }
}

impl ShmHandler for WaylandState {
    fn shm_state(&self) -> &ShmState {
        &self.protocols.shm
    }
}

impl DmabufHandler for WaylandState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.protocols.dmabuf
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        self.pending_dmabufs.push((dmabuf, notifier));
    }
}

impl FractionalScaleHandler for WaylandState {}
impl OutputHandler for WaylandState {}

delegate_compositor!(WaylandState);
delegate_shm!(WaylandState);
delegate_dmabuf!(WaylandState);
delegate_output!(WaylandState);
delegate_viewporter!(WaylandState);
delegate_fractional_scale!(WaylandState);
delegate_single_pixel_buffer!(WaylandState);
delegate_presentation!(WaylandState);
