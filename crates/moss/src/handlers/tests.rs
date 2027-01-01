//! Runs real Wayland clients against the compositor, without a screen: what they are told, and
//! what becomes of those that mean harm.

use crate::{
    config::Config,
    handlers::wayland::{SceneItem, WaylandState},
    input::{BTN_LEFT, BTN_RIGHT},
    layout::Rect,
};
use moss_ipc::Command;
use smithay::{
    backend::input::{ButtonState, KeyState},
    input::keyboard::Keycode,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{generic::Generic, EventLoop, Interest, Mode as PollMode, PostAction},
        wayland_server::Display,
    },
};
use std::{
    collections::HashMap,
    io::Write,
    os::{
        fd::{AsFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    time::Duration,
};
use wayland_client::{
    backend::ObjectId,
    delegate_noop, event_created_child,
    globals::GlobalListContents,
    protocol::{
        wl_buffer::WlBuffer,
        wl_callback::WlCallback,
        wl_compositor::WlCompositor,
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_offer::WlDataOffer,
        wl_data_source::WlDataSource,
        wl_keyboard::{self, WlKeyboard},
        wl_output::WlOutput,
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
        wl_touch::{self, WlTouch},
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols::{
    ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::ExtSessionLockManagerV1,
        ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
        ext_session_lock_v1::ExtSessionLockV1,
    },
    xdg::{
        activation::v1::client::{
            xdg_activation_token_v1::XdgActivationTokenV1, xdg_activation_v1::XdgActivationV1,
        },
        shell::client::{
            xdg_popup::XdgPopup,
            xdg_positioner::{Anchor, ConstraintAdjustment, Gravity, XdgPositioner},
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, ResizeEdge, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        },
    },
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

/// Keycodes of XKB, which are 8 higher than those of Linux.
const KEY_A: u32 = 38;
const KEY_L: u32 = 46;
const KEY_SUPER: u32 = 133;
const KEY_SPACE: u32 = 65;

/// The compositor with one screen of 1000 by 800, and nothing that draws.
struct Stage {
    event_loop: EventLoop<'static, WaylandState>,
    state: WaylandState,
    screen: Output,
    time: u32,
}

fn screen(name: &str, width: i32, height: i32) -> Output {
    let output = Output::new(
        name.into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Test".into(),
            model: "Test".into(),
        },
    );
    let mode = Mode {
        size: (width, height).into(),
        refresh: 60_000,
    };
    output.change_current_state(Some(mode), None, None, None);
    output
}

impl Stage {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(change: impl FnOnce(&mut Config)) -> Self {
        let mut config = Config::default();
        // No test may start programs on the computer it runs on.
        config.general.terminal = "true".into();
        config.general.launcher = "true".into();
        config.general.lock_command = "true".into();
        change(&mut config);
        let event_loop: EventLoop<'static, WaylandState> = EventLoop::try_new().unwrap();
        let display: Display<WaylandState> = Display::new().unwrap();
        let mut state = WaylandState::new(display.handle(), event_loop.handle(), config).unwrap();
        let source = Generic::new(display, Interest::READ, PollMode::Level);
        event_loop
            .handle()
            .insert_source(source, |_, display, state| {
                // SAFETY: the display stays where it is until the event loop drops it.
                unsafe { display.get_mut() }.dispatch_clients(state)?;
                Ok(PostAction::Continue)
            })
            .unwrap();
        let screen = screen("TEST-1", 1000, 800);
        state.add_output(screen.clone());
        Self {
            event_loop,
            state,
            screen,
            time: 1000,
        }
    }

    /// One round of events, as the backends do it.
    fn turn(&mut self) {
        self.event_loop
            .dispatch(Some(Duration::ZERO), &mut self.state)
            .unwrap();
        self.state.refresh();
        for output in self.state.outputs.clone() {
            self.state.send_frames(&output);
        }
        self.state.display_handle.flush_clients().unwrap();
    }

    fn tick(&mut self) -> u32 {
        self.time += 10;
        self.time
    }

    fn point(&mut self, x: f64, y: f64) {
        let time = self.tick();
        self.state
            .pointer_moved_to((x, y).into(), u64::from(time) * 1000);
        self.turn();
    }

    fn button(&mut self, button: u32, pressed: bool) {
        let time = self.tick();
        let state = match pressed {
            true => ButtonState::Pressed,
            false => ButtonState::Released,
        };
        self.state.pointer_button(button, state, time);
        self.turn();
    }

    fn click(&mut self, x: f64, y: f64) {
        self.point(x, y);
        self.button(BTN_LEFT, true);
        self.button(BTN_LEFT, false);
    }

    fn key(&mut self, code: u32, pressed: bool) {
        let time = self.tick();
        let state = match pressed {
            true => KeyState::Pressed,
            false => KeyState::Released,
        };
        self.state.key(Keycode::new(code), state, time);
        self.turn();
    }

    fn type_key(&mut self, code: u32) {
        self.key(code, true);
        self.key(code, false);
    }

    fn with_super(&mut self, code: u32) {
        self.key(KEY_SUPER, true);
        self.type_key(code);
        self.key(KEY_SUPER, false);
    }

    fn finger(&mut self, x: f64, y: f64) {
        let time = self.tick();
        let slot = Some(0).into();
        self.state.touch_down(slot, (x, y).into(), time);
        self.state.touch_frame();
        self.turn();
    }

    fn finger_to(&mut self, x: f64, y: f64) {
        let time = self.tick();
        let slot = Some(0).into();
        self.state.touch_motion(slot, (x, y).into(), time);
        self.state.touch_frame();
        self.turn();
    }

    fn lift(&mut self) {
        let time = self.tick();
        self.state.touch_up(Some(0).into(), time);
        self.state.touch_frame();
        self.turn();
    }

    fn run(&mut self, command: Command) {
        self.state.run_command(&command);
        self.turn();
    }

    fn rect(&self, id: &str) -> Rect {
        self.state.layout.window(id).unwrap().rect
    }

    /// The window that has the focus.
    fn focused(&self) -> Option<&str> {
        let window = self.state.layout.focused_window()?;
        Some(window.id.as_str())
    }

    /// How many surfaces are on the screen.
    fn shown(&self) -> usize {
        let scene = self.state.scene(0).into_iter();
        scene
            .filter(|item| matches!(item, SceneItem::Surface { .. }))
            .count()
    }

    /// Whether everybody else can still work after something went wrong.
    fn assert_alive(&mut self) {
        let mut program = Program::start(self, false);
        let before = self.state.windows.len();
        let window = program.window(self, 300, 200);
        assert_eq!(self.state.windows.len(), before + 1, "no window opened");
        window.close();
        program.sync(self);
        assert_eq!(self.state.windows.len(), before, "no window closed");
        assert!(program.is_connected(self));
    }
}

/// What a program has heard from the compositor.
#[derive(Default)]
struct Heard {
    globals: HashMap<String, (u32, u32)>,
    /// Every event, written out.
    events: Vec<String>,
    /// The last size and states that each window was asked to have.
    wanted: HashMap<ObjectId, (i32, i32, Vec<u8>)>,
    offers: Vec<WlDataOffer>,
    /// Of the last input event.
    serial: u32,
}

struct Program {
    connection: Connection,
    queue: EventQueue<Heard>,
    heard: Heard,
    registry: WlRegistry,
    raw: UnixStream,
}

/// A window or menu that has been opened.
#[derive(Clone)]
struct TestWindow {
    surface: WlSurface,
    shell: XdgSurface,
    toplevel: XdgToplevel,
}

impl TestWindow {
    fn close(&self) {
        self.toplevel.destroy();
        self.shell.destroy();
        self.surface.destroy();
    }
}

struct Popup {
    surface: WlSurface,
    shell: XdgSurface,
    popup: XdgPopup,
}

impl Popup {
    fn close(&self) {
        self.popup.destroy();
        self.shell.destroy();
        self.surface.destroy();
    }
}

/// Where a menu goes and how large it is.
#[derive(Clone, Copy)]
struct Place {
    anchor: (i32, i32, i32, i32),
    size: (i32, i32),
    offset: (i32, i32),
}

const MENU: Place = Place {
    anchor: (10, 10, 50, 20),
    size: (120, 200),
    offset: (0, 0),
};

impl Program {
    fn start(stage: &mut Stage, sandboxed: bool) -> Self {
        let (ours, theirs) = UnixStream::pair().unwrap();
        stage.state.insert_client(theirs, sandboxed).unwrap();
        let raw = ours.try_clone().unwrap();
        let connection = Connection::from_socket(ours).unwrap();
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        let mut program = Self {
            connection,
            queue,
            heard: Heard::default(),
            registry,
            raw,
        };
        program.sync(stage);
        program
    }

    /// Lets both sides talk until they have nothing more to say.
    fn sync(&mut self, stage: &mut Stage) {
        for _ in 0..4 {
            // It fails once the compositor has thrown the program out, which some tests want.
            let _ = self.queue.flush();
            stage.turn();
            if let Some(guard) = self.connection.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.heard);
        }
    }

    fn is_connected(&mut self, stage: &mut Stage) -> bool {
        self.sync(stage);
        self.connection.protocol_error().is_none() && self.queue.flush().is_ok()
    }

    fn handle(&self) -> QueueHandle<Heard> {
        self.queue.handle()
    }

    fn has<I: Proxy>(&self) -> bool {
        self.heard.globals.contains_key(I::interface().name)
    }

    fn bind<I: Proxy + 'static>(&self) -> I
    where
        Heard: Dispatch<I, ()>,
    {
        let interface = I::interface();
        let (name, version) = self.heard.globals[interface.name];
        let version = version.min(interface.version);
        self.registry.bind(name, version, &self.handle(), ())
    }

    fn surface(&self) -> WlSurface {
        self.bind::<WlCompositor>()
            .create_surface(&self.handle(), ())
    }

    fn buffer(&self, width: i32, height: i32) -> WlBuffer {
        let bytes = width * height * 4;
        // SAFETY: the name is a string with an end, and the new descriptor belongs to us.
        let file = unsafe {
            let fd = libc::memfd_create(c"moss-test".as_ptr(), libc::MFD_CLOEXEC);
            assert!(fd >= 0);
            std::fs::File::from(OwnedFd::from_raw_fd(fd))
        };
        file.set_len(bytes as u64).unwrap();
        let pool = self
            .bind::<WlShm>()
            .create_pool(file.as_fd(), bytes, &self.handle(), ());
        let stride = width * 4;
        pool.create_buffer(
            0,
            width,
            height,
            stride,
            Format::Xrgb8888,
            &self.handle(),
            (),
        )
    }

    fn paint(&self, surface: &WlSurface, width: i32, height: i32) {
        surface.attach(Some(&self.buffer(width, height)), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        surface.commit();
    }

    /// A window that has asked for its size, but has not shown anything yet.
    fn unmapped(&mut self, stage: &mut Stage) -> TestWindow {
        let surface = self.surface();
        let shell = self
            .bind::<XdgWmBase>()
            .get_xdg_surface(&surface, &self.handle(), ());
        let toplevel = shell.get_toplevel(&self.handle(), ());
        surface.commit();
        self.sync(stage);
        TestWindow {
            surface,
            shell,
            toplevel,
        }
    }

    fn window(&mut self, stage: &mut Stage, width: i32, height: i32) -> TestWindow {
        let window = self.unmapped(stage);
        self.paint(&window.surface, width, height);
        self.sync(stage);
        window
    }

    /// A window that is as large as it was told to be.
    fn tile(&mut self, stage: &mut Stage) -> TestWindow {
        let window = self.unmapped(stage);
        self.fill(stage, &window);
        window
    }

    fn fill(&mut self, stage: &mut Stage, window: &TestWindow) {
        // A size of 0 leaves the choice to the program.
        let choose = |side: i32, own: i32| if side == 0 { own } else { side };
        let (width, height) = self.wanted(window);
        self.paint(&window.surface, choose(width, 300), choose(height, 200));
        self.sync(stage);
    }

    fn wanted(&self, window: &TestWindow) -> (i32, i32) {
        let Some((width, height, _)) = self.heard.wanted.get(&window.toplevel.id()) else {
            panic!("no size was sent: {:?}", self.connection.protocol_error());
        };
        (*width, *height)
    }

    fn has_state(&self, window: &TestWindow, state: xdg_toplevel::State) -> bool {
        let states = &self.heard.wanted[&window.toplevel.id()].2;
        let mut states = states.as_chunks::<4>().0.iter();
        states.any(|one| u32::from_ne_bytes(*one) == state as u32)
    }

    fn positioner(&self, place: Place) -> XdgPositioner {
        let positioner = self
            .bind::<XdgWmBase>()
            .create_positioner(&self.handle(), ());
        let (x, y, width, height) = place.anchor;
        positioner.set_size(place.size.0, place.size.1);
        positioner.set_anchor_rect(x, y, width, height);
        positioner.set_anchor(Anchor::BottomLeft);
        positioner.set_gravity(Gravity::BottomRight);
        positioner.set_offset(place.offset.0, place.offset.1);
        positioner
            .set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::FlipY);
        positioner
    }

    fn popup(&mut self, stage: &mut Stage, parent: &XdgSurface, place: Place, grab: bool) -> Popup {
        let surface = self.surface();
        let shell = self
            .bind::<XdgWmBase>()
            .get_xdg_surface(&surface, &self.handle(), ());
        let positioner = self.positioner(place);
        let popup = shell.get_popup(Some(parent), &positioner, &self.handle(), ());
        if grab {
            popup.grab(&self.bind::<WlSeat>(), self.heard.serial);
        }
        surface.commit();
        self.sync(stage);
        self.paint(&surface, place.size.0, place.size.1);
        self.sync(stage);
        Popup {
            surface,
            shell,
            popup,
        }
    }

    fn listen(&mut self, stage: &mut Stage) {
        let seat = self.bind::<WlSeat>();
        seat.get_pointer(&self.handle(), ());
        seat.get_keyboard(&self.handle(), ());
        seat.get_touch(&self.handle(), ());
        self.sync(stage);
        self.heard.events.clear();
    }

    /// Takes what was heard since the last time.
    fn news(&mut self, stage: &mut Stage) -> Vec<String> {
        self.sync(stage);
        std::mem::take(&mut self.heard.events)
    }

    /// A bar or launcher along the top edge.
    fn bar(&mut self, stage: &mut Stage, height: u32, keys: KeyboardInteractivity) -> WlSurface {
        let surface = self.surface();
        let layer = self.bind::<ZwlrLayerShellV1>().get_layer_surface(
            &surface,
            None,
            Layer::Top,
            "test".into(),
            &self.handle(),
            (),
        );
        layer.set_size(0, height);
        layer.set_anchor(
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        );
        layer.set_exclusive_zone(height as i32);
        layer.set_keyboard_interactivity(keys);
        surface.commit();
        self.sync(stage);
        self.paint(&surface, 1000, height as i32);
        self.sync(stage);
        surface
    }

    fn lock(&mut self, stage: &mut Stage) -> (ExtSessionLockV1, WlSurface) {
        let lock = self
            .bind::<ExtSessionLockManagerV1>()
            .lock(&self.handle(), ());
        let surface = self.surface();
        lock.get_lock_surface(&surface, &self.bind::<WlOutput>(), &self.handle(), ());
        self.sync(stage);
        self.paint(&surface, 1000, 800);
        self.sync(stage);
        (lock, surface)
    }
}

fn heard(news: &[String], what: &[&str]) -> bool {
    news.iter()
        .any(|event| what.iter().all(|part| event.contains(part)))
}

/// Writes events out as `object Event { details }`.
macro_rules! write_down {
    ($($type:ty),* $(,)?) => {$(
        impl Dispatch<$type, ()> for Heard {
            fn event(
                heard: &mut Self,
                object: &$type,
                event: <$type as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                heard.events.push(format!("{} {event:?}", object.id()));
            }
        }
    )*};
}

write_down!(
    WlOutput,
    WlSeat,
    WlSurface,
    WlDataSource,
    WlDataOffer,
    WlCallback,
    XdgPopup,
    XdgActivationTokenV1,
    ExtSessionLockV1,
);

delegate_noop!(Heard: ignore WlShm);
delegate_noop!(Heard: ignore WlBuffer);
delegate_noop!(Heard: WlCompositor);
delegate_noop!(Heard: WlShmPool);
delegate_noop!(Heard: WlSubcompositor);
delegate_noop!(Heard: WlSubsurface);
delegate_noop!(Heard: WlDataDeviceManager);
delegate_noop!(Heard: XdgPositioner);
delegate_noop!(Heard: XdgActivationV1);
delegate_noop!(Heard: ExtSessionLockManagerV1);
delegate_noop!(Heard: ZwlrLayerShellV1);

impl Dispatch<WlRegistry, ()> for Heard {
    fn event(
        heard: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            heard.globals.entry(interface).or_insert((name, version));
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Heard {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for Heard {
    fn event(
        _: &mut Self,
        shell: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for Heard {
    fn event(
        _: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for Heard {
    fn event(
        heard: &mut Self,
        toplevel: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let wanted = (width, height, states);
                heard.wanted.insert(toplevel.id(), wanted);
            }
            other => heard.events.push(format!("{} {other:?}", toplevel.id())),
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for Heard {
    fn event(
        heard: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer.ack_configure(serial);
        }
        heard.events.push(format!("{} {event:?}", layer.id()));
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for Heard {
    fn event(
        heard: &mut Self,
        surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, .. } = event {
            surface.ack_configure(serial);
        }
        heard.events.push(format!("{} {event:?}", surface.id()));
    }
}

impl Dispatch<WlPointer, ()> for Heard {
    fn event(
        heard: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button { serial, .. } = event {
            heard.serial = serial;
        }
        heard.events.push(format!("pointer {event:?}"));
    }
}

impl Dispatch<WlKeyboard, ()> for Heard {
    fn event(
        heard: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key { serial, .. } = event {
            heard.serial = serial;
        }
        heard.events.push(format!("keyboard {event:?}"));
    }
}

impl Dispatch<WlTouch, ()> for Heard {
    fn event(
        heard: &mut Self,
        _: &WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_touch::Event::Down { serial, .. } = event {
            heard.serial = serial;
        }
        heard.events.push(format!("touch {event:?}"));
    }
}

impl Dispatch<WlDataDevice, ()> for Heard {
    fn event(
        heard: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::DataOffer { id } = &event {
            heard.offers.push(id.clone());
        }
        heard.events.push(format!("clipboard {event:?}"));
    }

    event_created_child!(Heard, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

// --- Windows -------------------------------------------------------------------------------

#[test]
fn a_window_is_told_its_size_before_it_draws() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.unmapped(&mut stage);
    // 10 pixels of gap and 2 of border on each side.
    assert_eq!(program.wanted(&window), (976, 776));
    assert!(program.has_state(&window, xdg_toplevel::State::Activated));
    assert!(stage.state.windows.is_empty(), "nothing is shown yet");
    program.fill(&mut stage, &window);
    assert_eq!(stage.shown(), 1);
    assert_eq!(program.wanted(&window), (976, 776));
}

#[test]
fn windows_share_the_screen_and_learn_who_is_in_use() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let (one, two) = (program.tile(&mut stage), program.tile(&mut stage));
    let widths = (program.wanted(&one).0, program.wanted(&two).0);
    assert_eq!(widths.0 + widths.1 + 2 * 12 + 5 + 4, 1000);
    assert!(!program.has_state(&one, xdg_toplevel::State::Activated));
    assert!(program.has_state(&two, xdg_toplevel::State::Activated));
    two.close();
    program.sync(&mut stage);
    assert_eq!(program.wanted(&one), (976, 776));
    assert!(program.has_state(&one, xdg_toplevel::State::Activated));
}

#[test]
fn a_window_can_leave_the_screen_and_come_back() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    window.surface.attach(None, 0, 0);
    window.surface.commit();
    program.sync(&mut stage);
    assert_eq!((stage.shown(), stage.state.windows.len()), (0, 0));
    window.surface.commit();
    program.sync(&mut stage);
    program.fill(&mut stage, &window);
    assert_eq!(stage.shown(), 1);
    assert!(program.is_connected(&mut stage));
}

#[test]
fn a_window_can_fill_the_screen_on_its_own_request() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    program.bar(&mut stage, 30, KeyboardInteractivity::None);
    let window = program.tile(&mut stage);
    let other = program.tile(&mut stage);
    window.toplevel.set_fullscreen(None);
    program.sync(&mut stage);
    // It does not take the focus that way, and so it does not cover the one in use either.
    assert_eq!(program.wanted(&window), (1000, 800));
    assert_eq!(stage.shown(), 3);
    stage.run(Command::FocusWindow("1".into()));
    program.fill(&mut stage, &window);
    assert_eq!(stage.shown(), 1, "neither the bar nor the other window");
    window.toplevel.unset_fullscreen();
    program.sync(&mut stage);
    assert!(program.wanted(&window).0 < 500);
    assert_eq!(program.wanted(&window).1, program.wanted(&other).1);
}

#[test]
fn a_window_can_ask_for_the_whole_screen_before_it_draws() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    program.tile(&mut stage);
    let window = program.unmapped(&mut stage);
    window.toplevel.set_fullscreen(None);
    program.sync(&mut stage);
    assert_eq!(program.wanted(&window), (1000, 800));
    assert!(program.has_state(&window, xdg_toplevel::State::Fullscreen));
    window.toplevel.unset_fullscreen();
    program.sync(&mut stage);
    assert!(program.wanted(&window).0 < 500);
    window.toplevel.set_fullscreen(None);
    program.sync(&mut stage);
    program.fill(&mut stage, &window);
    assert_eq!(stage.shown(), 1);
}

#[test]
fn a_dialog_floats_over_its_window_in_the_size_it_likes() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    let dialog = program.unmapped(&mut stage);
    dialog.toplevel.set_parent(Some(&window.toplevel));
    dialog.surface.commit();
    program.paint(&dialog.surface, 300, 200);
    program.sync(&mut stage);
    let rect = stage.rect("2");
    assert_eq!((rect.width, rect.height), (300, 200));
    assert_eq!(rect.center(), stage.rect("1").center());
    assert_eq!(
        program.wanted(&window),
        (976, 776),
        "the tile stays as it was"
    );
}

// --- Input ---------------------------------------------------------------------------------

#[test]
fn the_pointer_reaches_the_window_below_it() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    stage.point(0.0, 0.0);
    program.listen(&mut stage);
    // The window starts at 12, 12.
    stage.point(112.0, 62.0);
    let news = program.news(&mut stage);
    let surface = window.surface.id().to_string();
    assert!(
        heard(&news, &["Enter", &surface, "100.0", "50.0"]),
        "{news:?}"
    );
    stage.point(122.0, 62.0);
    stage.button(BTN_LEFT, true);
    stage.button(BTN_LEFT, false);
    let news = program.news(&mut stage);
    assert!(heard(&news, &["Motion", "110.0", "50.0"]), "{news:?}");
    assert!(heard(&news, &["Button", "272", "Pressed"]), "{news:?}");
    // The border belongs to nobody.
    stage.point(11.0, 300.0);
    let news = program.news(&mut stage);
    assert!(heard(&news, &["Leave"]), "{news:?}");
}

#[test]
fn a_click_focuses_and_keys_follow_the_focus() {
    let mut stage = Stage::new();
    let mut left = Program::start(&mut stage, false);
    let mut right = Program::start(&mut stage, false);
    left.tile(&mut stage);
    right.tile(&mut stage);
    left.listen(&mut stage);
    right.listen(&mut stage);
    stage.click(100.0, 100.0);
    assert_eq!(stage.focused(), Some("1"));
    stage.type_key(KEY_A);
    assert!(heard(&left.news(&mut stage), &["Key", "key: 30"]));
    let news = right.news(&mut stage);
    assert!(heard(&news, &["keyboard Leave"]), "{news:?}");
    assert!(!heard(&news, &["Key {"]), "{news:?}");
}

#[test]
fn keys_that_run_a_binding_are_not_typed() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    program.tile(&mut stage);
    program.listen(&mut stage);
    stage.with_super(KEY_SPACE);
    assert!(stage.state.layout.floats("1"));
    let news = program.news(&mut stage);
    assert!(!heard(&news, &["key: 57"]), "{news:?}");
    // Nothing may stay pressed, or the client would repeat it for ever.
    assert!(heard(&news, &["key: 125", "Pressed"]), "{news:?}");
    assert!(heard(&news, &["key: 125", "Released"]), "{news:?}");
}

#[test]
fn a_finger_focuses_and_reaches_the_window() {
    let mut stage = Stage::new();
    let mut left = Program::start(&mut stage, false);
    let mut right = Program::start(&mut stage, false);
    left.tile(&mut stage);
    right.tile(&mut stage);
    left.listen(&mut stage);
    stage.finger(112.0, 62.0);
    assert_eq!(stage.focused(), Some("1"));
    // The finger still belongs to the window where it came down.
    stage.finger_to(900.0, 62.0);
    stage.lift();
    let news = left.news(&mut stage);
    assert!(heard(&news, &["touch Down", "100.0", "50.0"]), "{news:?}");
    assert!(heard(&news, &["touch Motion", "888.0", "50.0"]), "{news:?}");
    assert!(heard(&news, &["touch Up"]), "{news:?}");
}

#[test]
fn super_and_a_button_move_and_resize_floating_windows() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    stage.run(Command::ToggleFloating);
    program.fill(&mut stage, &window);
    program.listen(&mut stage);
    let start = stage.rect("1");
    let (x, y) = start.center();
    let (x, y) = (f64::from(x), f64::from(y));
    stage.point(x, y);
    stage.key(KEY_SUPER, true);
    stage.button(BTN_LEFT, true);
    stage.point(x + 40.0, y - 30.0);
    stage.button(BTN_LEFT, false);
    let moved = stage.rect("1");
    assert_eq!((moved.x - start.x, moved.y - start.y), (40, -30));
    // The client does not see any of it.
    assert!(!heard(&program.news(&mut stage), &["Button"]));

    stage.point(x + 60.0, y + 20.0);
    stage.button(BTN_RIGHT, true);
    stage.point(x + 90.0, y + 30.0);
    assert!(program.news(&mut stage).is_empty() || program.is_connected(&mut stage));
    assert!(program.has_state(&window, xdg_toplevel::State::Resizing));
    stage.button(BTN_RIGHT, false);
    program.fill(&mut stage, &window);
    let resized = stage.rect("1");
    assert_eq!(resized.width, moved.width + 30);
    assert_eq!(resized.height, moved.height + 10);
    assert_eq!((resized.x, resized.y), (moved.x, moved.y));
    assert!(!program.has_state(&window, xdg_toplevel::State::Resizing));
}

#[test]
fn tiles_change_places_and_sizes_with_the_mouse() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let (one, two) = (program.tile(&mut stage), program.tile(&mut stage));
    let (left, right) = (stage.rect("1"), stage.rect("2"));
    stage.point(200.0, 400.0);
    stage.key(KEY_SUPER, true);
    stage.button(BTN_LEFT, true);
    stage.point(800.0, 400.0);
    stage.button(BTN_LEFT, false);
    assert_eq!((stage.rect("1"), stage.rect("2")), (right, left));

    // The edge between them follows the pointer, and both windows with it.
    stage.point(f64::from(left.right()) - 30.0, 400.0);
    stage.button(BTN_RIGHT, true);
    stage.point(f64::from(left.right()) + 70.0, 400.0);
    stage.button(BTN_RIGHT, false);
    stage.key(KEY_SUPER, false);
    let (one_now, two_now) = (stage.rect("1"), stage.rect("2"));
    assert!(two_now.width.abs_diff(left.width + 100) <= 1, "{two_now:?}");
    assert!(
        one_now.width.abs_diff(right.width - 100) <= 1,
        "{one_now:?}"
    );
    program.sync(&mut stage);
    assert_eq!(program.wanted(&one).0, one_now.width as i32);
    assert_eq!(program.wanted(&two).0, two_now.width as i32);
}

#[test]
fn the_mouse_wakes_the_screens() {
    let mut stage = Stage::new();
    stage.run(Command::SetOutputsPower(false));
    assert!(stage.state.outputs_asleep);
    stage.point(10.0, 10.0);
    assert!(!stage.state.outputs_asleep);
}

#[test]
fn dragging_from_the_top_left_keeps_the_other_corner_in_place() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    stage.run(Command::ToggleFloating);
    program.fill(&mut stage, &window);
    let start = stage.rect("1");
    let (x, y) = (f64::from(start.x) + 20.0, f64::from(start.y) + 20.0);
    stage.point(x, y);
    stage.key(KEY_SUPER, true);
    stage.button(BTN_RIGHT, true);
    stage.point(x - 30.0, y - 20.0);
    program.sync(&mut stage);
    // The client cuts the size down to what suits it, as terminals do.
    let (width, height) = program.wanted(&window);
    program.paint(&window.surface, width - 3, height - 5);
    program.sync(&mut stage);
    stage.button(BTN_RIGHT, false);
    let end = stage.rect("1");
    assert_eq!((end.right(), end.bottom()), (start.right(), start.bottom()));
    assert_eq!(end.width, start.width + 27);
    assert_eq!(end.height, start.height + 15);
}

#[test]
fn a_client_can_start_a_drag_only_with_a_button_held_on_it() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    stage.run(Command::ToggleFloating);
    program.fill(&mut stage, &window);
    program.listen(&mut stage);
    let start = stage.rect("1");
    let (x, y) = (f64::from(start.x) + 50.0, f64::from(start.y) + 10.0);
    stage.click(x, y);
    program.sync(&mut stage);
    // The button is up again.
    let seat = program.bind::<WlSeat>();
    window.toplevel._move(&seat, program.heard.serial);
    window
        .toplevel
        .resize(&seat, program.heard.serial, ResizeEdge::BottomRight);
    program.sync(&mut stage);
    stage.point(x + 100.0, y + 100.0);
    assert_eq!(stage.rect("1"), start);

    stage.point(x, y);
    stage.button(BTN_LEFT, true);
    program.sync(&mut stage);
    window.toplevel._move(&seat, program.heard.serial);
    program.sync(&mut stage);
    stage.point(x + 25.0, y + 15.0);
    stage.button(BTN_LEFT, false);
    let end = stage.rect("1");
    assert_eq!((end.x - start.x, end.y - start.y), (25, 15));
}

