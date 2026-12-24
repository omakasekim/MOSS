//! Smithay Wayland protocol state for the nested compositor backend.

use crate::{
    ipc_server::IpcState,
    process::spawn_shell,
    state::{CompositorState as LayoutState, LayerRequest, Rect, Reserved},
};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Serial, Transform, SERIAL_COUNTER};
use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_data_device, delegate_layer_shell, delegate_output,
    delegate_seat, delegate_shm, delegate_xdg_shell,
    input::{Seat, SeatHandler, SeatState},
    reexports::wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::{wl_buffer, wl_seat, wl_surface::WlSurface},
        Client, DisplayHandle,
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            with_states, with_surface_tree_downward, CompositorClientState, CompositorHandler,
            CompositorState, SurfaceAttributes, TraversalAction,
        },
        output::OutputHandler,
        selection::{
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            SelectionHandler,
        },
        shell::{
            wlr_layer::{
                Anchor, ExclusiveZone, Layer, LayerSurface, LayerSurfaceCachedState,
                WlrLayerShellHandler, WlrLayerShellState,
            },
            xdg::{
                PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
                XdgToplevelSurfaceData,
            },
        },
        shm::{ShmHandler, ShmState},
    },
};
use std::{os::unix::io::OwnedFd, sync::Arc};

// Linux input-event codes (KEY_*), not XKB keysyms or keycodes.
const KEY_1: u32 = 2;
const KEY_9: u32 = 10;
const KEY_Q: u32 = 16;
const KEY_D: u32 = 32;
const KEY_ENTER: u32 = 28;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_RIGHTSHIFT: u32 = 54;
const KEY_LEFT: u32 = 105;
const KEY_RIGHT: u32 = 106;
const KEY_UP: u32 = 103;
const KEY_DOWN: u32 = 108;
const KEY_LEFTMETA: u32 = 125;
const KEY_RIGHTMETA: u32 = 126;

/// Smithay reports XKB keycodes, from both the Winit and the libinput backend. They are 8
/// higher than the input-event codes in the keybinding table.
pub fn linux_input_code(xkb_keycode: u32) -> u32 {
    xkb_keycode.saturating_sub(8)
}

fn workspace_for_key(keycode: u32) -> Option<u8> {
    (KEY_1..=KEY_9)
        .contains(&keycode)
        .then(|| (keycode - KEY_1 + 1) as u8)
}

fn direction_for_key(keycode: u32) -> Option<moss_ipc::Direction> {
    match keycode {
        KEY_LEFT => Some(moss_ipc::Direction::Left),
        KEY_RIGHT => Some(moss_ipc::Direction::Right),
        KEY_UP => Some(moss_ipc::Direction::Up),
        KEY_DOWN => Some(moss_ipc::Direction::Down),
        _ => None,
    }
}

/// A bar, launcher or similar surface, and where it goes.
struct LayerEntry {
    surface: LayerSurface,
    layer: Layer,
    rect: Rect,
    /// Whether the client has said what it wants. Before its first commit it has not.
    committed: bool,
}

pub struct WaylandState {
    pub layout: LayoutState,
    pub display_handle: DisplayHandle,
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub output: Output,
    pub output_size: (i32, i32),
    pub layer_shell_state: WlrLayerShellState,
    layer_surfaces: Vec<LayerEntry>,
    pub super_pressed: bool,
    pub shift_pressed: bool,
    pub seat: Seat<Self>,
    windows: Vec<(WlSurface, String)>,
    /// Keys whose press ran a keybinding, so their release is not for the client either.
    held_bindings: Vec<u32>,
}

impl WaylandState {
    pub fn new(display_handle: DisplayHandle, layout: LayoutState) -> Self {
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let mut seat_state = SeatState::new();
        let seat = seat_state.new_wl_seat(&display_handle, "moss");
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let output = Output::new(
            "MOSS-1".into(),
            PhysicalProperties {
                size: (300, 200).into(),
                subpixel: Subpixel::Unknown,
                make: "MOSS".into(),
                model: "Nested".into(),
            },
        );
        let initial_mode = Mode {
            size: (1280, 720).into(),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(initial_mode),
            Some(Transform::Normal),
            Some(Scale::Integer(1)),
            Some((0, 0).into()),
        );
        output.set_preferred(initial_mode);
        let _output_global = output.create_global::<Self>(&display_handle);
        Self {
            layout,
            display_handle,
            compositor_state,
            xdg_shell_state,
            shm_state,
            seat_state,
            data_device_state,
            output,
            output_size: (1280, 720),
            layer_shell_state,
            layer_surfaces: Vec::new(),
            super_pressed: false,
            shift_pressed: false,
            seat,
            windows: Vec::new(),
            held_bindings: Vec::new(),
        }
    }

