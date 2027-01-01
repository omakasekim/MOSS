//! A session of its own, on the screens of this computer.
//!
//! libseat hands out the graphics card and the input devices, and takes them back when somebody
//! switches to another console. One card does both the drawing and the showing. Everything runs
//! on one thread: what happens is first noted down and then handled between rounds of events.

use crate::{
    backend::{
        devices::Devices,
        monitors::{choose_mode, connected, distribute, Monitor},
        session::{
            advertise_buffers, export_environment, import_dmabufs, start, take_screenshots, Session,
        },
    },
    config::Config,
    handlers::wayland::{BackendRequest, WaylandState},
    process,
    render::{background, Element, Painter},
};
use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::{FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
            DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmEvent, DrmEventTime, DrmNode,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{gles::GlesRenderer, ImportDma},
        session::{libseat::LibSeatSession, Event as SessionEvent, Session as _},
        udev::{primary_gpu, UdevBackend, UdevEvent},
    },
    desktop::utils::OutputPresentationFeedback,
    output::{Mode as OutputMode, Output, PhysicalProperties},
    reexports::{
        drm::control::{connector, crtc, Mode},
        input::{Device as InputDevice, Libinput},
        rustix::fs::OFlags,
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
    },
    utils::{DeviceFd, Monotonic, Time},
    wayland::presentation::Refresh,
};
use std::{
    cell::RefCell,
    error::Error,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

type Allocator = GbmAllocator<DrmDeviceFd>;
type Exporter = GbmFramebufferExporter<DrmDeviceFd>;
type Manager = DrmOutputManager<Allocator, Exporter, Shown, DrmDeviceFd>;
type Surface = DrmOutput<Allocator, Exporter, Shown, DrmDeviceFd>;

/// Something that happened and that needs more than the state of the clients to handle.
enum Note {
    /// A frame is on the screen, since this time.
    Shown(crtc::Handle, Option<DrmEventTime>, u32),
    /// Another console has the screens now.
    Paused,
    Resumed,
    /// A monitor was plugged in or out.
    MonitorsChanged,
    CardRemoved,
    DeviceAdded(InputDevice),
    DeviceRemoved(InputDevice),
}

type Notes = Rc<RefCell<Vec<Note>>>;

/// What to tell once a frame is on the screen.
struct Shown {
    feedback: OutputPresentationFeedback,
    locked: bool,
}

/// What a screen is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Ready for the next frame.
    Ready,
    /// A frame is on its way to the screen.
    Flipping,
    /// Nothing was drawn, or it was shown too early. The next frame is due at this time.
    Resting(Instant),
}

struct Screen {
    output: Output,
    connector: connector::Handle,
    crtc: crtc::Handle,
    mode: Mode,
    surface: Surface,
    phase: Phase,
    /// Whether something has changed since the last frame was drawn.
    outdated: bool,
    /// Whether the monitor is switched off to save power.
    dark: bool,
    shown_at: Option<Instant>,
    /// How many frames in a row could not be shown.
    failures: u32,
    /// The last complaint, which is not repeated for every frame.
    complaint: Option<String>,
}

impl Screen {
    /// How long a frame stays on the screen.
    fn interval(&self) -> Duration {
        interval(OutputMode::from(self.mode).refresh)
    }

    fn complain(&mut self, complaint: String) {
        if self.complaint.as_ref() != Some(&complaint) {
            eprintln!("moss: {}: {complaint}", self.output.name());
            self.complaint = Some(complaint);
        }
    }
}

fn interval(refresh: i32) -> Duration {
    let refresh = u64::try_from(refresh).unwrap_or(0).clamp(1_000, 1_000_000);
    Duration::from_nanos(1_000_000_000_000 / refresh)
}

/// When to go on after a frame was shown. Virtual monitors report that at once, and animations
/// would then run as fast as the computer can draw them.
fn rest_after(previous: Option<Instant>, now: Instant, interval: Duration) -> Option<Instant> {
    let due = previous? + interval;
    (now + interval / 2 < due).then_some(due)
}

