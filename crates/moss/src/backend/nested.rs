//! Smithay Winit nested backend with a working xdg-shell/shm Wayland display.

use crate::{
    config::Config,
    handlers::wayland::{client_data, WaylandState},
    ipc_server,
    state::{CompositorState as LayoutState, Rect},
};
use smithay::reexports::winit::platform::pump_events::PumpStatus;
use smithay::{
    backend::{
        input::{InputEvent, KeyState, KeyboardKeyEvent},
        renderer::{
            element::{
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                Kind,
            },
            gles::GlesRenderer,
            utils::draw_render_elements,
            Color32F, Frame, Renderer,
        },
        winit::{self, WinitEvent},
    },
    input::keyboard::FilterResult,
    reexports::wayland_server::{Display, DisplayHandle},
    utils::{Rectangle, Transform},
    wayland::{
        compositor::{with_surface_tree_downward, SurfaceAttributes, TraversalAction},
        socket::ListeningSocketSource,
    },
};
use std::{error::Error, process::Command, time::Instant};

pub fn run(config: &Config) -> Result<(), Box<dyn Error>> {
    let host_wayland_display = std::env::var_os("WAYLAND_DISPLAY");
    let host_wayland_socket = std::env::var_os("WAYLAND_SOCKET");
    let mut display: Display<WaylandState> = Display::new()?;
    let display_handle: DisplayHandle = display.handle();
    let model = LayoutState::from_settings(
        &config.general.layout,
        config.general.inner_gap,
        config.general.outer_gap,
    );
    let mut state = WaylandState::new(display_handle, model);
    let mut event_loop = calloop::EventLoop::<WaylandState>::try_new()?;
    ipc_server::register(&event_loop.handle(), &moss_ipc::socket_path())?;

    let wayland_socket = ListeningSocketSource::new_auto()?;
    let display_name = wayland_socket.socket_name().to_string_lossy().into_owned();
    // SAFETY: startup completes before child processes are spawned; this process
    // owns the new Wayland display name and no other thread reads the environment.
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", &display_name);
    }
    event_loop
        .handle()
        .insert_source(wayland_socket, |stream, _, state| {
            if let Err(error) = state.display_handle.insert_client(stream, client_data()) {
                eprintln!("moss: failed to register Wayland client: {error}");
            }
        })?;

    let keyboard = state.seat.add_keyboard(Default::default(), 200, 200)?;
    unsafe {
        match &host_wayland_display {
            Some(value) => std::env::set_var("WAYLAND_DISPLAY", value),
            None => std::env::remove_var("WAYLAND_DISPLAY"),
        }
        match &host_wayland_socket {
            Some(value) => std::env::set_var("WAYLAND_SOCKET", value),
            None => std::env::remove_var("WAYLAND_SOCKET"),
        }
    }
    let backend_result = winit::init::<GlesRenderer>();
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", &display_name);
        std::env::remove_var("WAYLAND_SOCKET");
    }
    let (mut backend, mut winit) = backend_result?;
    spawn_startup_terminal(&config.general.terminal);
    let started = Instant::now();

    loop {
        let status = winit.dispatch_new_events(|event| match event {
            WinitEvent::Input(InputEvent::Keyboard { event }) => {
                state.handle_keybinding(
                    winit_keycode_to_linux_input_code(event.key_code().raw()),
                    event.state() == KeyState::Pressed,
                    &config.general.terminal,
                    &config.general.launcher,
                );
                let _ = keyboard.input::<(), _>(
                    &mut state,
                    event.key_code(),
                    event.state(),
                    0.into(),
                    0,
                    |_, _, _| FilterResult::Forward,
                );
            }
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { .. }) => {
                if let Some(surface) = state.xdg_shell_state.toplevel_surfaces().first().cloned() {
                    keyboard.set_focus(&mut state, Some(surface.wl_surface().clone()), 0.into());
                }
            }
            _ => {}
        });
        if let PumpStatus::Exit(_) = status {
            return Ok(());
        }

        let size = backend.window_size();
        state.update_output_size(size.w, size.h);
        state.layout.output = Rect {
            x: 0,
            y: 0,
            width: size.w.max(1) as u32,
            height: size.h.max(1) as u32,
        };
        state.layout.retile();
        let damage = Rectangle::from_size(size);
        {
            let (renderer, mut framebuffer) = backend.bind()?;
            let elements = state
                .xdg_shell_state
                .toplevel_surfaces()
                .iter()
                .filter_map(|surface| {
                    let rect = state.rect_for_surface(surface.wl_surface())?;
                    Some(render_elements_from_surface_tree(
                        renderer,
                        surface.wl_surface(),
                        (rect.loc.x, rect.loc.y),
                        1.0,
                        1.0,
                        Kind::Unspecified,
                    ))
                })
                .flatten()
                .collect::<Vec<WaylandSurfaceRenderElement<GlesRenderer>>>();
            let mut elements = elements;
            for layer in &state.layer_surfaces {
                elements.extend(render_elements_from_surface_tree(
                    renderer,
                    layer.wl_surface(),
                    (0, 0),
                    1.0,
                    1.0,
                    Kind::Unspecified,
                ));
            }
            let mut frame = renderer.render(&mut framebuffer, size, Transform::Flipped180)?;
            frame.clear(Color32F::new(0.035, 0.04, 0.055, 1.0), &[damage])?;
            draw_render_elements(&mut frame, 1.0, &elements, &[damage])?;
            let _ = frame.finish()?;
            let time = started.elapsed().as_millis() as u32;
            for surface in state.xdg_shell_state.toplevel_surfaces() {
                send_frame_callbacks(surface.wl_surface(), time);
            }
            display.dispatch_clients(&mut state)?;
            display.flush_clients()?;
        }
        backend.submit(Some(&[damage]))?;
        event_loop.dispatch(Some(std::time::Duration::from_millis(1)), &mut state)?;
        if state.layout.quit_requested {
            return Ok(());
        }
    }
}

fn winit_keycode_to_linux_input_code(keycode: u32) -> u32 {
    // Smithay's Winit KeyboardKeyEvent applies the XKB +8 offset. The
    // compositor keybinding table uses Linux input-event KEY_* values so it
    // matches libinput; normalize only the Winit path here.
    keycode.saturating_sub(8)
}

#[cfg(test)]
mod tests {
    use super::winit_keycode_to_linux_input_code;

    #[test]
    fn winit_keycodes_are_normalized_for_the_shared_keybinding_table() {
        assert_eq!(winit_keycode_to_linux_input_code(133), 125);
        assert_eq!(winit_keycode_to_linux_input_code(36), 28);
        assert_eq!(winit_keycode_to_linux_input_code(8), 0);
    }
}

fn spawn_startup_terminal(configured: &str) {
    let mut candidates = Vec::new();
    if !configured.trim().is_empty() {
        candidates.push(configured.trim());
    }
    for fallback in ["foot", "alacritty", "xterm"] {
        if !candidates.contains(&fallback) {
            candidates.push(fallback);
        }
    }
    for candidate in candidates {
        let mut parts = candidate.split_whitespace();
        let Some(program) = parts.next() else {
            continue;
        };
        match Command::new(program).args(parts).spawn() {
            Ok(_) => return,
            Err(error) => eprintln!("moss: could not start terminal '{program}': {error}"),
        }
    }
    eprintln!("moss: no terminal found (tried configured terminal, foot, alacritty, xterm)");
}

fn send_frame_callbacks(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    time: u32,
) {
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