    /// Runs the keybinding for a key, if there is one. Returns whether the key was used up
    /// and must not reach the focused window as well.
    pub fn handle_keybinding(&mut self, keycode: u32, pressed: bool) -> bool {
        match keycode {
            KEY_LEFTMETA | KEY_RIGHTMETA => {
                self.super_pressed = pressed;
                return false;
            }
            KEY_LEFTSHIFT | KEY_RIGHTSHIFT => {
                self.shift_pressed = pressed;
                return false;
            }
            _ => {}
        }
        if !pressed {
            let held = self.held_bindings.iter().position(|key| *key == keycode);
            return held.map(|index| self.held_bindings.remove(index)).is_some();
        }
        if !self.super_pressed {
            return false;
        }
        let command = match keycode {
            KEY_ENTER => {
                spawn_command(&self.layout.terminal);
                None
            }
            KEY_D => {
                spawn_command(&self.layout.launcher);
                None
            }
            KEY_Q => Some(moss_ipc::Command::KillActive),
            key if workspace_for_key(key).is_some() => {
                let workspace = workspace_for_key(key).unwrap();
                Some(if self.shift_pressed {
                    moss_ipc::Command::MoveToWorkspace(workspace)
                } else {
                    moss_ipc::Command::SwitchWorkspace(workspace)
                })
            }
            key if direction_for_key(key).is_some() => {
                let direction = direction_for_key(key).unwrap();
                Some(if self.shift_pressed {
                    moss_ipc::Command::MoveWindow(direction)
                } else {
                    moss_ipc::Command::FocusDirection(direction)
                })
            }
            _ => return false,
        };
        self.held_bindings.push(keycode);
        if let Some(command) = command {
            if let Ok(events) = self.layout.apply(&command) {
                self.layout.publish(&events);
            }
        }
        true
    }

    /// Brings the clients in line with the layout, whatever changed it: a key, a command
    /// from the socket, or a window that opened or closed. Called once per frame.
    pub fn sync_clients(&mut self) {
        let closing = self.layout.take_close_requests();
        let focused = self.layout.focused_window().map(|window| window.id.clone());
        let mut focus = None;
        for toplevel in self.xdg_shell_state.toplevel_surfaces() {
            let surface = toplevel.wl_surface();
            let Some((_, id)) = self.windows.iter().find(|(known, _)| known == surface) else {
                continue;
            };
            if closing.contains(id) {
                toplevel.send_close();
            }
            let is_focused = focused.as_ref() == Some(id);
            if is_focused {
                focus = Some(surface.clone());
            }
            let rect = self
                .layout
                .workspaces
                .values()
                .flat_map(|workspace| &workspace.windows)
                .find(|window| &window.id == id)
                .map(|window| window.rect);
            toplevel.with_pending_state(|state| {
                if is_focused {
                    state.states.set(xdg_toplevel::State::Activated);
                } else {
                    state.states.unset(xdg_toplevel::State::Activated);
                }
                // A size of zero would leave the choice to the client.
                state.size = rect.map(|rect| {
                    let side = |length: u32| length.clamp(1, i32::MAX as u32) as i32;
                    (side(rect.width), side(rect.height)).into()
                });
            });
            // Only sends something if the state differs from what the client last got.
            toplevel.send_pending_configure();
        }
        // Without this, keys would keep going to a window that is no longer the focused one,
        // or that is not even on the visible workspace.
        if let Some(keyboard) = self.seat.get_keyboard() {
            if keyboard.current_focus() != focus {
                keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
            }
        }
    }