/// A graphics card that was just opened.
struct Card {
    device: DrmDevice,
    notifier: DrmDeviceNotifier,
    fd: DrmDeviceFd,
    node: DrmNode,
}

/// The graphics card, and the monitors that it drives.
struct Screens {
    renderer: GlesRenderer,
    /// Where clients should draw.
    node: DrmNode,
    // The screens hand their part of the card back before it is closed.
    screens: Vec<Screen>,
    manager: Manager,
    flags: FrameFlags,
    active: bool,
}

pub fn run(config: &Config) -> Result<(), Box<dyn Error>> {
    let Session {
        mut event_loop,
        mut state,
        display_name,
        sockets: _sockets,
    } = start(config)?;
    let handle = event_loop.handle();
    let notes = Notes::default();

    let (mut session, session_events) = LibSeatSession::new()?;
    let seat = session.seat();
    let udev = UdevBackend::new(&seat)?;
    let card = open_card(&mut session, &seat, &udev)?;
    let (card_number, shown) = (card.node.dev_id(), notes.clone());
    let (mut screens, notifier) = Screens::new(card)?;

    handle.insert_source(notifier, move |event, details, _| match event {
        DrmEvent::VBlank(crtc) => {
            let time = details.as_ref().map(|details| details.time);
            let sequence = details.as_ref().map_or(0, |details| details.sequence);
            shown.borrow_mut().push(Note::Shown(crtc, time, sequence));
        }
        DrmEvent::Error(error) => eprintln!("moss: the graphics card reports: {error}"),
    })?;

    let noted = notes.clone();
    handle.insert_source(session_events, move |event, (), _| {
        noted.borrow_mut().push(match event {
            SessionEvent::PauseSession => Note::Paused,
            SessionEvent::ActivateSession => Note::Resumed,
        });
    })?;

    let noted = notes.clone();
    handle.insert_source(udev, move |event, (), _| match event {
        UdevEvent::Changed { device_id } if device_id == card_number => {
            noted.borrow_mut().push(Note::MonitorsChanged);
        }
        UdevEvent::Removed { device_id } if device_id == card_number => {
            noted.borrow_mut().push(Note::CardRemoved);
        }
        // Further cards are not used.
        UdevEvent::Added { .. } | UdevEvent::Changed { .. } | UdevEvent::Removed { .. } => {}
    })?;

    let interface = LibinputSessionInterface::from(session.clone());
    let mut libinput = Libinput::new_with_udev(interface);
    libinput
        .udev_assign_seat(&seat)
        .map_err(|()| format!("could not open the input devices of {seat}"))?;
    let noted = notes.clone();
    let input = LibinputInputBackend::new(libinput.clone());
    handle.insert_source(input, move |event, (), state| match event {
        InputEvent::DeviceAdded { device } => noted.borrow_mut().push(Note::DeviceAdded(device)),
        InputEvent::DeviceRemoved { device } => {
            noted.borrow_mut().push(Note::DeviceRemoved(device));
        }
        event => state.process_input(event),
    })?;

    // SAFETY: nothing has been started yet that could read the environment at the same time.
    unsafe { export_environment(&display_name, config) };
    advertise_buffers(&mut state, &screens.renderer, screens.node.dev_id());
    screens.update_monitors(&mut state);
    if screens.screens.is_empty() {
        eprintln!("moss: no monitor is connected; waiting for one");
    }
    let mut painter = Painter::new(&config.cursor);
    let mut devices = Devices::default();
    process::spawn_startup(config);

    while !state.layout.quit_requested {
        event_loop.dispatch(screens.patience(), &mut state)?;
        let happened = std::mem::take(&mut *notes.borrow_mut());
        for note in happened {
            match note {
                Note::Shown(crtc, time, sequence) => {
                    screens.frame_shown(&mut state, crtc, time, sequence);
                }
                Note::Paused => {
                    libinput.suspend();
                    // The other console gets the releases of the keys that are held now.
                    state.release_all_keys();
                    state.touch_cancel();
                    screens.pause();
                }
                Note::Resumed => {
                    if libinput.resume().is_err() {
                        eprintln!("moss: could not open the input devices again");
                    }
                    devices.show_lights_again();
                    screens.resume(&mut state);
                }
                Note::MonitorsChanged => screens.update_monitors(&mut state),
                Note::CardRemoved => return Err("the graphics card was removed".into()),
                Note::DeviceAdded(device) => devices.add(device, &state.config.input),
                Note::DeviceRemoved(device) => devices.remove(&device),
            }
        }
        state.refresh();
        for request in std::mem::take(&mut state.backend_requests) {
            match request {
                BackendRequest::SwitchConsole(number) => {
                    if let Err(error) = session.change_vt(number) {
                        eprintln!("moss: could not switch to console {number}: {error}");
                    }
                }
                BackendRequest::ConfigureInput => devices.set_up_again(&state.config.input),
                BackendRequest::ConfigureOutputs => {
                    for screen in &screens.screens {
                        state.configure_output(&screen.output);
                    }
                    screens.update_monitors(&mut state);
                    state.refresh();
                }
            }
        }
        devices.show_lights(state.keyboard.led_state());
        for (dmabuf, _) in &state.pending_dmabufs {
            // Only buffers of this card can go to a screen without being copied.
            dmabuf.set_node(screens.node);
        }
        import_dmabufs(&mut state, &mut screens.renderer);
        take_screenshots(&mut state, &mut screens.renderer, &mut painter);
        screens.draw(&mut state, &mut painter);
        state.display_handle.flush_clients()?;
    }
    Ok(())
}

