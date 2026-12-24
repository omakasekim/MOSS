//! Smithay Winit nested backend with a working xdg-shell/shm Wayland display.

use crate::{
    config::Config,
    handlers::wayland::{client_data, linux_input_code, WaylandState},
    ipc_server, process,
    state::CompositorState as LayoutState,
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
    wayland::socket::ListeningSocketSource,
};
use std::{error::Error, time::Instant};

pub fn run(config: &Config) -> Result<(), Box<dyn Error>> {
    let host_wayland_display = std::env::var_os("WAYLAND_DISPLAY");
    let host_wayland_socket = std::env::var_os("WAYLAND_SOCKET");
    let mut display: Display<WaylandState> = Display::new()?;
    let display_handle: DisplayHandle = display.handle();
    let model = LayoutState::from_config(config);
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
    process::spawn_startup(config);
    let started = Instant::now();

    loop {
        let status = winit.dispatch_new_events(|event| {
            if let WinitEvent::Input(InputEvent::Keyboard { event }) = event {
                let used = state.handle_keybinding(
                    linux_input_code(event.key_code().raw()),
                    event.state() == KeyState::Pressed,
                );
                let _ = keyboard.input::<(), _>(
                    &mut state,
                    event.key_code(),
                    event.state(),
                    0.into(),
                    0,
                    |_, _, _| match used {
                        true => FilterResult::Intercept(()),
                        false => FilterResult::Forward,
                    },
                );
            }
        });
        if let PumpStatus::Exit(_) = status {
            return Ok(());
        }

        let size = backend.window_size();
        state.update_output_size(size.w, size.h);
        state.sync_clients();
        let damage = Rectangle::from_size(size);
        {
            let (renderer, mut framebuffer) = backend.bind()?;
            let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = state
                .scene()
                .iter()
                .flat_map(|(surface, position)| {
                    render_elements_from_surface_tree(
                        renderer,
                        surface,
                        *position,
                        1.0,
                        1.0,
                        Kind::Unspecified,
                    )
                })
                .collect();
            let mut frame = renderer.render(&mut framebuffer, size, Transform::Flipped180)?;
            frame.clear(Color32F::new(0.035, 0.04, 0.055, 1.0), &[damage])?;
            draw_render_elements(&mut frame, 1.0, &elements, &[damage])?;
            let _ = frame.finish()?;
            state.send_frame_callbacks(started.elapsed().as_millis() as u32);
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
