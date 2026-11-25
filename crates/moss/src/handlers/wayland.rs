//! Smithay Wayland protocol state for the nested compositor backend.

use crate::{ipc_server::IpcState, state::CompositorState as LayoutState};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Rectangle, Serial, Transform};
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
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        output::OutputHandler,
        selection::{
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            SelectionHandler,
        },
        shell::{
            wlr_layer::{Layer, LayerSurface, WlrLayerShellHandler, WlrLayerShellState},
            xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState},
        },
        shm::{ShmHandler, ShmState},
    },
};
use std::{os::unix::io::OwnedFd, sync::Arc};

// Smithay's KeyboardKeyEvent::key_code().raw() is a Linux input-event code
// (KEY_*), for both the Winit and libinput backends. Keep these values in that
// namespace instead of using XKB keysyms or X11 keycodes.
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
    pub layer_surfaces: Vec<LayerSurface>,
    pub super_pressed: bool,
    pub shift_pressed: bool,
    pub seat: Seat<Self>,
    windows: Vec<(WlSurface, String)>,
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
        }
    }

    pub fn handle_keybinding(
        &mut self,
        keycode: u32,
        pressed: bool,
        terminal: &str,
        launcher: &str,
    ) {
        match keycode {
            KEY_LEFTMETA | KEY_RIGHTMETA => {
                self.super_pressed = pressed;
                return;
            }
            KEY_LEFTSHIFT | KEY_RIGHTSHIFT => {
                self.shift_pressed = pressed;
                return;
            }
            _ => {}
        }
        if !pressed || !self.super_pressed {
            return;
        }
        let command = match keycode {
            KEY_ENTER => {
                spawn_command(terminal);
                return;
            }
            KEY_D => {
                spawn_command(launcher);
                return;
            }
            KEY_Q => {
                self.close_focused();
                return;
            }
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
            _ => None,
        };
        if let Some(command) = command {
            if let Ok(events) = self.layout.apply(&command) {
                self.layout.publish(&events);
            }
        }
    }

    fn close_focused(&mut self) {
        let Some(id) = self.layout.focused_window().map(|window| window.id.clone()) else {
            return;
        };
        let Some(surface) = self
            .windows
            .iter()
            .find(|(_, window_id)| window_id == &id)
            .map(|(surface, _)| surface)
        else {
            return;
        };
        if let Some(toplevel) = self
            .xdg_shell_state
            .toplevel_surfaces()
            .iter()
            .find(|toplevel| toplevel.wl_surface() == surface)
        {
            toplevel.send_close();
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
    }

    pub fn rect_for_surface(
        &self,
        surface: &WlSurface,
    ) -> Option<Rectangle<i32, smithay::utils::Logical>> {
        let id = self
            .windows
            .iter()
            .find(|(candidate, _)| candidate == surface)
            .map(|(_, id)| id)?;
        let rect = self
            .layout
            .workspaces
            .get(&self.layout.active_workspace)?
            .windows
            .iter()
            .find(|window| &window.id == id)?
            .rect;
        Some(Rectangle::new(
            (rect.x, rect.y).into(),
            (rect.width as i32, rect.height as i32).into(),
        ))
    }
}

#[cfg(test)]
mod keycode_tests {
    use super::*;
    use smithay::reexports::wayland_server::Display;

    fn compositor_state() -> WaylandState {
        let display = Display::<WaylandState>::new().expect("Wayland display should initialize");
        WaylandState::new(display.handle(), LayoutState::default())
    }

    fn key(state: &mut WaylandState, keycode: u32, pressed: bool) {
        state.handle_keybinding(keycode, pressed, "/bin/true", "/bin/true");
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
        let rect = self.layout.workspaces[&self.layout.active_workspace]
            .windows
            .iter()
            .find(|window| window.id == window_id)
            .map(|window| window.rect)
            .unwrap();
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Activated);
            state.size = Some((rect.width as i32, rect.height as i32).into());
        });
        surface.send_configure();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Some(wl_surface.clone()), 0.into());
        }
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
            if let Some(event) = self.layout.remove_window(&id) {
                self.layout.publish(&[event]);
            }
        }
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
        _layer: Layer,
        _namespace: String,
    ) {
        let (width, height) = self.output_size;
        surface.with_pending_state(|pending| {
            let mut size = pending.size.unwrap_or_default();
            if size.w == 0 {
                size.w = width;
            }
            if size.h == 0 {
                size.h = height;
            }
            pending.size = Some(size);
        });
        surface.send_configure();
        self.layer_surfaces.push(surface);
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        self.layer_surfaces.retain(|layer| layer != &surface);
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
        if let Err(error) = std::process::Command::new("/bin/sh")
            .arg("-lc")
            .arg(command)
            .spawn()
        {
            eprintln!("moss: could not spawn '{command}': {error}");
        }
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