    /// Places the layer surfaces and reserves the strips they ask for.
    fn arrange_layers(&mut self) {
        let output = Rect {
            x: 0,
            y: 0,
            width: self.output_size.0 as u32,
            height: self.output_size.1 as u32,
        };
        let mut reserved = Reserved::default();
        for entry in self.layer_surfaces.iter_mut().filter(|e| e.committed) {
            let request = layer_request(entry.surface.wl_surface());
            entry.rect = request.place(output);
            request.reserve(&mut reserved);
            let size = (entry.rect.width as i32, entry.rect.height as i32);
            entry
                .surface
                .with_pending_state(|pending| pending.size = Some(size.into()));
            entry.surface.send_pending_configure();
        }
        self.layout.output = output;
        self.layout.reserved = reserved;
        self.layout.retile();
    }

    /// Tells every client that its last frame is on the screen.
    pub fn send_frame_callbacks(&self, time: u32) {
        let toplevels = self.xdg_shell_state.toplevel_surfaces().iter();
        let layers = self.layer_surfaces.iter();
        for surface in toplevels
            .map(|toplevel| toplevel.wl_surface())
            .chain(layers.map(|entry| entry.surface.wl_surface()))
        {
            with_surface_tree_downward(
                surface,
                (),
                |_, _, &()| TraversalAction::DoChildren(()),
                |_surface, states, &()| {
                    for callback in states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .frame_callbacks
                        .drain(..)
                    {
                        callback.done(time);
                    }
                },
                |_, _, &()| true,
            );
        }
    }

    pub fn update_output_size(&mut self, width: i32, height: i32) {
        let size = (width.max(1), height.max(1));
        if size == self.output_size {
            return;
        }
        let mode = Mode {
            size: size.into(),
            refresh: 60_000,
        };
        self.output
            .change_current_state(Some(mode), None, None, None);
        self.output_size = size;
        self.arrange_layers();
    }

    /// Everything to draw, from front to back, with the position of each surface.
    pub fn scene(&self) -> Vec<(WlSurface, (i32, i32))> {
        let layers = |wanted: [Layer; 2]| {
            wanted.into_iter().flat_map(|layer| {
                let entries = self.layer_surfaces.iter().rev();
                entries
                    .filter(move |entry| entry.committed && entry.layer == layer)
                    .map(|entry| {
                        let position = (entry.rect.x, entry.rect.y);
                        (entry.surface.wl_surface().clone(), position)
                    })
            })
        };
        let windows = self
            .layout
            .front_to_back()
            .into_iter()
            .filter_map(|window| {
                let (surface, _) = self.windows.iter().find(|(_, id)| *id == window.id)?;
                Some((surface.clone(), (window.rect.x, window.rect.y)))
            });
        layers([Layer::Overlay, Layer::Top])
            .chain(windows)
            .chain(layers([Layer::Bottom, Layer::Background]))
            .collect()
    }
}

impl IpcState for WaylandState {
    fn compositor_state(&mut self) -> &mut LayoutState {
        &mut self.layout
    }
}

impl BufferHandler for WaylandState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl XdgShellHandler for WaylandState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let wl_surface = surface.wl_surface().clone();
        let title = "Wayland window".to_owned();
        let window_id = self.layout.add_window(title.clone());
        self.windows.push((wl_surface.clone(), window_id.clone()));
        self.sync_clients();
        self.layout.publish(&[moss_ipc::Event::WindowOpened {
            window_id,
            title,
            workspace: self.layout.active_workspace,
        }]);
    }

    fn new_popup(&mut self, _surface: PopupSurface, _positioner: PositionerState) {}
    fn grab(&mut self, _surface: PopupSurface, _seat: wl_seat::WlSeat, _serial: Serial) {}
    fn reposition_request(
        &mut self,
        _surface: PopupSurface,
        _positioner: PositionerState,
        _token: u32,
    ) {
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self
            .windows
            .iter()
            .position(|(candidate, _)| candidate == surface.wl_surface())
        {
            let (_, id) = self.windows.remove(index);
            let events = self.layout.remove_window(&id);
            self.layout.publish(&events);
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let surface = surface.wl_surface();
        let Some((_, id)) = self.windows.iter().find(|(known, _)| known == surface) else {
            return;
        };
        let title = with_states(surface, |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
            data.lock().ok()?.title.clone()
        });
        self.layout.set_title(id, &title.unwrap_or_default());
    }
}