// --- Menus ---------------------------------------------------------------------------------

#[test]
fn a_menu_opens_at_its_button_and_a_click_outside_closes_it() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    program.listen(&mut stage);
    stage.click(30.0, 30.0);
    program.sync(&mut stage);
    let menu = program.popup(&mut stage, &window.shell, MENU, true);
    let news = program.news(&mut stage);
    assert!(
        heard(
            &news,
            &["Configure", "x: 10", "y: 30", "width: 120", "height: 200"]
        ),
        "{news:?}"
    );
    assert_eq!(stage.shown(), 2);
    // The menu starts at 22, 42 and is in front of the window.
    stage.point(32.0, 52.0);
    let news = program.news(&mut stage);
    let surface = menu.surface.id().to_string();
    assert!(heard(&news, &["Enter", &surface, "10.0"]), "{news:?}");
    stage.type_key(KEY_A);
    assert!(heard(&program.news(&mut stage), &["Key", "key: 30"]));

    // In its own window the program closes the menu itself. Elsewhere it does not hear of the
    // click.
    stage.click(5.0, 600.0);
    let news = program.news(&mut stage);
    assert!(heard(&news, &["PopupDone"]), "{news:?}");
    assert!(!heard(&news, &["Button"]), "{news:?}");
    menu.close();
    program.sync(&mut stage);
    stage.click(700.0, 600.0);
    assert!(heard(&program.news(&mut stage), &["Button"]));
    assert!(!stage.state.keyboard.is_grabbed());
}

