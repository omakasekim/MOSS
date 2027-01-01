//! A session in a window of another desktop.

use crate::{
    backend::session::{
        advertise_buffers, export_environment, import_dmabufs, start, take_screenshots, Session,
    },
    config::Config,
    handlers::wayland::{BackendRequest, WaylandState},
    process,
    render::{background, Painter},
};
use smithay::{
    backend::{
        egl::EGLDevice,
        input::{AbsolutePositionEvent, Event, InputEvent, TouchEvent},
        renderer::{damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEvent, WinitGraphicsBackend, WinitInput},
    },
    output::{Mode, Output, OutputModeSource, PhysicalProperties, Subpixel},
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        winit::{dpi::LogicalSize, platform::pump_events::PumpStatus, window::Window},
    },
    utils::{Logical, Physical, Point, Size, Transform},
    wayland::presentation::Refresh,
};
use std::{
    error::Error,
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};

/// Frames per second. The window system does not say what the screen can do.
const REFRESH: i32 = 60_000;
const FRAME: Duration = Duration::from_micros(16_667);

pub fn run(config: &Config) -> Result<(), Box<dyn Error>> {
    // The host's display, which the environment stops naming once this session has its own.
    let (mut backend, mut winit) = winit::init_from_attributes::<GlesRenderer>(
        Window::default_attributes()
            .with_inner_size(LogicalSize::new(1280.0, 800.0))
            .with_title("MOSS"),
    )?;
    backend.window().set_cursor_visible(false);
    let Session {
        mut event_loop,
        mut state,
        display_name,
        sockets: _sockets,
    } = start(config)?;
    // SAFETY: nothing has been started yet that could read the environment at the same time.
    unsafe { export_environment(&display_name, config) };

    let output = Output::new(
        "MOSS-1".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "MOSS".into(),
            model: "Nested".into(),
        },
    );
    set_mode(&output, backend.window_size());
    state.add_output(output.clone());
    // The host turns its window, if anybody does.
    output.change_current_state(None, Some(Transform::Normal), None, None);
    state.output_changed(&output);
    // Without a card, clients use shared memory.
    if let Some(card) = graphics_card(backend.renderer()) {
        advertise_buffers(&mut state, backend.renderer(), card);
    }

    let mut painter = Painter::new(&config.cursor);
    let mut tracker = window_tracker(&output);
    // The window system wants to be asked regularly, whether or not it has something to say.
    event_loop
        .handle()
        .insert_source(Timer::immediate(), |_, _, _| {
            TimeoutAction::ToDuration(FRAME)
        })?;
    process::spawn_startup(config);

    let mut drawn = Instant::now() - FRAME;
    let mut frames = 0;
    while !state.layout.quit_requested {
        let status = winit.dispatch_new_events(|event| handle(&mut state, &output, event));
        if let PumpStatus::Exit(_) = status {
            break;
        }
        event_loop.dispatch(Some(FRAME), &mut state)?;
        state.refresh();
        import_dmabufs(&mut state, backend.renderer());
        for request in std::mem::take(&mut state.backend_requests) {
            match request {
                // The host has the console and the devices.
                BackendRequest::SwitchConsole(_) | BackendRequest::ConfigureInput => {}
                BackendRequest::ConfigureOutputs => {
                    state.configure_output(&output);
                    output.change_current_state(None, Some(Transform::Normal), None, None);
                    state.output_changed(&output);
                }
            }
        }
        take_screenshots(&mut state, backend.renderer(), &mut painter);
        if state.needs_redraw && drawn.elapsed() >= FRAME {
            let fresh = window_tracker(&output);
            if !same_mode(&tracker, &fresh) {
                tracker = fresh;
            }
            state.needs_redraw = painter.is_animated(&state, &output);
            drawn = Instant::now();
            frames += 1;
            draw(
                &mut state,
                &mut backend,
                &mut painter,
                &mut tracker,
                &output,
                frames,
            )?;
        }
        state.display_handle.flush_clients()?;
    }
    Ok(())
}

/// Follows what changes in the window. OpenGL counts the rows of a window from the bottom.
fn window_tracker(output: &Output) -> OutputDamageTracker {
    let size = output
        .current_mode()
        .map_or((1, 1).into(), |mode| mode.size);
    let scale = output.current_scale().fractional_scale();
    OutputDamageTracker::new(size, scale, Transform::Flipped180)
}