/// Opens the card that `MOSS_DRM_DEVICE` names, or else the first one with a monitor.
fn open_card(
    session: &mut LibSeatSession,
    seat: &str,
    udev: &UdevBackend,
) -> Result<Card, Box<dyn Error>> {
    let known: Vec<&Path> = udev.device_list().map(|(_, path)| path).collect();
    if let Some(path) = std::env::var_os("MOSS_DRM_DEVICE").map(PathBuf::from) {
        if !path.is_absolute() {
            return Err("MOSS_DRM_DEVICE must be an absolute DRM node path".into());
        }
        if !known.contains(&path.as_path()) {
            let path = path.display();
            return Err(format!("DRM node {path} is not assigned to seat {seat}").into());
        }
        return open(session, &path);
    }
    let first = primary_gpu(seat)?;
    let others = known
        .into_iter()
        .filter(|path| Some(*path) != first.as_deref());
    let mut without_monitor = None;
    let mut problems = Vec::new();
    for path in first.as_deref().into_iter().chain(others) {
        match open(session, path) {
            Ok(card) => match connected(&card.device) {
                Ok(monitors) if !monitors.is_empty() => return Ok(card),
                Ok(_) => without_monitor = without_monitor.or(Some(card)),
                Err(error) => problems.push(format!("{}: {error}", path.display())),
            },
            Err(error) => problems.push(format!("{}: {error}", path.display())),
        }
    }
    without_monitor.ok_or_else(|| match problems.is_empty() {
        true => format!("seat {seat} has no graphics card").into(),
        false => format!("no graphics card can be used: {}", problems.join("; ")).into(),
    })
}

fn open(session: &mut LibSeatSession, path: &Path) -> Result<Card, Box<dyn Error>> {
    let node = DrmNode::from_path(path)?;
    let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
    let fd = DrmDeviceFd::new(DeviceFd::from(session.open(path, flags)?));
    let (device, notifier) = DrmDevice::new(fd.clone(), true)?;
    Ok(Card {
        device,
        notifier,
        fd,
        node,
    })
}