#[test]
fn a_menu_closes_when_a_finger_touches_another_window() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let mut other = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    other.tile(&mut stage);
    program.listen(&mut stage);
    stage.click(30.0, 30.0);
    program.sync(&mut stage);
    program.popup(&mut stage, &window.shell, MENU, true);
    stage.finger(900.0, 400.0);
    stage.lift();
    assert!(heard(&program.news(&mut stage), &["PopupDone"]));
    stage.turn();
    assert_eq!(stage.focused(), Some("2"));
    assert!(!stage.state.keyboard.is_grabbed());
}

#[test]
fn menus_stay_on_the_screen() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    program.news(&mut stage);
    // At the bottom right corner there is room only to the left and above.
    let place = Place {
        anchor: (940, 740, 30, 20),
        ..MENU
    };
    program.popup(&mut stage, &window.shell, place, false);
    let news = program.news(&mut stage);
    // To the left as far as the screen asks, and above the button.
    assert!(heard(&news, &["Configure", "x: 868", "y: 540"]), "{news:?}");
}

#[test]
fn a_menu_opens_from_a_menu() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    program.listen(&mut stage);
    stage.click(30.0, 30.0);
    program.sync(&mut stage);
    let menu = program.popup(&mut stage, &window.shell, MENU, true);
    stage.click(40.0, 60.0);
    program.sync(&mut stage);
    let submenu = program.popup(&mut stage, &menu.shell, MENU, true);
    assert_eq!(stage.shown(), 3);
    // 22 + 10 and 42 + 30.
    stage.point(33.0, 73.0);
    let news = program.news(&mut stage);
    let surface = submenu.surface.id().to_string();
    assert!(heard(&news, &["Enter", &surface, "1.0"]), "{news:?}");
    stage.click(900.0, 795.0);
    let news = program.news(&mut stage);
    let closed = |popup: &Popup| heard(&news, &[&popup.popup.id().to_string(), "PopupDone"]);
    assert!(closed(&menu) && closed(&submenu), "{news:?}");
    assert!(program.is_connected(&mut stage));
}