impl WlrLayerShellHandler for WaylandState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        _output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
        layer: Layer,
        _namespace: String,
    ) {
        // The size, the anchors and the reserved strip arrive with the first commit, and the
        // client waits for its configuration until then.
        self.layer_surfaces.push(LayerEntry {
            surface,
            layer,
            rect: Rect::default(),
            committed: false,
        });
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        self.layer_surfaces.retain(|entry| entry.surface != surface);
        self.arrange_layers();
    }
}

impl SelectionHandler for WaylandState {
    type SelectionUserData = ();
}
impl DataDeviceHandler for WaylandState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}
impl ClientDndGrabHandler for WaylandState {}
impl ServerDndGrabHandler for WaylandState {
    fn send(&mut self, _mime_type: String, _fd: OwnedFd, _seat: Seat<Self>) {}
}

impl CompositorHandler for WaylandState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("registered MOSS Wayland client")
            .compositor_state
    }
    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        let entry = self
            .layer_surfaces
            .iter_mut()
            .find(|entry| entry.surface.wl_surface() == surface);
        if let Some(entry) = entry {
            entry.committed = true;
            self.arrange_layers();
        }
    }
}

impl ShmHandler for WaylandState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl SeatHandler for WaylandState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }
    fn focus_changed(&mut self, _seat: &Seat<Self>, _focused: Option<&WlSurface>) {}
    fn cursor_image(&mut self, _seat: &Seat<Self>, _image: CursorImageStatus) {}
}

delegate_xdg_shell!(WaylandState);
delegate_compositor!(WaylandState);
delegate_shm!(WaylandState);
delegate_seat!(WaylandState);
delegate_data_device!(WaylandState);
delegate_layer_shell!(WaylandState);
impl OutputHandler for WaylandState {}
delegate_output!(WaylandState);

fn spawn_command(command: &str) {
    if !command.trim().is_empty() {
        if let Err(error) = spawn_shell(command) {
            eprintln!("moss: could not spawn '{command}': {error}");
        }
    }
}

/// What the client of a layer surface has asked for in its last commit.
fn layer_request(surface: &WlSurface) -> LayerRequest {
    let wanted = with_states(surface, |states| {
        *states
            .cached_state
            .get::<LayerSurfaceCachedState>()
            .current()
    });
    LayerRequest {
        width: wanted.size.w.max(0) as u32,
        height: wanted.size.h.max(0) as u32,
        top: wanted.anchor.contains(Anchor::TOP),
        bottom: wanted.anchor.contains(Anchor::BOTTOM),
        left: wanted.anchor.contains(Anchor::LEFT),
        right: wanted.anchor.contains(Anchor::RIGHT),
        margin_top: wanted.margin.top,
        margin_bottom: wanted.margin.bottom,
        margin_left: wanted.margin.left,
        margin_right: wanted.margin.right,
        exclusive: match wanted.exclusive_zone {
            ExclusiveZone::Exclusive(depth) => depth,
            ExclusiveZone::Neutral | ExclusiveZone::DontCare => 0,
        },
    }
}

#[derive(Default)]
pub struct ClientState {
    compositor_state: CompositorClientState,
}
impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

pub fn client_data() -> Arc<ClientState> {
    Arc::new(ClientState::default())
}

#[cfg(test)]
mod keycode_tests {
    use super::*;
    use smithay::reexports::wayland_server::Display;

    fn compositor_state() -> WaylandState {
        let display = Display::<WaylandState>::new().expect("Wayland display should initialize");
        let mut layout = LayoutState::default();
        layout.terminal = "/bin/true".into();
        layout.launcher = "/bin/true".into();
        WaylandState::new(display.handle(), layout)
    }

    fn key(state: &mut WaylandState, keycode: u32, pressed: bool) -> bool {
        state.handle_keybinding(keycode, pressed)
    }

    #[test]
    fn a_keybinding_is_not_typed_into_the_focused_window() {
        let mut state = compositor_state();
        assert!(!key(&mut state, KEY_Q, true));
        assert!(!key(&mut state, KEY_Q, false));
        assert!(!key(&mut state, KEY_LEFTMETA, true));
        assert!(key(&mut state, KEY_Q, true));
        // The release belongs to the press, even when Super is let go first.
        assert!(!key(&mut state, KEY_LEFTMETA, false));
        assert!(key(&mut state, KEY_Q, false));
        assert!(!key(&mut state, KEY_Q, false));
    }

