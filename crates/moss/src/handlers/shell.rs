//! Windows: xdg-shell, their decorations, and who may bring one to the front.

use crate::{
    grabs::Drag,
    handlers::wayland::{has_buffer, size_limits, window_geometry, WaylandState},
    state::{NewWindow, Rect, Window},
};
use moss_ipc::Command;
use smithay::{
    delegate_kde_decoration, delegate_xdg_activation, delegate_xdg_decoration,
    delegate_xdg_foreign, delegate_xdg_shell,
    desktop::PopupKind,
    input::Seat,
    output::Output,
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel::{ResizeEdge, State, WmCapabilities},
        },
        wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeMode,
        wayland_server::{
            protocol::{wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface},
            Resource,
        },
    },
    utils::{Logical, Serial, Size},
    wayland::{
        compositor::with_states,
        seat::WaylandFocus,
        shell::{
            kde::decoration::{KdeDecorationHandler, KdeDecorationState},
            xdg::{
                decoration::XdgDecorationHandler, PopupSurface, PositionerState, ToplevelSurface,
                XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
            },
        },
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
    },
};
use std::time::Duration;

/// What a client can ask for. There is no window menu, and nowhere to minimize to.
pub const CAPABILITIES: [WmCapabilities; 2] =
    [WmCapabilities::Fullscreen, WmCapabilities::Maximize];
pub const KDE_SERVER_SIDE: KdeMode = KdeMode::Server;

/// How long a token for the focus can be used after the click or key it stands for.
const TOKEN_LIFETIME: Duration = Duration::from_secs(10);

/// A window's surface and its name in the layout.
#[derive(Debug)]
pub struct WindowEntry {
    pub toplevel: ToplevelSurface,
    /// Empty until the window has shown something.
    pub id: String,
    /// Whether the right and the bottom edge stay in place when the client changes its size,
    /// because the opposite edges are the ones being dragged.
    pub anchored: (bool, bool),
    /// Whether it asked for the whole screen before it was shown.
    wants_fullscreen: bool,
}

impl WindowEntry {
    fn new(toplevel: ToplevelSurface) -> Self {
        Self {
            toplevel,
            id: String::new(),
            anchored: (false, false),
            wants_fullscreen: false,
        }
    }

    /// Where the window is drawn. A tiled one has its tile. A floating one is as large as its
    /// client has drawn it, which lags behind while it is being resized.
    pub fn area(&self, window: &Window, floats: bool, drawn: Size<i32, Logical>) -> Rect {
        let (width, height) = (drawn.w.max(1) as u32, drawn.h.max(1) as u32);
        if window.fullscreen {
            let smaller = width < window.rect.width || height < window.rect.height;
            return if smaller {
                window
                    .rect
                    .centered(width.min(window.rect.width), height.min(window.rect.height))
            } else {
                window.rect
            };
        }
        if !floats || window.maximized {
            return window.rect;
        }
        let (from_right, from_bottom) = self.anchored;
        Rect {
            x: if from_right {
                window.rect.right().saturating_sub_unsigned(width)
            } else {
                window.rect.x
            },
            y: if from_bottom {
                window.rect.bottom().saturating_sub_unsigned(height)
            } else {
                window.rect.y
            },
            width,
            height,
        }
    }
}

fn title_and_app_id(surface: &WlSurface) -> (String, String) {
    with_states(surface, |states| {
        let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() else {
            return Default::default();
        };
        let Ok(data) = data.lock() else {
            return Default::default();
        };
        let text = |text: &Option<String>| text.clone().unwrap_or_default();
        (text(&data.title), text(&data.app_id))
    })
}

/// Whether the client has drawn what it was last asked for.
fn is_settled(toplevel: &ToplevelSurface) -> bool {
    !toplevel.has_pending_changes()
        && with_states(toplevel.wl_surface(), |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>();
            data.and_then(|data| data.lock().ok())
                .is_some_and(|data| data.pending_configures().is_empty())
        })
}

impl WaylandState {
    pub fn window_entry(&self, surface: &WlSurface) -> Option<&WindowEntry> {
        let mut windows = self.windows.iter();
        windows.find(|window| window.toplevel.wl_surface() == surface)
    }