#[test]
fn a_program_in_the_background_cannot_catch_keys_with_a_menu() {
    let mut stage = Stage::new();
    let mut spy = Program::start(&mut stage, false);
    let mut program = Program::start(&mut stage, false);
    let hidden = spy.tile(&mut stage);
    spy.listen(&mut stage);
    program.tile(&mut stage);
    program.listen(&mut stage);
    stage.point(800.0, 300.0);
    spy.popup(&mut stage, &hidden.shell, MENU, true);
    assert!(heard(&spy.news(&mut stage), &["PopupDone"]));
    stage.type_key(KEY_A);
    assert!(!heard(&spy.news(&mut stage), &["Key {"]));
    assert!(heard(&program.news(&mut stage), &["Key {"]));
}

// --- Clipboard -----------------------------------------------------------------------------

#[test]
fn only_the_window_in_use_sees_the_clipboard() {
    let mut stage = Stage::new();
    let mut from = Program::start(&mut stage, false);
    let mut to = Program::start(&mut stage, false);
    to.tile(&mut stage);
    from.tile(&mut stage);
    from.listen(&mut stage);
    let device = |program: &Program| {
        let manager = program.bind::<WlDataDeviceManager>();
        manager.get_data_device(&program.bind::<WlSeat>(), &program.handle(), ())
    };
    let _listening = device(&to);
    let ours = device(&from);
    stage.type_key(KEY_A);
    from.sync(&mut stage);
    let source = from
        .bind::<WlDataDeviceManager>()
        .create_data_source(&from.handle(), ());
    source.offer("text/plain".into());
    ours.set_selection(Some(&source), from.heard.serial);
    from.sync(&mut stage);
    assert!(to.news(&mut stage).iter().all(|e| !e.contains("clipboard")));

    stage.click(100.0, 100.0);
    let news = to.news(&mut stage);
    assert!(
        heard(&news, &["clipboard Selection { id: Some"]),
        "{news:?}"
    );
    assert!(heard(&news, &["Offer", "text/plain"]), "{news:?}");
    let (_reader, writer) = UnixStream::pair().unwrap();
    to.heard.offers[0].receive("text/plain".into(), writer.as_fd());
    to.sync(&mut stage);
    assert!(heard(&from.news(&mut stage), &["Send", "text/plain"]));

    stage.run(Command::ClearClipboard);
    let news = to.news(&mut stage);
    assert!(
        heard(&news, &["clipboard Selection { id: None"]),
        "{news:?}"
    );
}