fn same_mode(a: &OutputDamageTracker, b: &OutputDamageTracker) -> bool {
    let mode = |tracker: &OutputDamageTracker| match tracker.mode() {
        OutputModeSource::Static { size, scale, .. } => Some((*size, *scale)),
        OutputModeSource::Auto(_) => None,
    };
    mode(a) == mode(b)
}

fn set_mode(output: &Output, size: Size<i32, Physical>) {
    let mode = Mode {
        size: (size.w.max(1), size.h.max(1)).into(),
        refresh: REFRESH,
    };
    output.change_current_state(Some(mode), None, None, None);
    output.set_preferred(mode);
}

/// The number of the graphics card that the renderer uses, if it uses one.
fn graphics_card(renderer: &GlesRenderer) -> Option<u64> {
    let device = EGLDevice::device_for_display(renderer.egl_context().display()).ok()?;
    let path = device.render_device_path().ok()?;
    Some(std::fs::metadata(path).ok()?.rdev())
}

/// A position in the window, as one on the desktop.
fn on_desktop(output: &Output, x: f64, y: f64) -> Point<f64, Logical> {
    let scale = output.current_scale().fractional_scale();
    let location = output.current_location().to_f64();
    location + Point::<f64, Physical>::from((x, y)).to_logical(scale)
}

fn handle(state: &mut WaylandState, output: &Output, event: WinitEvent) {
    match event {
        WinitEvent::Resized { size, .. } => {
            set_mode(output, size);
            state.output_changed(output);
            state.needs_redraw = true;
        }
        WinitEvent::Redraw => state.needs_redraw = true,
        WinitEvent::CloseRequested => state.layout.quit_requested = true,
        // The host does not say which keys were let go after it took the keyboard away.
        WinitEvent::Focus(false) => state.release_all_keys(),
        WinitEvent::Focus(true) => {}
        WinitEvent::Input(event) => handle_input(state, output, event),
    }
}

fn handle_input(state: &mut WaylandState, output: &Output, event: InputEvent<WinitInput>) {
    // These positions are in pixels of the window already.
    match event {
        InputEvent::PointerMotionAbsolute { event } => {
            let position = on_desktop(output, event.x(), event.y());
            state.pointer_moved_to(position, event.time());
        }
        InputEvent::TouchDown { event } => {
            let position = on_desktop(output, event.x(), event.y());
            state.touch_down(event.slot(), position, event.time_msec());
            state.touch_frame();
        }
        InputEvent::TouchMotion { event } => {
            let position = on_desktop(output, event.x(), event.y());
            state.touch_motion(event.slot(), position, event.time_msec());
            state.touch_frame();
        }
        InputEvent::TouchUp { event } => {
            state.touch_up(event.slot(), event.time_msec());
            state.touch_frame();
        }
        event => state.process_input(event),
    }
}

fn draw(
    state: &mut WaylandState,
    backend: &mut WinitGraphicsBackend<GlesRenderer>,
    painter: &mut Painter,
    tracker: &mut OutputDamageTracker,
    output: &Output,
    frames: u64,
) -> Result<(), Box<dyn Error>> {
    let age = backend.buffer_age().unwrap_or(0);
    let asleep = state.outputs_asleep;
    let damage = {
        let (renderer, mut framebuffer) = backend.bind()?;
        let elements = if asleep {
            Vec::new()
        } else {
            painter.elements(renderer, state, 0, output, false)
        };
        let background = if asleep {
            smithay::backend::renderer::Color32F::BLACK
        } else {
            background(state)
        };
        let result =
            tracker.render_output(renderer, &mut framebuffer, age, &elements, background)?;
        result.damage.cloned()
    };
    if let Some(damage) = damage {
        backend.submit(Some(&damage))?;
        let mut feedback = state.take_feedback(0, output);
        feedback.presented(
            state.clock.now(),
            Refresh::fixed(FRAME),
            frames,
            Kind::Vsync,
        );
    }
    state.lock_shown_on(&output.name());
    if !asleep {
        state.send_frames(output);
    }
    Ok(())
}