    fn describe(&self, entry: &WindowEntry) -> NewWindow {
        let surface = entry.toplevel.wl_surface();
        let (title, app_id) = title_and_app_id(surface);
        let parent = entry.toplevel.parent();
        let (min_size, max_size) = size_limits(surface);
        let fixed = min_size != (0, 0) && min_size == max_size;
        NewWindow {
            title,
            app_id,
            floating: parent.is_some() || fixed,
            parent: parent
                .and_then(|parent| self.window_entry(&parent))
                .map(|parent| parent.id.clone()),
            fullscreen: entry.wants_fullscreen,
            min_size,
            max_size,
        }
    }

    /// Follows a window from its first commit, which asks for a size, over the first picture,
    /// which opens it, to an empty one, which closes it.
    pub fn window_committed(&mut self, root: &WlSurface, itself: bool) {
        let is_root = |entry: &WindowEntry| entry.toplevel.wl_surface() == root;
        if let Some(index) = self.unmapped.iter().position(is_root) {
            if !itself {
                return;
            }
            if has_buffer(root) {
                let entry = self.unmapped.remove(index);
                self.open_window(entry);
            } else if !self.unmapped[index].toplevel.is_initial_configure_sent() {
                self.send_first_configure(index);
            }
            return;
        }
        let Some(index) = self.windows.iter().position(is_root) else {
            return;
        };
        if !has_buffer(root) {
            // The client has taken the window off the screen. It may come back.
            let mut entry = self.windows.remove(index);
            let id = std::mem::take(&mut entry.id);
            entry.anchored = (false, false);
            entry.toplevel.reset_initial_configure_sent();
            self.unmapped.push(entry);
            self.forget_window(&id, root);
            return;
        }
        let entry = &self.windows[index];
        let (id, anchored) = (entry.id.clone(), entry.anchored);
        let settled = is_settled(&entry.toplevel);
        let (min_size, max_size) = size_limits(root);
        if let Some(window) = self.layout.window_mut(&id) {
            (window.min_size, window.max_size) = (min_size, max_size);
        }
        if settled {
            let size = window_geometry(root).size;
            let size = (size.w.max(1) as u32, size.h.max(1) as u32);
            self.layout.float_resized(&id, size, anchored.0, anchored.1);
            if self.resizing.as_ref() != Some(&id) {
                self.windows[index].anchored = (false, false);
            }
        }
    }

    fn send_first_configure(&mut self, index: usize) {
        let entry = &self.unmapped[index];
        let new = self.describe(entry);
        let size = self.layout.preview_size(&new);
        let area = self.layout.outputs[self.layout.active_output].usable_area();
        let fullscreen = new.fullscreen;
        entry.toplevel.with_pending_state(|state| {
            state.size = size.map(as_size);
            state.bounds = Some(as_size((area.width, area.height)));
            state.decoration_mode = Some(DecorationMode::ServerSide);
            set(&mut state.states, State::Activated, true);
            set(&mut state.states, State::Fullscreen, fullscreen);
            let tiled = size.is_some() && !fullscreen;
            for edge in TILED {
                set(&mut state.states, edge, tiled);
            }
        });
        entry.toplevel.send_configure();
    }

    /// Notes what a window should be like that has not shown anything yet. Returns whether it is
    /// one of those.
    fn ask_before_opening(&mut self, toplevel: &ToplevelSurface, fullscreen: bool) -> bool {
        let mut unmapped = self.unmapped.iter();
        let Some(index) = unmapped.position(|entry| entry.toplevel == *toplevel) else {
            return false;
        };
        self.unmapped[index].wants_fullscreen = fullscreen;
        if toplevel.is_initial_configure_sent() {
            self.send_first_configure(index);
        }
        true
    }

    fn open_window(&mut self, mut entry: WindowEntry) {
        let new = self.describe(&entry);
        let (id, events) = self.layout.open_window(new);
        entry.id.clone_from(&id);
        let size = window_geometry(entry.toplevel.wl_surface()).size;
        let size = (size.w.max(1) as u32, size.h.max(1) as u32);
        self.layout.float_resized(&id, size, false, false);
        self.windows.push(entry);
        self.layout.publish(&events);
    }

    fn forget_window(&mut self, id: &str, surface: &WlSurface) {
        if self.resizing.as_deref() == Some(id) {
            self.resizing = None;
        }
        for output in &self.outputs {
            output.leave(surface);
        }
        let events = self.layout.remove_window(id);
        self.layout.publish(&events);
        self.needs_redraw = true;
    }