// --- Bars and launchers --------------------------------------------------------------------

#[test]
fn a_bar_keeps_its_strip_and_a_launcher_takes_the_keys() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let mut shell = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    program.listen(&mut stage);
    shell.bar(&mut stage, 30, KeyboardInteractivity::None);
    program.sync(&mut stage);
    assert_eq!(program.wanted(&window), (976, 746));
    stage.type_key(KEY_A);
    assert!(heard(&program.news(&mut stage), &["Key {"]));

    shell.listen(&mut stage);
    let launcher = shell.bar(&mut stage, 40, KeyboardInteractivity::Exclusive);
    stage.type_key(KEY_A);
    assert!(heard(&shell.news(&mut stage), &["Key {"]));
    assert!(!heard(&program.news(&mut stage), &["Key {"]));
    launcher.attach(None, 0, 0);
    launcher.commit();
    shell.sync(&mut stage);
    stage.type_key(KEY_A);
    assert!(heard(&program.news(&mut stage), &["Key {"]));
}

// --- Lock ----------------------------------------------------------------------------------

#[test]
fn nothing_gets_past_the_lock() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let mut shell = Program::start(&mut stage, false);
    let mut locker = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    shell.bar(&mut stage, 30, KeyboardInteractivity::None);
    program.listen(&mut stage);
    locker.listen(&mut stage);
    stage.click(100.0, 100.0);
    program.sync(&mut stage);
    program.popup(&mut stage, &window.shell, MENU, true);
    let (lock, surface) = locker.lock(&mut stage);
    assert!(stage.state.lock.is_locked());
    stage.state.lock_shown_on("TEST-1");
    let news = locker.news(&mut stage);
    assert!(heard(&news, &["Locked"]), "{news:?}");
    let shown = stage.state.scene(0);
    assert!(
        matches!(&shown[..], [SceneItem::Surface { window: None, .. }]),
        "{shown:?}"
    );

    program.news(&mut stage);
    stage.type_key(KEY_A);
    stage.click(500.0, 400.0);
    stage.finger(500.0, 400.0);
    stage.lift();
    // Keybindings do nothing either.
    stage.with_super(KEY_SPACE);
    assert!(!stage.state.layout.floats("1"));
    let news = program.news(&mut stage);
    assert!(
        news.iter().all(|event| !event.contains("Key {")),
        "{news:?}"
    );
    assert!(
        !heard(&news, &["Button"]) && !heard(&news, &["Down"]),
        "{news:?}"
    );
    let news = locker.news(&mut stage);
    for event in ["Key {", "Button", "Down"] {
        assert!(heard(&news, &[event]), "{event}: {news:?}");
    }

    lock.unlock_and_destroy();
    surface.destroy();
    locker.sync(&mut stage);
    assert!(!stage.state.lock.is_locked());
    assert!(locker.is_connected(&mut stage));
    stage.type_key(KEY_A);
    assert!(heard(&program.news(&mut stage), &["Key {"]));
}

