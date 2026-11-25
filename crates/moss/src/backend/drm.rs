//! Single-output DRM/KMS backend using libseat, libinput, udev, GBM, and EGL.
//!
//! Device access stays within the active libseat session. The current backend
//! selects one connected connector on the primary GPU and keeps rendering on
//! the compositor thread.

use crate::{
    config::Config,
    handlers::wayland::{client_data, WaylandState},
    ipc_server,
    state::{CompositorState as LayoutState, Rect},
};
use calloop::EventLoop;
use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::FrameFlags,
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        input::{InputEvent, KeyState, KeyboardKeyEvent},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            element::{
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                Kind,
            },
            gles::GlesRenderer,
            ImportDma,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{primary_gpu, UdevBackend, UdevEvent},
    },
    input::keyboard::FilterResult,
    output::{Mode as WaylandMode, Scale},
    reexports::{
        drm::control::{self, connector, Device as DrmControlDevice, ModeTypeFlags},
        rustix::fs::OFlags,
        wayland_server::Display,
    },
    utils::{DeviceFd, Transform},
    wayland::{
        compositor::{with_surface_tree_downward, SurfaceAttributes, TraversalAction},
        socket::ListeningSocketSource,
    },
};
use std::{
    error::Error,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

type Allocator = GbmAllocator<DrmDeviceFd>;
type FramebufferExporter = GbmFramebufferExporter<DrmDeviceFd>;
type OutputManager = DrmOutputManager<Allocator, FramebufferExporter, (), DrmDeviceFd>;
type DrmOutputHandle = DrmOutput<Allocator, FramebufferExporter, (), DrmDeviceFd>;
type RenderElement = WaylandSurfaceRenderElement<GlesRenderer>;

pub fn run(config: &Config) -> Result<(), Box<dyn Error>> {
    let mut event_loop: EventLoop<WaylandState> = EventLoop::try_new()?;
    let mut display: Display<WaylandState> = Display::new()?;
    let display_handle = display.handle();
    let layout = LayoutState::from_settings(
        &config.general.layout,
        config.general.inner_gap,
        config.general.outer_gap,
    );
    let mut state = WaylandState::new(display_handle.clone(), layout);
    ipc_server::register(&event_loop.handle(), &moss_ipc::socket_path())?;

    let (mut session, session_notifier) = LibSeatSession::new()?;
    let seat_name = session.seat();
    let udev = UdevBackend::new(&seat_name)?;
    let device_path = select_device_path(&seat_name, &udev)?;
    let drm_node = DrmNode::from_path(&device_path)?;
    let selected_device_id = drm_node.dev_id();
    let fd = session.open(
        &device_path,
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
    )?;
    let device_fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (drm_device, drm_notifier) = DrmDevice::new(device_fd.clone(), true)?;
    let gbm = GbmDevice::new(device_fd.clone())?;

    // SAFETY: the GBM device owns a live DRM fd for the EGL display lifetime.
    let egl_display = unsafe { EGLDisplay::new(gbm.clone())? };
    let egl_device = EGLDevice::device_for_display(&egl_display)?;
    if egl_device.is_software() {
        return Err("the selected DRM node resolved to a software EGL device".into());
    }
    let egl_context = EGLContext::new(&egl_display)?;
    // SAFETY: the context belongs to the live GBM EGL display above and all
    // renderer operations remain on this compositor thread.
    let mut renderer = unsafe { GlesRenderer::new(egl_context)? };
    let (connector_handle, drm_mode, crtc) = select_output(&drm_device)?;
    let wayland_mode = WaylandMode::from(drm_mode);
    state.output.change_current_state(
        Some(wayland_mode),
        Some(Transform::Normal),
        Some(Scale::Integer(1)),
        Some((0, 0).into()),
    );
    state.output.set_preferred(wayland_mode);
    state.update_output_size(wayland_mode.size.w, wayland_mode.size.h);
    state.layout.output = Rect {
        x: 0,
        y: 0,
        width: wayland_mode.size.w.max(1) as u32,
        height: wayland_mode.size.h.max(1) as u32,
    };

    let allocator = Allocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let exporter = FramebufferExporter::new(gbm.clone(), Some(drm_node));
    let mut output_manager = OutputManager::new(
        drm_device,
        allocator,
        exporter,
        Some(gbm),
        [Fourcc::Argb8888, Fourcc::Abgr8888],
        renderer.dmabuf_formats(),
    );
    let render_elements = DrmOutputRenderElements::<GlesRenderer, RenderElement>::new();
    let output = output_manager
        .initialize_output(
            crtc,
            drm_mode,
            &[connector_handle],
            &state.output,
            None,
            &mut renderer,
            &render_elements,
        )
        .map_err(|error| format!("could not initialize the selected DRM output: {error}"))?;
    let output_manager = std::rc::Rc::new(std::cell::RefCell::new(output_manager));
    let output = std::rc::Rc::new(std::cell::RefCell::new(output));
    let output_crtc = output.borrow().crtc();

    let keyboard = state.seat.add_keyboard(Default::default(), 200, 200)?;
    let wayland_socket = ListeningSocketSource::new_auto()?;
    let display_name = wayland_socket.socket_name().to_string_lossy().into_owned();
    // SAFETY: this compositor owns the new client socket and sets the variable
    // before starting any child process.
    unsafe { std::env::set_var("WAYLAND_DISPLAY", &display_name) };
    event_loop
        .handle()
        .insert_source(wayland_socket, |stream, _, state| {
            if let Err(error) = state.display_handle.insert_client(stream, client_data()) {
                eprintln!("moss: failed to register Wayland client: {error}");
            }
        })?;

    let mut libinput = smithay::reexports::input::Libinput::new_with_udev::<
        LibinputSessionInterface<LibSeatSession>,
    >(session.clone().into());
    libinput
        .udev_assign_seat(&seat_name)
        .map_err(|error| format!("could not assign libinput to seat {seat_name}: {error:?}"))?;
    let mut libinput_for_session = libinput.clone();
    let terminal = config.general.terminal.clone();
    let launcher = config.general.launcher.clone();
    event_loop.handle().insert_source(
        LibinputInputBackend::new(libinput),
        move |event, _, state| {
            if let InputEvent::Keyboard { event } = event {
                state.handle_keybinding(
                    event.key_code().raw(),
                    event.state() == KeyState::Pressed,
                    &terminal,
                    &launcher,
                );
                let _ = keyboard.input::<(), _>(
                    state,
                    event.key_code(),
                    event.state(),
                    0.into(),
                    0,
                    |_, _, _| FilterResult::Forward,
                );
            }
        },
    )?;

    let output_for_vblank = output.clone();
    event_loop
        .handle()
        .insert_source(drm_notifier, move |event, _, _| match event {
            DrmEvent::VBlank(crtc) if crtc == output_crtc => {
                if let Err(error) = output_for_vblank.borrow().frame_submitted() {
                    eprintln!("moss: could not release the completed DRM frame: {error}");
                }
            }
            DrmEvent::VBlank(_) => {}
            DrmEvent::Error(error) => eprintln!("moss: DRM event failed: {error}"),
        })?;

    let manager_for_session = output_manager.clone();
    event_loop
        .handle()
        .insert_source(session_notifier, move |event, _, _| match event {
            SessionEvent::PauseSession => {
                let _ = libinput_for_session.suspend();
                manager_for_session.borrow_mut().pause();
            }
            SessionEvent::ActivateSession => {
                if let Err(error) = libinput_for_session.resume() {
                    eprintln!("moss: could not resume libinput: {error:?}");
                }
                if let Err(error) = manager_for_session.borrow_mut().activate(false) {
                    eprintln!("moss: could not reactivate DRM output: {error}");
                }
            }
        })?;

    event_loop
        .handle()
        .insert_source(udev, move |event, _, state| match event {
            UdevEvent::Added { device_id, .. } if device_id == selected_device_id => {
                state.layout.quit_requested = true;
            }
            UdevEvent::Changed { device_id } if device_id == selected_device_id => {
                state.layout.quit_requested = true;
            }
            UdevEvent::Removed { device_id } if device_id == selected_device_id => {
                state.layout.quit_requested = true;
            }
            UdevEvent::Added { .. } | UdevEvent::Changed { .. } | UdevEvent::Removed { .. } => {}
        })?;

    display.flush_clients()?;
    spawn_startup_processes(config);
    let started = Instant::now();
    loop {
        display.dispatch_clients(&mut state)?;
        event_loop.dispatch(Some(Duration::from_millis(16)), &mut state)?;
        if state.layout.quit_requested {
            break;
        }
        render_output(&mut state, &mut renderer, &mut output.borrow_mut())?;
        display.flush_clients()?;
        send_frame_callbacks(&state, started.elapsed().as_millis() as u32);
    }
    let _ = output.borrow_mut().commit_frame();
    Ok(())
}

fn select_device_path(seat: &str, udev: &UdevBackend) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(path) = std::env::var_os("MOSS_DRM_DEVICE") {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err("MOSS_DRM_DEVICE must be an absolute DRM node path".into());
        }
        if !udev.device_list().any(|(_, candidate)| candidate == path) {
            return Err(
                format!("DRM node {} is not assigned to seat {seat}", path.display()).into(),
            );
        }
        return Ok(path);
    }
    primary_gpu(seat)?.ok_or_else(|| format!("seat {seat} has no DRM GPU device").into())
}