impl Screens {
    fn new(card: Card) -> Result<(Self, DrmDeviceNotifier), Box<dyn Error>> {
        let gbm = GbmDevice::new(card.fd)?;
        // SAFETY: the display keeps the GBM device, and with it the card, open.
        let display = unsafe { EGLDisplay::new(gbm.clone())? };
        let device = EGLDevice::device_for_display(&display)?;
        let set = |name: &str| std::env::var_os(name).is_some_and(|value| value == "1");
        if device.is_software() && !set("MOSS_ALLOW_SOFTWARE_RENDERING") {
            return Err(
                "the graphics card cannot draw by itself, and the processor would have to do \
                 it; set MOSS_ALLOW_SOFTWARE_RENDERING=1 if that is fine"
                    .into(),
            );
        }
        let node = device.try_get_render_node().ok().flatten();
        let node = node.unwrap_or(card.node);
        let context = EGLContext::new(&display)?;
        // SAFETY: the context is new, and everything is drawn on this thread.
        let renderer = unsafe { GlesRenderer::new(context)? };
        let manager = Manager::new(
            card.device,
            Allocator::new(
                gbm.clone(),
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
            ),
            Exporter::new(gbm.clone(), Some(node)),
            Some(gbm),
            [Fourcc::Argb8888, Fourcc::Abgr8888],
            renderer.dmabuf_formats(),
        );
        // Overlay planes are left alone, as many drivers have trouble with them.
        let flags = if set("MOSS_NO_SCANOUT") {
            FrameFlags::empty()
        } else {
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT
        };
        let screens = Self {
            renderer,
            node,
            screens: Vec::new(),
            manager,
            flags,
            active: true,
        };
        Ok((screens, card.notifier))
    }

    /// How long to wait for events at most.
    fn patience(&self) -> Option<Duration> {
        if !self.active {
            return None;
        }
        let due = self.screens.iter().filter_map(|screen| match screen.phase {
            Phase::Resting(due) => Some(due),
            Phase::Ready | Phase::Flipping => None,
        });
        due.min()
            .map(|due| due.saturating_duration_since(Instant::now()))
    }

    fn pause(&mut self) {
        self.active = false;
        self.manager.pause();
    }

    fn resume(&mut self, state: &mut WaylandState) {
        if let Err(error) = self.manager.activate(false) {
            eprintln!("moss: could not take the screens back: {error}");
        }
        self.active = true;
        for screen in &mut self.screens {
            // What was on its way when the screens were taken will not arrive any more.
            screen.phase = Phase::Ready;
            if let Ok(Some(mut lost)) = screen.surface.frame_submitted() {
                lost.feedback.discarded();
            }
            screen.surface.reset_buffers();
            screen.dark = false;
            screen.outdated = true;
        }
        self.update_monitors(state);
    }

    /// Brings the screens in line with the monitors that are connected and the settings.
    fn update_monitors(&mut self, state: &mut WaylandState) {
        if !self.active {
            // It is done when the screens are back.
            return;
        }
        let mut monitors = match connected(self.manager.device()) {
            Ok(monitors) => monitors,
            Err(error) => {
                eprintln!("moss: could not ask the graphics card for its monitors: {error}");
                return;
            }
        };
        monitors.retain(|monitor| state.config.output(&monitor.name).enabled);

        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.screens)
            .into_iter()
            .partition(|screen| {
                let mut monitors = monitors.iter();
                monitors.any(|monitor| monitor.connector == screen.connector)
            });
        self.screens = kept;
        let freed = !gone.is_empty();
        for screen in gone {
            state.remove_output(&screen.output);
        }
        if freed {
            let nothing = DrmOutputRenderElements::<GlesRenderer, Element>::new();
            let restored = self
                .manager
                .try_to_restore_modifiers(&mut self.renderer, &nothing);
            if let Err(error) = restored {
                eprintln!("moss: could not rearrange the screens: {error}");
            }
        }