#[test]
fn the_screen_stays_locked_when_the_locker_dies() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let mut locker = Program::start(&mut stage, false);
    program.tile(&mut stage);
    program.listen(&mut stage);
    locker.lock(&mut stage);
    drop(locker);
    stage.turn();
    stage.turn();
    assert!(stage.state.lock.is_locked());
    assert_eq!(stage.shown(), 0);
    stage.type_key(KEY_A);
    assert!(!heard(&program.news(&mut stage), &["Key {"]));
    // Windows that open now stay out of sight.
    program.tile(&mut stage);
    assert_eq!(stage.shown(), 0);

    // Another locker can take over, and only then can the screen be unlocked.
    let mut second = Program::start(&mut stage, false);
    let (lock, _) = second.lock(&mut stage);
    stage.state.lock_shown_on("TEST-1");
    assert!(heard(&second.news(&mut stage), &["Locked"]));
    lock.unlock_and_destroy();
    second.sync(&mut stage);
    assert!(!stage.state.lock.is_locked());
    assert_eq!(stage.shown(), 2);
}

#[test]
fn a_second_locker_is_turned_away() {
    let mut stage = Stage::new();
    let mut first = Program::start(&mut stage, false);
    let mut second = Program::start(&mut stage, false);
    first.lock(&mut stage);
    stage.state.lock_shown_on("TEST-1");
    let lock = second
        .bind::<ExtSessionLockManagerV1>()
        .lock(&second.handle(), ());
    let news = second.news(&mut stage);
    assert!(heard(&news, &["Finished"]), "{news:?}");
    lock.destroy();
    second.sync(&mut stage);
    assert!(stage.state.lock.is_locked());
}

// --- Limits --------------------------------------------------------------------------------

#[test]
fn a_sandbox_does_not_see_the_powerful_protocols() {
    let mut stage = Stage::with(|config| config.security.allow_input_methods = true);
    let trusted = Program::start(&mut stage, false);
    let boxed = Program::start(&mut stage, true);
    let powerful = [
        "zwlr_layer_shell_v1",
        "ext_session_lock_manager_v1",
        "wp_security_context_manager_v1",
        "zwp_input_method_manager_v2",
        "zwp_virtual_keyboard_manager_v1",
    ];
    for name in powerful {
        assert!(trusted.heard.globals.contains_key(name), "{name}");
        assert!(!boxed.heard.globals.contains_key(name), "{name}");
    }
    assert!(boxed.has::<XdgWmBase>() && boxed.has::<WlCompositor>());
}

#[test]
fn input_methods_are_off_unless_allowed() {
    let mut stage = Stage::new();
    let program = Program::start(&mut stage, false);
    for name in [
        "zwp_input_method_manager_v2",
        "zwp_virtual_keyboard_manager_v1",
    ] {
        assert!(!program.heard.globals.contains_key(name), "{name}");
    }
}

#[test]
fn no_program_can_watch_the_screen_or_the_clipboard() {
    let mut stage = Stage::new();
    let program = Program::start(&mut stage, false);
    for global in program.heard.globals.keys() {
        for word in [
            "screencopy",
            "capture",
            "export_dmabuf",
            "data_control",
            "toplevel_list",
        ] {
            assert!(!global.contains(word), "{global}");
        }
    }
}

#[test]
fn a_program_cannot_take_the_focus_by_itself() {
    let mut stage = Stage::new();
    let mut pushy = Program::start(&mut stage, false);
    let mut program = Program::start(&mut stage, false);
    let window = pushy.tile(&mut stage);
    program.tile(&mut stage);
    let activation = pushy.bind::<XdgActivationV1>();
    let token = activation.get_activation_token(&pushy.handle(), ());
    token.commit();
    let news = pushy.news(&mut stage);
    let token = news
        .iter()
        .find_map(|event| event.split("token: \"").nth(1)?.split('"').next())
        .expect("an answer");
    activation.activate(token.to_owned(), &window.surface);
    activation.activate("made-up".into(), &window.surface);
    pushy.sync(&mut stage);
    assert_eq!(stage.focused(), Some("2"));
}

#[test]
fn a_click_in_one_window_can_bring_another_to_the_front() {
    let mut stage = Stage::new();
    let mut browser = Program::start(&mut stage, false);
    let mut mail = Program::start(&mut stage, false);
    let window = browser.tile(&mut stage);
    let link = mail.tile(&mut stage);
    mail.listen(&mut stage);
    stage.click(800.0, 300.0);
    mail.sync(&mut stage);
    let activation = mail.bind::<XdgActivationV1>();
    let token = activation.get_activation_token(&mail.handle(), ());
    token.set_serial(mail.heard.serial, &mail.bind::<WlSeat>());
    token.set_surface(&link.surface);
    token.commit();
    let news = mail.news(&mut stage);
    let token = news
        .iter()
        .find_map(|event| event.split("token: \"").nth(1)?.split('"').next())
        .expect("an answer");
    browser
        .bind::<XdgActivationV1>()
        .activate(token.to_owned(), &window.surface);
    browser.sync(&mut stage);
    assert_eq!(stage.focused(), Some("1"));
}

// --- Screens -------------------------------------------------------------------------------

#[test]
fn windows_survive_the_loss_of_their_screen() {
    let mut stage = Stage::new();
    let second = screen("TEST-2", 600, 400);
    stage.state.add_output(second.clone());
    let mut program = Program::start(&mut stage, false);
    let first = program.tile(&mut stage);
    stage.run(Command::FocusOutput(moss_ipc::Direction::Right));
    let window = program.tile(&mut stage);
    assert_eq!(program.wanted(&window), (576, 376));
    assert!(stage.rect("2").x >= 1000);

    stage.state.remove_output(&second);
    program.sync(&mut stage);
    assert_eq!(stage.state.layout.outputs.len(), 1);
    assert!(stage.state.layout.window("2").is_some());
    stage.state.add_output(screen("TEST-2", 600, 400));
    program.sync(&mut stage);
    assert!(stage.rect("2").x >= 1000, "it goes back to its screen");
    assert_eq!(program.wanted(&window), (576, 376));
    assert_eq!(program.wanted(&first), (976, 776));
}

#[test]
fn without_any_screen_programs_go_on() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    program.bar(&mut stage, 30, KeyboardInteractivity::None);
    let only = stage.screen.clone();
    stage.state.remove_output(&only);
    program.sync(&mut stage);
    stage.click(100.0, 100.0);
    stage.type_key(KEY_A);
    program.tile(&mut stage);
    stage.state.add_output(screen("OTHER-1", 640, 480));
    program.sync(&mut stage);
    assert!(program.is_connected(&mut stage));
    let (width, height) = program.wanted(&window);
    assert!(width < 320 && height <= 456, "{width}x{height}");
}

// --- Programs that mean harm ---------------------------------------------------------------

#[test]
fn nonsense_on_the_wire_ends_only_the_one_who_sent_it() {
    let mut stage = Stage::new();
    for garbage in [
        vec![0xff; 4096],
        vec![0; 64],
        // A message that claims to be 65532 bytes long, and one of no length.
        vec![1, 0, 0, 0, 0, 0, 0xfc, 0xff, 1, 2, 3, 4],
        vec![1, 0, 0, 0, 1, 0, 0, 0],
        // An object that does not exist.
        vec![0x40, 0xe2, 1, 0, 0, 0, 12, 0, 9, 9, 9, 9],
    ] {
        let mut program = Program::start(&mut stage, false);
        program.tile(&mut stage);
        program.raw.write_all(&garbage).unwrap();
        stage.turn();
        stage.turn();
        drop(program);
        stage.turn();
        assert!(stage.state.windows.is_empty());
        stage.assert_alive();
    }
}