fn select_output(
    device: &DrmDevice,
) -> Result<(connector::Handle, control::Mode, control::crtc::Handle), Box<dyn Error>> {
    let resources = device.resource_handles()?;
    for connector_handle in resources.connectors() {
        let connector = device.get_connector(*connector_handle, true)?;
        if connector.state() != connector::State::Connected || connector.modes().is_empty() {
            continue;
        }
        let mode = connector
            .modes()
            .iter()
            .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
            .copied()
            .unwrap_or(connector.modes()[0]);
        for encoder_handle in connector.encoders() {
            let encoder = device.get_encoder(*encoder_handle)?;
            if let Some(crtc) = resources
                .filter_crtcs(encoder.possible_crtcs())
                .into_iter()
                .next()
            {
                return Ok((*connector_handle, mode, crtc));
            }
        }
    }
    Err("no connected DRM connector with a compatible CRTC and mode was found".into())
}

fn render_output(
    state: &mut WaylandState,
    renderer: &mut GlesRenderer,
    output: &mut DrmOutputHandle,
) -> Result<(), Box<dyn Error>> {
    state.layout.retile();
    let mut elements: Vec<RenderElement> = Vec::new();
    for surface in state.xdg_shell_state.toplevel_surfaces() {
        if let Some(rect) = state.rect_for_surface(surface.wl_surface()) {
            elements.extend(render_elements_from_surface_tree(
                renderer,
                surface.wl_surface(),
                (rect.loc.x, rect.loc.y),
                1.0,
                1.0,
                Kind::Unspecified,
            ));
        }
    }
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
    let frame = output
        .render_frame(
            renderer,
            &elements,
            smithay::backend::renderer::Color32F::new(0.035, 0.04, 0.055, 1.0),
            FrameFlags::DEFAULT,
        )
        .map_err(|error| format!("DRM frame rendering failed: {error}"))?;
    let is_empty = frame.is_empty;
    if frame.needs_sync() {
        if let smithay::backend::drm::compositor::PrimaryPlaneElement::Swapchain(element) =
            &frame.primary_element
        {
            element
                .sync
                .wait()
                .map_err(|error| format!("DRM render/scanout synchronization failed: {error}"))?;
        }
    }
    drop(frame);
    if !is_empty {
        output
            .queue_frame(())
            .map_err(|error| format!("DRM frame submission failed: {error}"))?;
    }
    Ok(())
}

fn spawn_startup_processes(config: &Config) {
    spawn_terminal(&config.general.terminal);
    for command in &config.startup.commands {
        if let Err(error) = Command::new("/bin/sh").arg("-lc").arg(command).spawn() {
            eprintln!("moss: could not start startup command: {error}");
        }
    }
}

fn spawn_terminal(configured: &str) {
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

fn send_frame_callbacks(state: &WaylandState, time: u32) {
    for surface in state.xdg_shell_state.toplevel_surfaces() {
        with_surface_tree_downward(
            surface.wl_surface(),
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