        let (known, new): (Vec<_>, Vec<_>) = monitors.into_iter().partition(|monitor| {
            let mut screens = self.screens.iter();
            screens.any(|screen| screen.connector == monitor.connector)
        });
        for monitor in known {
            self.update_mode(state, &monitor);
        }
        let taken: Vec<crtc::Handle> = self.screens.iter().map(|screen| screen.crtc).collect();
        let choices: Vec<Vec<crtc::Handle>> = new.iter().map(|m| m.crtcs.clone()).collect();
        for (monitor, crtc) in new.iter().zip(distribute(&choices, &taken)) {
            let added = match crtc {
                Some(crtc) => self.add_screen(state, monitor, crtc),
                None => Err("the graphics card cannot drive this many monitors".into()),
            };
            if let Err(error) = added {
                eprintln!("moss: could not use {}: {error}", monitor.name);
            }
        }
        // Everything is drawn again, as rearranging may have left other pictures behind.
        state.needs_redraw = true;
    }

    fn add_screen(
        &mut self,
        state: &mut WaylandState,
        monitor: &Monitor,
        crtc: crtc::Handle,
    ) -> Result<(), Box<dyn Error>> {
        let mode = choose_mode(monitor, &state.config.output(&monitor.name));
        let output = Output::new(
            monitor.name.clone(),
            PhysicalProperties {
                size: monitor.millimetres.into(),
                subpixel: monitor.subpixel,
                make: monitor.make.clone(),
                model: monitor.model.clone(),
            },
        );
        for offer in &monitor.modes {
            output.add_mode(OutputMode::from(*offer));
        }
        output.change_current_state(Some(mode.into()), None, None, None);
        output.set_preferred(choose_mode(monitor, &Default::default()).into());
        let nothing = DrmOutputRenderElements::<GlesRenderer, Element>::new();
        let surface = self
            .manager
            .initialize_output(
                crtc,
                mode,
                &[monitor.connector],
                &output,
                None,
                &mut self.renderer,
                &nothing,
            )
            .map_err(|error| error.to_string())?;
        self.screens.push(Screen {
            output: output.clone(),
            connector: monitor.connector,
            crtc,
            mode,
            surface,
            phase: Phase::Ready,
            outdated: true,
            dark: false,
            shown_at: None,
            failures: 0,
            complaint: None,
        });
        state.add_output(output);
        Ok(())
    }

    /// Changes the mode of a monitor that stays, if another one fits better now.
    fn update_mode(&mut self, state: &mut WaylandState, monitor: &Monitor) {
        let mut screens = self.screens.iter_mut();
        let Some(screen) = screens.find(|screen| screen.connector == monitor.connector) else {
            return;
        };
        let mode = choose_mode(monitor, &state.config.output(&monitor.name));
        if mode == screen.mode {
            return;
        }
        let nothing = DrmOutputRenderElements::<GlesRenderer, Element>::new();
        let changed = screen.surface.use_mode(mode, &mut self.renderer, &nothing);
        if let Err(error) = changed {
            screen.complain(format!("could not change the mode: {error}"));
            return;
        }
        // The change took the place of the frame that was on its way, if any.
        screen.phase = Phase::Ready;
        screen.mode = mode;
        screen.outdated = true;
        let output = screen.output.clone();
        output.change_current_state(Some(mode.into()), None, None, None);
        state.output_changed(&output);
    }

    /// A frame has reached its screen.
    fn frame_shown(
        &mut self,
        state: &mut WaylandState,
        crtc: crtc::Handle,
        time: Option<DrmEventTime>,
        sequence: u32,
    ) {
        let Some(screen) = self.screens.iter_mut().find(|screen| screen.crtc == crtc) else {
            return;
        };
        let shown = match screen.surface.frame_submitted() {
            Ok(shown) => shown,
            Err(error) => {
                screen.complain(format!("could not finish a frame: {error}"));
                None
            }
        };
        let interval = screen.interval();
        let now = Instant::now();
        if screen.phase == Phase::Flipping {
            screen.phase = match rest_after(screen.shown_at, now, interval) {
                Some(due) => Phase::Resting(due),
                None => Phase::Ready,
            };
        }
        screen.shown_at = Some(match screen.phase {
            Phase::Resting(due) => due,
            Phase::Ready | Phase::Flipping => now,
        });
        let Some(mut shown) = shown else {
            return;
        };
        let (time, kind) = match time {
            Some(DrmEventTime::Monotonic(time)) if !time.is_zero() => (
                Time::<Monotonic>::from(time),
                Kind::Vsync | Kind::HwClock | Kind::HwCompletion,
            ),
            _ => (state.clock.now(), Kind::Vsync),
        };
        let refresh = Refresh::fixed(interval);
        shown
            .feedback
            .presented(time, refresh, u64::from(sequence), kind);
        if shown.locked {
            let name = screen.output.name();
            state.lock_shown_on(&name);
        }
    }

    /// Draws whatever has changed on the screens that are ready for it.
    fn draw(&mut self, state: &mut WaylandState, painter: &mut Painter) {
        if std::mem::take(&mut state.needs_redraw) {
            for screen in &mut self.screens {
                screen.outdated = true;
            }
        }
        if !self.active {
            return;
        }
        for screen in &mut self.screens {
            if matches!(screen.phase, Phase::Resting(due) if due <= Instant::now()) {
                screen.phase = Phase::Ready;
                state.send_frames(&screen.output);
            }
            if screen.phase != Phase::Ready {
                continue;
            }
            if state.outputs_asleep {
                if !screen.dark {
                    match screen.surface.with_compositor(|surface| surface.clear()) {
                        Ok(()) => screen.dark = true,
                        Err(error) => screen.complain(format!("could not switch off: {error}")),
                    }
                }
                state.lock_shown_on(&screen.output.name());
                continue;
            }
            if screen.dark {
                screen.dark = false;
                screen.outdated = true;
            }
            if screen.outdated {
                screen.outdated = painter.is_animated(state, &screen.output);
                draw_frame(screen, &mut self.renderer, self.flags, state, painter);
            }
        }
    }
}