#[test]
fn absurd_numbers_are_survived() {
    let mut stage = Stage::new();
    const EXTREMES: [i32; 7] = [i32::MIN, i32::MIN + 1, -1, 0, 1, i32::MAX - 1, i32::MAX];
    for a in EXTREMES {
        for b in EXTREMES {
            let mut program = Program::start(&mut stage, false);
            let window = program.tile(&mut stage);
            // Some of these are errors, and then the program is thrown out. That is fine.
            window.toplevel.set_min_size(a, b);
            window.toplevel.set_max_size(b, a);
            window.surface.commit();
            program.sync(&mut stage);

            let mut program = Program::start(&mut stage, false);
            let window = program.tile(&mut stage);
            window.shell.set_window_geometry(a, b, a.max(1), b.max(1));
            window.surface.set_input_region(None);
            window.surface.damage(a, b, b, a);
            window.surface.commit();
            program.sync(&mut stage);
            let place = Place {
                anchor: (a, b, a.max(0), b.max(0)),
                size: (b.max(1), a.max(1)),
                offset: (a, b),
            };
            let surface = program.surface();
            let shell =
                program
                    .bind::<XdgWmBase>()
                    .get_xdg_surface(&surface, &program.handle(), ());
            let positioner = program.positioner(place);
            shell.get_popup(Some(&window.shell), &positioner, &program.handle(), ());
            surface.commit();
            program.sync(&mut stage);
            program.paint(&surface, 10, 10);
            program.sync(&mut stage);
            stage.point(f64::from(a.clamp(0, 900)), 300.0);
        }
    }
    stage.assert_alive();
}

#[test]
fn absurd_bars_do_not_take_the_screen_away() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    for (zone, margin) in [
        (i32::MAX, 0),
        (i32::MAX, i32::MAX),
        (i32::MIN, i32::MIN),
        (100, i32::MAX),
    ] {
        let mut hostile = Program::start(&mut stage, false);
        let surface = hostile.surface();
        let layer = hostile.bind::<ZwlrLayerShellV1>().get_layer_surface(
            &surface,
            None,
            Layer::Overlay,
            "x".repeat(2000),
            &hostile.handle(),
            (),
        );
        layer.set_size(u32::MAX, u32::MAX);
        layer.set_anchor(zwlr_layer_surface_v1::Anchor::Top);
        layer.set_exclusive_zone(zone);
        layer.set_margin(margin, margin, margin, margin);
        surface.commit();
        hostile.sync(&mut stage);
        hostile.paint(&surface, 10, 10);
        hostile.sync(&mut stage);
        program.sync(&mut stage);
        let (width, height) = program.wanted(&window);
        assert!(width >= 1 && height >= 1, "{width}x{height}");
        drop(hostile);
        program.sync(&mut stage);
        assert_eq!(program.wanted(&window), (976, 776));
    }
    stage.assert_alive();
}

#[test]
fn a_huge_picture_stays_within_its_tile() {
    let mut stage = Stage::new();
    let mut hostile = Program::start(&mut stage, false);
    let mut program = Program::start(&mut stage, false);
    hostile.window(&mut stage, 8000, 4000);
    program.tile(&mut stage);
    let tile = stage.rect("1");
    let scene = stage.state.scene(0);
    let clips = scene.iter().filter_map(|item| match item {
        SceneItem::Surface {
            window: Some(id),
            clip,
            ..
        } if id == "1" => Some(*clip),
        _ => None,
    });
    assert_eq!(clips.collect::<Vec<_>>(), [Some(tile)]);
    program.listen(&mut stage);
    stage.point(900.0, 400.0);
    assert!(
        heard(&program.news(&mut stage), &["Enter"]),
        "its tile is its own"
    );
}

#[test]
fn programs_can_vanish_in_the_middle_of_anything() {
    // While its window is dragged.
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    program.tile(&mut stage);
    for button in [BTN_LEFT, BTN_RIGHT] {
        stage.run(Command::ToggleFloating);
        let mut dragged = Program::start(&mut stage, false);
        dragged.tile(&mut stage);
        let (x, y) = {
            let id = stage.focused().unwrap().to_owned();
            stage.rect(&id).center()
        };
        stage.point(f64::from(x), f64::from(y));
        stage.key(KEY_SUPER, true);
        stage.button(button, true);
        stage.point(f64::from(x) + 9.0, f64::from(y));
        drop(dragged);
        stage.turn();
        stage.point(f64::from(x) + 30.0, f64::from(y) + 30.0);
        stage.button(button, false);
        stage.key(KEY_SUPER, false);
        assert!(stage.state.resizing.is_none());
        stage.assert_alive();
    }
    // With an open menu that has the input.
    let mut menu = Program::start(&mut stage, false);
    let window = menu.tile(&mut stage);
    menu.listen(&mut stage);
    let rect = stage.rect(stage.focused().unwrap());
    stage.click(f64::from(rect.x) + 20.0, f64::from(rect.y) + 20.0);
    menu.sync(&mut stage);
    menu.popup(&mut stage, &window.shell, MENU, true);
    assert!(stage.state.popup_grab.is_some());
    drop(menu);
    stage.turn();
    stage.turn();
    program.listen(&mut stage);
    stage.type_key(KEY_A);
    assert!(heard(&program.news(&mut stage), &["Key {"]));
    stage.assert_alive();
    // While a finger is on it, and while it drags something.
    let mut touched = Program::start(&mut stage, false);
    touched.tile(&mut stage);
    touched.listen(&mut stage);
    let (x, y) = stage.rect(stage.focused().unwrap()).center();
    stage.finger(f64::from(x), f64::from(y));
    drop(touched);
    stage.turn();
    stage.finger_to(20.0, 20.0);
    stage.lift();
    stage.assert_alive();
}

#[test]
fn objects_destroyed_in_the_wrong_order_harm_nobody() {
    let mut stage = Stage::new();
    for order in 0..6 {
        let mut program = Program::start(&mut stage, false);
        let window = program.tile(&mut stage);
        program.listen(&mut stage);
        let rect = stage.rect(stage.focused().unwrap());
        stage.click(f64::from(rect.x) + 20.0, f64::from(rect.y) + 20.0);
        program.sync(&mut stage);
        let menu = program.popup(&mut stage, &window.shell, MENU, true);
        let submenu = program.popup(&mut stage, &menu.shell, MENU, true);
        match order {
            0 => window.surface.destroy(),
            1 => window.toplevel.destroy(),
            2 => menu.popup.destroy(),
            3 => menu.surface.destroy(),
            4 => submenu.surface.destroy(),
            _ => window.shell.destroy(),
        }
        program.sync(&mut stage);
        stage.click(500.0, 500.0);
        stage.type_key(KEY_A);
        drop(program);
        stage.turn();
        stage.turn();
        assert!(!stage.state.keyboard.is_grabbed(), "{order}");
        stage.assert_alive();
    }
}

#[test]
fn a_menu_without_a_window_is_survived() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let surface = program.surface();
    let shell = program
        .bind::<XdgWmBase>()
        .get_xdg_surface(&surface, &program.handle(), ());
    let positioner = program.positioner(MENU);
    let popup = shell.get_popup(None, &positioner, &program.handle(), ());
    popup.grab(&program.bind::<WlSeat>(), 1);
    surface.commit();
    program.sync(&mut stage);
    program.paint(&surface, 20, 20);
    program.sync(&mut stage);
    assert_eq!(stage.shown(), 0);
    stage.assert_alive();
}