    /// Tells every client the size and state its window should have.
    pub fn update_windows(&mut self) {
        let focused = self.layout.focused_window().map(|window| window.id.clone());
        let locked = self.lock.is_locked();
        let mut moved = Vec::new();
        for entry in &self.windows {
            let Some(window) = self.layout.window(&entry.id) else {
                continue;
            };
            let floats = self.layout.floats(&entry.id);
            let active = !locked && focused.as_ref() == Some(&entry.id);
            let free = floats && !window.fullscreen && !window.maximized;
            let size = match window.float {
                // The client chooses the size, until it is changed by hand.
                None if free => None,
                _ => Some((window.rect.width.max(1), window.rect.height.max(1))),
            };
            let output = self.layout.output_of_window(&entry.id);
            let area =
                self.layout.outputs[output.unwrap_or(self.layout.active_output)].usable_area();
            let resizing = self.resizing.as_ref() == Some(&entry.id);
            entry.toplevel.with_pending_state(|state| {
                state.size = size.map(as_size);
                state.bounds = Some(as_size((area.width, area.height)));
                set(&mut state.states, State::Activated, active);
                set(&mut state.states, State::Fullscreen, window.fullscreen);
                let maximized = window.maximized && !window.fullscreen;
                set(&mut state.states, State::Maximized, maximized);
                set(&mut state.states, State::Resizing, resizing);
                let tiled = !floats && !window.fullscreen;
                for edge in TILED {
                    set(&mut state.states, edge, tiled);
                }
            });
            // Only sends something if the state differs from what the client last got.
            entry.toplevel.send_pending_configure();
            moved.push(entry.toplevel.wl_surface().clone());
        }
        for surface in moved {
            self.reposition_reactive_popups(&surface);
        }
    }

    /// Focuses a window that a client wants in front, if it stands for something the user just
    /// did in the focused window. Otherwise the window is only marked.
    fn activate(&mut self, surface: &WlSurface, earned: bool) {
        let Some(id) = self.window_entry(surface).map(|window| window.id.clone()) else {
            return;
        };
        let events = if earned && !self.lock.is_locked() {
            self.layout.focus_window(&id).unwrap_or_default()
        } else {
            self.layout.mark_urgent(&id)
        };
        self.layout.publish(&events);
        self.needs_redraw = true;
    }

    /// Changes a window's state as its client asks. Clients can only do this to their own
    /// windows, so the focus stays where it is.
    fn change_window(&mut self, toplevel: &ToplevelSurface, change: impl FnOnce(&mut Window)) {
        let surface = toplevel.wl_surface();
        if let Some(id) = self.window_entry(surface).map(|window| window.id.clone()) {
            if let Some(window) = self.layout.window_mut(&id) {
                change(window);
            }
            self.layout.retile();
            self.needs_redraw = true;
        }
        // The protocol wants an answer even if nothing changes.
        if toplevel.is_initial_configure_sent() {
            self.update_windows();
            toplevel.send_configure();
        }
    }
}

const TILED: [State; 4] = [
    State::TiledLeft,
    State::TiledRight,
    State::TiledTop,
    State::TiledBottom,
];

fn as_size((width, height): (u32, u32)) -> Size<i32, Logical> {
    let side = |length: u32| length.min(i32::MAX as u32) as i32;
    (side(width), side(height)).into()
}

fn set(states: &mut smithay::wayland::shell::xdg::ToplevelStateSet, state: State, on: bool) {
    if on {
        states.set(state);
    } else {
        states.unset(state);
    }
}