fn draw_frame(
    screen: &mut Screen,
    renderer: &mut GlesRenderer,
    flags: FrameFlags,
    state: &mut WaylandState,
    painter: &mut Painter,
) {
    let output = screen.output.clone();
    let name = output.name();
    let Some(index) = state.layout.outputs.iter().position(|o| o.name == name) else {
        return;
    };
    let elements = painter.elements(renderer, state, index, &output, false);
    let drawn = screen
        .surface
        .render_frame(renderer, &elements, background(state), flags)
        .map(|frame| {
            if frame.needs_sync() {
                if let PrimaryPlaneElement::Swapchain(element) = &frame.primary_element {
                    // It only fails if the wait is interrupted. The frame is then early at worst.
                    let _ = element.sync.wait();
                }
            }
            !frame.is_empty
        })
        .map_err(|error| error.to_string());
    let queued = drawn.and_then(|changed| {
        if changed {
            let shown = Shown {
                feedback: state.take_feedback(index, &output),
                locked: state.lock.is_locked(),
            };
            let queued = screen.surface.queue_frame(shown);
            queued.map_err(|error| error.to_string())?;
        }
        Ok(changed)
    });
    match queued {
        Ok(true) => {
            screen.phase = Phase::Flipping;
            (screen.failures, screen.complaint) = (0, None);
            state.send_frames(&output);
        }
        Ok(false) => {
            // The clients go on at the speed of the screen all the same.
            screen.phase = Phase::Resting(Instant::now() + screen.interval());
            state.lock_shown_on(&name);
        }
        Err(error) => {
            // One can fail because the screens were just taken, which is heard of only later.
            screen.failures += 1;
            if screen.failures > 1 {
                screen.complain(format!("could not show a frame: {error}"));
            }
            screen.phase = Phase::Resting(Instant::now() + screen.interval());
            screen.outdated = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_last_as_long_as_the_mode_says() {
        assert_eq!(interval(60_000), Duration::from_nanos(16_666_666));
        assert_eq!(interval(144_000), Duration::from_nanos(6_944_444));
        // Nonsense from a driver must not stop the screen or divide by zero.
        assert_eq!(interval(0), Duration::from_secs(1));
        assert_eq!(interval(-5), Duration::from_secs(1));
        assert_eq!(interval(i32::MAX), Duration::from_millis(1));
    }

    #[test]
    fn a_screen_that_answers_at_once_is_slowed_down() {
        let (start, frame) = (Instant::now(), Duration::from_millis(16));
        assert_eq!(rest_after(None, start, frame), None);
        let early = start + Duration::from_millis(1);
        assert_eq!(rest_after(Some(start), early, frame), Some(start + frame));
        // A real one is never exact.
        for late in [12, 15, 16, 17, 40] {
            let now = start + Duration::from_millis(late);
            assert_eq!(rest_after(Some(start), now, frame), None);
        }
    }
}