    #[test]
    fn super_q_asks_the_focused_window_to_close() {
        let mut state = compositor_state();
        let window = state.layout.add_window("editor");
        key(&mut state, KEY_LEFTMETA, true);
        key(&mut state, KEY_Q, true);
        assert_eq!(state.layout.take_close_requests(), [window]);
        assert_eq!(state.layout.workspaces[&1].windows.len(), 1);
    }

    #[test]
    fn xkb_keycodes_are_normalized_for_the_keybinding_table() {
        assert_eq!(linux_input_code(133), KEY_LEFTMETA);
        assert_eq!(linux_input_code(36), KEY_ENTER);
        assert_eq!(linux_input_code(8), 0);
    }

    #[test]
    fn linux_input_keycodes_map_to_workspace_numbers() {
        assert_eq!(workspace_for_key(2), Some(1));
        assert_eq!(workspace_for_key(10), Some(9));
        assert_eq!(workspace_for_key(1), None);
        assert_eq!(workspace_for_key(11), None);
    }

    #[test]
    fn linux_input_arrow_keycodes_map_to_directions() {
        assert_eq!(direction_for_key(105), Some(moss_ipc::Direction::Left));
        assert_eq!(direction_for_key(106), Some(moss_ipc::Direction::Right));
        assert_eq!(direction_for_key(103), Some(moss_ipc::Direction::Up));
        assert_eq!(direction_for_key(108), Some(moss_ipc::Direction::Down));
        assert_eq!(direction_for_key(0), None);
    }

    #[test]
    fn super_digit_switches_workspace_and_shift_super_digit_moves_window() {
        let mut state = compositor_state();
        let window = state.layout.add_window("first");

        key(&mut state, KEY_LEFTMETA, true);
        key(&mut state, KEY_1 + 1, true);
        key(&mut state, KEY_1 + 1, false);
        key(&mut state, KEY_LEFTMETA, false);
        assert_eq!(state.layout.active_workspace, 2);

        key(&mut state, KEY_LEFTMETA, true);
        key(&mut state, KEY_1, true);
        key(&mut state, KEY_1, false);
        key(&mut state, KEY_LEFTMETA, false);
        assert_eq!(state.layout.active_workspace, 1);

        key(&mut state, KEY_LEFTMETA, true);
        key(&mut state, KEY_LEFTSHIFT, true);
        key(&mut state, KEY_1 + 2, true);
        key(&mut state, KEY_1 + 2, false);
        key(&mut state, KEY_LEFTSHIFT, false);
        key(&mut state, KEY_LEFTMETA, false);

        assert_eq!(state.layout.active_workspace, 1);
        assert!(state.layout.workspaces[&1].windows.is_empty());
        assert_eq!(state.layout.workspaces[&3].windows[0].id, window);
    }

    #[test]
    fn super_arrow_focuses_and_shift_super_arrow_moves_focused_window() {
        let mut state = compositor_state();
        let first = state.layout.add_window("first");
        let second = state.layout.add_window("second");
        assert_eq!(state.layout.focused_window().unwrap().id, second);

        key(&mut state, KEY_LEFTMETA, true);
        key(&mut state, KEY_LEFT, true);
        key(&mut state, KEY_LEFT, false);
        assert_eq!(state.layout.focused_window().unwrap().id, first);

        key(&mut state, KEY_LEFTSHIFT, true);
        key(&mut state, KEY_DOWN, true);
        key(&mut state, KEY_DOWN, false);
        key(&mut state, KEY_LEFTSHIFT, false);
        key(&mut state, KEY_LEFTMETA, false);

        let workspace = &state.layout.workspaces[&1];
        assert_eq!(workspace.windows[0].id, second);
        assert_eq!(workspace.windows[1].id, first);
        assert_eq!(state.layout.focused_window().unwrap().id, first);
    }

    #[test]
    fn directional_keys_without_super_do_not_change_focus() {
        let mut state = compositor_state();
        let first = state.layout.add_window("first");
        let second = state.layout.add_window("second");
        key(&mut state, KEY_LEFT, true);
        key(&mut state, KEY_LEFT, false);
        assert_eq!(state.layout.focused_window().unwrap().id, second);
        assert_eq!(state.layout.workspaces[&1].windows[0].id, first);
    }
}