impl XdgShellHandler for WaylandState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.protocols.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.unmapped.push(WindowEntry::new(surface));
    }

    fn toplevel_destroyed(&mut self, toplevel: ToplevelSurface) {
        self.unmapped.retain(|entry| entry.toplevel != toplevel);
        if let Some(index) = self.windows.iter().position(|e| e.toplevel == toplevel) {
            let entry = self.windows.remove(index);
            self.forget_window(&entry.id, toplevel.wl_surface());
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.add_popup(surface, positioner);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.place_popup(&surface, positioner);
        surface.send_repositioned(token);
        self.needs_redraw = true;
    }

    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        if Seat::<Self>::from_resource(&seat).is_some_and(|seat| seat == self.seat) {
            self.grab_popup(PopupKind::Xdg(surface), serial);
        }
    }

    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.needs_redraw = true;
    }

    fn move_request(&mut self, toplevel: ToplevelSurface, _seat: WlSeat, serial: Serial) {
        let surface = toplevel.wl_surface();
        if let Some(id) = self.window_entry(surface).map(|window| window.id.clone()) {
            self.start_client_drag(surface, serial, |state, at| Drag::moving(state, &id, at));
        }
    }

    fn resize_request(
        &mut self,
        toplevel: ToplevelSurface,
        _seat: WlSeat,
        serial: Serial,
        edges: ResizeEdge,
    ) {
        let horizontal = match edges {
            ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => -1,
            ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight => 1,
            _ => 0,
        };
        let vertical = match edges {
            ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => -1,
            ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight => 1,
            _ => 0,
        };
        let surface = toplevel.wl_surface();
        if let Some(id) = self.window_entry(surface).map(|window| window.id.clone()) {
            self.start_client_drag(surface, serial, |state, at| {
                Drag::resizing(state, &id, at, (horizontal, vertical))
            });
        }
    }

    fn maximize_request(&mut self, toplevel: ToplevelSurface) {
        self.change_window(&toplevel, |window| window.maximized = window.floating);
    }

    fn unmaximize_request(&mut self, toplevel: ToplevelSurface) {
        self.change_window(&toplevel, |window| window.maximized = false);
    }

    fn fullscreen_request(&mut self, toplevel: ToplevelSurface, output: Option<WlOutput>) {
        if self.ask_before_opening(&toplevel, true) {
            return;
        }
        // The window stays on its screen. Where it goes is for the user to say.
        drop(output);
        self.change_window(&toplevel, |window| window.fullscreen = true);
    }

    fn unfullscreen_request(&mut self, toplevel: ToplevelSurface) {
        if self.ask_before_opening(&toplevel, false) {
            return;
        }
        self.change_window(&toplevel, |window| window.fullscreen = false);
    }

    fn title_changed(&mut self, toplevel: ToplevelSurface) {
        let surface = toplevel.wl_surface();
        if let Some(id) = self.window_entry(surface).map(|window| window.id.clone()) {
            self.layout.set_title(&id, &title_and_app_id(surface).0);
        }
    }

    fn app_id_changed(&mut self, toplevel: ToplevelSurface) {
        let surface = toplevel.wl_surface();
        if let Some(id) = self.window_entry(surface).map(|window| window.id.clone()) {
            self.layout.set_app_id(&id, &title_and_app_id(surface).1);
        }
    }
}

impl XdgDecorationHandler for WaylandState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // Windows have a border and no title bar, whatever the client would prefer.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        XdgDecorationHandler::new_decoration(self, toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        XdgDecorationHandler::new_decoration(self, toplevel);
    }
}

impl KdeDecorationHandler for WaylandState {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.protocols.kde_decoration
    }
}

impl XdgActivationHandler for WaylandState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.protocols.activation
    }

    /// Accepts a token that stands for a click or key in the focused window.
    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        let Some((serial, seat)) = data.serial else {
            return false;
        };
        if !Seat::<Self>::from_resource(&seat).is_some_and(|seat| seat == self.seat) {
            return false;
        }
        let Some(focus) = self.keyboard.current_focus() else {
            return false;
        };
        let same_client =
            data.client_id.is_some() && focus.client().map(|client| client.id()) == data.client_id;
        let recent = self
            .keyboard
            .last_enter()
            .is_some_and(|enter| serial.is_no_older_than(&enter));
        same_client && recent
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        let earned = data.timestamp.elapsed() < TOKEN_LIFETIME;
        self.activate(&surface, earned);
        self.protocols.activation.remove_token(&token);
        self.protocols
            .activation
            .retain_tokens(|_, data| data.timestamp.elapsed() < TOKEN_LIFETIME);
    }
}

impl XdgForeignHandler for WaylandState {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.protocols.foreign
    }
}

impl WaylandState {
    /// The output a client asked for, or the one in use.
    pub fn output_for_client(&self, output: Option<WlOutput>) -> Option<Output> {
        let wanted = output.as_ref().and_then(Output::from_resource);
        wanted
            .filter(|wanted| self.outputs.contains(wanted))
            .or_else(|| self.output(self.layout.active_output).cloned())
    }

    /// Runs a command as if it came from the socket.
    pub fn run_command(&mut self, command: &Command) {
        match self.layout.apply(command) {
            Ok(events) => self.layout.publish(&events),
            Err(error) => eprintln!("moss: {error}"),
        }
        self.needs_redraw = true;
    }

    pub fn same_client(a: &WlSurface, b: &WlSurface) -> bool {
        a.same_client_as(&b.id())
    }
}

delegate_xdg_shell!(WaylandState);
delegate_xdg_decoration!(WaylandState);
delegate_kde_decoration!(WaylandState);
delegate_xdg_activation!(WaylandState);
delegate_xdg_foreign!(WaylandState);