#[test]
fn many_windows_still_fit() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let windows: Vec<TestWindow> = (0..150).map(|_| program.tile(&mut stage)).collect();
    assert_eq!(stage.state.windows.len(), 150);
    for window in &stage.state.layout.workspaces[&1].windows {
        assert!(window.rect.width >= 1 && window.rect.height >= 1);
    }
    windows.iter().for_each(TestWindow::close);
    program.sync(&mut stage);
    assert!(stage.state.windows.is_empty());
    assert!(program.is_connected(&mut stage));
}

#[test]
fn parts_of_a_window_get_the_pointer_too() {
    let mut stage = Stage::new();
    let mut program = Program::start(&mut stage, false);
    let window = program.tile(&mut stage);
    let part = program.surface();
    let subsurface = program.bind::<WlSubcompositor>().get_subsurface(
        &part,
        &window.surface,
        &program.handle(),
        (),
    );
    subsurface.set_position(50, 60);
    program.paint(&part, 100, 100);
    window.surface.commit();
    program.listen(&mut stage);
    stage.point(12.0 + 50.0 + 5.0, 12.0 + 60.0 + 7.0);
    let news = program.news(&mut stage);
    let id = part.id().to_string();
    assert!(heard(&news, &["Enter", &id, "5.0", "7.0"]), "{news:?}");
}

/// A generator of numbers that are the same in every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as u32 % sides
    }

    fn position(&mut self) -> (f64, f64) {
        (f64::from(self.roll(2000)), f64::from(self.roll(900)))
    }
}

/// Everything at once, in any order, and whatever comes of it must hold together. A longer run
/// is `MOSS_TEST_SESSIONS=500 cargo test -p moss wild`.
#[test]
fn a_wild_session_holds_together() {
    let sessions = std::env::var("MOSS_TEST_SESSIONS").ok();
    let sessions: u64 = sessions.map_or(12, |number| number.parse().unwrap());
    for seed in 1..=sessions {
        let mut stage = Stage::with(|config| config.general.focus_follows_mouse = seed % 2 == 0);
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        // Each with its windows, and the menu that is open.
        let mut programs: Vec<(Program, Vec<TestWindow>, Option<Popup>)> = Vec::new();
        let mut second: Option<Output> = None;
        for _ in 0..250 {
            match dice.roll(20) {
                0 | 1 if programs.len() < 6 => {
                    let mut program = Program::start(&mut stage, dice.roll(4) == 0);
                    program.listen(&mut stage);
                    programs.push((program, Vec::new(), None));
                }
                2..=4 if !programs.is_empty() => {
                    let index = dice.roll(programs.len() as u32) as usize;
                    let (program, windows, _) = &mut programs[index];
                    windows.push(program.tile(&mut stage));
                }
                5 if !programs.is_empty() => {
                    let index = dice.roll(programs.len() as u32) as usize;
                    drop(programs.remove(index));
                    stage.turn();
                }
                6 if !programs.is_empty() => {
                    let index = dice.roll(programs.len() as u32) as usize;
                    let (program, windows, menu) = &mut programs[index];
                    menu.take().iter().for_each(Popup::close);
                    if let Some(window) = windows.pop() {
                        window.close();
                    }
                    program.sync(&mut stage);
                }
                7 if !programs.is_empty() => {
                    let index = dice.roll(programs.len() as u32) as usize;
                    let (program, windows, menu) = &mut programs[index];
                    menu.take().iter().for_each(Popup::close);
                    if let Some(window) = windows.last().cloned() {
                        let grab = dice.roll(2) == 0;
                        *menu = Some(program.popup(&mut stage, &window.shell, MENU, grab));
                    }
                }
                8 if !programs.is_empty() => {
                    let index = dice.roll(programs.len() as u32) as usize;
                    let (program, windows, _) = &mut programs[index];
                    if let Some(window) = windows.first().cloned() {
                        match dice.roll(5) {
                            0 => window.toplevel.set_fullscreen(None),
                            1 => window.toplevel.unset_fullscreen(),
                            2 => window.toplevel.set_maximized(),
                            3 => window.toplevel.set_min_size(300, 300),
                            _ => window.toplevel.set_max_size(400, 350),
                        }
                        program.fill(&mut stage, &window);
                    }
                }
                9 | 10 => {
                    let (x, y) = dice.position();
                    stage.point(x, y);
                }
                11 => {
                    let pressed = dice.roll(2) == 0;
                    stage.button([BTN_LEFT, BTN_RIGHT][dice.roll(2) as usize], pressed);
                }
                12 => stage.key(KEY_SUPER, dice.roll(2) == 0),
                13 => stage.type_key([KEY_A, KEY_SPACE, KEY_L][dice.roll(3) as usize]),
                14 => {
                    let (x, y) = dice.position();
                    match dice.roll(3) {
                        0 => stage.finger(x, y),
                        1 => stage.finger_to(x, y),
                        _ => stage.lift(),
                    }
                }
                15 => match second.take() {
                    Some(output) => stage.state.remove_output(&output),
                    None => {
                        let output = screen("TEST-2", 800, 600);
                        stage.state.add_output(output.clone());
                        second = Some(output);
                    }
                },
                16 => {
                    let number = dice.roll(9) as u8 + 1;
                    stage.run(match dice.roll(2) {
                        0 => Command::SwitchWorkspace(number),
                        _ => Command::MoveToWorkspace(number),
                    });
                }
                _ => {
                    use moss_ipc::Direction::{Down, Left, Right, Up};
                    let direction = [Left, Right, Up, Down][dice.roll(4) as usize].clone();
                    stage.run(match dice.roll(9) {
                        0 => Command::ToggleFloating,
                        1 => Command::ToggleFullscreen,
                        2 => Command::ToggleMaximized,
                        3 => Command::NextLayout,
                        4 => Command::MoveWindow(direction),
                        5 => Command::FocusOutput(direction),
                        6 => Command::MoveToOutput(direction),
                        7 => Command::Resize {
                            direction,
                            pixels: dice.roll(500),
                        },
                        _ => Command::FocusDirection(direction),
                    });
                }
            }
            stage.turn();
            assert_holds_together(&stage);
        }
        for (program, ..) in &mut programs {
            assert!(program.is_connected(&mut stage), "seed {seed}");
        }
        drop(programs);
        stage.turn();
        stage.turn();
        assert!(stage.state.windows.is_empty() && stage.state.unmapped.is_empty());
        for button in [BTN_LEFT, BTN_RIGHT] {
            stage.button(button, false);
        }
        stage.lift();
        stage.key(KEY_SUPER, false);
        stage.assert_alive();
    }
}

fn assert_holds_together(stage: &Stage) {
    let state = &stage.state;
    let mut known: Vec<&str> = Vec::new();
    for workspace in state.layout.workspaces.values() {
        for window in &workspace.windows {
            assert!(!known.contains(&window.id.as_str()), "{} twice", window.id);
            known.push(&window.id);
        }
    }
    assert_eq!(known.len(), state.windows.len());
    assert!(state.windows.iter().all(|w| known.contains(&w.id.as_str())));
    // No workspace is on two screens, and every screen has one.
    let mut visible: Vec<u8> = state.layout.outputs.iter().map(|o| o.workspace).collect();
    visible.sort_unstable();
    visible.dedup();
    assert_eq!(visible.len(), state.layout.outputs.len());
    for (index, output) in state.layout.outputs.iter().enumerate() {
        for item in state.scene(index) {
            if let SceneItem::Surface {
                clip: Some(clip), ..
            } = item
            {
                assert!(
                    clip.width >= 1 && clip.height >= 1,
                    "{clip:?} on {output:?}"
                );
            }
        }
    }
    let at = state.pointer.current_location();
    let on_a_screen = |o: &crate::state::OutputModel| o.rect.contains(at.x, at.y);
    assert!(state.layout.outputs.iter().any(on_a_screen), "{at:?}");
}
