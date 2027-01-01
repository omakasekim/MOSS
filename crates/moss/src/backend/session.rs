//! What both backends share: the event loop with its sockets, and the work that follows each
//! round of events.

use crate::{
    config::Config,
    handlers::wayland::WaylandState,
    ipc_server,
    render::{picture, Painter},
    screenshot,
    state::Request,
};
use calloop::{
    generic::Generic, EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};
use moss_ipc::ResponseFrame;
use smithay::{
    backend::renderer::{gles::GlesRenderer, ImportDma},
    reexports::wayland_server::Display,
    wayland::{dmabuf::DmabufFeedbackBuilder, socket::ListeningSocketSource},
};
use std::{
    error::Error,
    io,
    os::fd::{FromRawFd, OwnedFd},
};

pub struct Session {
    pub event_loop: EventLoop<'static, WaylandState>,
    pub state: WaylandState,
    /// The value of `WAYLAND_DISPLAY` for the programs of this session.
    pub display_name: String,
    pub sockets: Sockets,
}

/// Where programs and commands connect. They go when this is dropped, however the session
/// ends, so that the next one does not find them.
pub struct Sockets {
    handle: LoopHandle<'static, WaylandState>,
    sources: [RegistrationToken; 2],
}

impl Drop for Sockets {
    fn drop(&mut self) {
        for source in self.sources {
            self.handle.remove(source);
        }
        ipc_server::remove_socket(&moss_ipc::socket_path());
    }
}

/// Sets up the display, both sockets, and the signals that end a session.
pub fn start(config: &Config) -> Result<Session, Box<dyn Error>> {
    let event_loop: EventLoop<'static, WaylandState> = EventLoop::try_new()?;
    let handle = event_loop.handle();
    let display: Display<WaylandState> = Display::new()?;
    let state = WaylandState::new(display.handle(), handle.clone(), config.clone())?;

    // First, so that a second instance ends here and not after taking anything over.
    let commands = ipc_server::register(&handle, &moss_ipc::socket_path())?;

    let source = Generic::new(display, Interest::READ, Mode::Level);
    handle.insert_source(source, |_, display, state| {
        // SAFETY: the display stays where it is until the event loop drops it.
        unsafe { display.get_mut() }.dispatch_clients(state)?;
        Ok(PostAction::Continue)
    })?;

    let socket = ListeningSocketSource::new_auto()?;
    let display_name = socket.socket_name().to_string_lossy().into_owned();
    let programs = handle.insert_source(socket, |stream, _, state| {
        state.insert_client(stream, false);
    })?;
    let sockets = Sockets {
        handle: handle.clone(),
        sources: [commands, programs],
    };

    let signals = Generic::new(end_signals()?, Interest::READ, Mode::Level);
    handle.insert_source(signals, |_, _, state| {
        state.layout.quit_requested = true;
        Ok(PostAction::Remove)
    })?;
    state.watch_idleness()?;
    Ok(Session {
        event_loop,
        state,
        display_name,
        sockets,
    })
}

/// A file descriptor that becomes readable when the session is asked to end, so that it ends in
/// order: with the screen given back and the sockets removed.
fn end_signals() -> io::Result<OwnedFd> {
    // SAFETY: the signal set is initialized before it is used, and the new descriptor belongs
    // to nobody else.
    unsafe {
        let mut signals = std::mem::zeroed::<libc::sigset_t>();
        libc::sigemptyset(&mut signals);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut signals, signal);
        }
        if libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
        match libc::signalfd(-1, &signals, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK) {
            -1 => Err(io::Error::last_os_error()),
            fd => Ok(OwnedFd::from_raw_fd(fd)),
        }
    }
}

/// Tells the programs of this session where to connect.
///
/// # Safety
///
/// No other thread may be using the environment.
pub unsafe fn export_environment(display_name: &str, config: &Config) {
    let set = |name: &str, value: &str| unsafe { std::env::set_var(name, value) };
    set("WAYLAND_DISPLAY", display_name);
    set("XDG_SESSION_TYPE", "wayland");
    set("XDG_CURRENT_DESKTOP", "MOSS");
    set("XCURSOR_SIZE", &config.cursor.size.to_string());
    if !config.cursor.theme.is_empty() {
        set("XCURSOR_THEME", &config.cursor.theme);
    }
    if let Some(path) = moss_ipc::socket_path().to_str() {
        set("MOSS_SOCKET", path);
    }
    unsafe { std::env::remove_var("WAYLAND_SOCKET") };
}

/// Lets clients draw with the graphics card that has this number.
pub fn advertise_buffers(state: &mut WaylandState, renderer: &GlesRenderer, card: libc::dev_t) {
    let formats = renderer.dmabuf_formats();
    match DmabufFeedbackBuilder::new(card, formats).build() {
        Ok(feedback) => {
            let display = state.display_handle.clone();
            state
                .protocols
                .dmabuf
                .create_global_with_default_feedback::<WaylandState>(&display, &feedback);
        }
        Err(error) => eprintln!("moss: programs cannot use the graphics card: {error}"),
    }
}

/// Accepts or refuses the buffers that clients have placed in graphics memory.
pub fn import_dmabufs(state: &mut WaylandState, renderer: &mut GlesRenderer) {
    for (dmabuf, notifier) in std::mem::take(&mut state.pending_dmabufs) {
        if renderer.import_dmabuf(&dmabuf, None).is_ok() {
            // It fails if the client is gone, and then nobody needs the buffer.
            let _ = notifier.successful::<WaylandState>();
        } else {
            notifier.failed();
        }
    }
}

/// Takes the screenshots that were asked for, and answers those who wait for one.
pub fn take_screenshots(
    state: &mut WaylandState,
    renderer: &mut GlesRenderer,
    painter: &mut Painter,
) {
    for request in std::mem::take(&mut state.layout.requests) {
        let Request::Screenshot { path, reply } = request else {
            state.layout.requests.push(request);
            continue;
        };
        let result = if state.lock.is_locked() {
            Err("the screen is locked".to_owned())
        } else {
            picture(renderer, painter, state, state.layout.active_output)
                .and_then(|picture| screenshot::save(&picture, path.as_deref()))
        };
        match (&result, reply) {
            (Ok(path), Some((stream, id))) => {
                let data = serde_json::json!({ "path": path.to_string_lossy() });
                ipc_server::answer_later(&stream, &ResponseFrame::data(id, data));
            }
            (Err(error), Some((stream, id))) => {
                let frame = ResponseFrame::error(id, "screenshot_failed", error.clone());
                ipc_server::answer_later(&stream, &frame);
            }
            (Ok(path), None) => eprintln!("moss: saved a screenshot as {}", path.display()),
            (Err(error), None) => eprintln!("moss: could not take a screenshot: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_do_not_inherit_the_blocked_signals() {
        // A terminal that ignores being asked to end would be left behind after a session.
        std::thread::spawn(|| {
            let _signals = end_signals().unwrap();
            let output = std::process::Command::new("/bin/sh")
                .args(["-c", "grep SigBlk /proc/self/status"])
                .output()
                .unwrap();
            let text = String::from_utf8(output.stdout).unwrap();
            let mask = text.split_whitespace().last().unwrap();
            assert_eq!(u64::from_str_radix(mask, 16), Ok(0), "{text}");
        })
        .join()
        .unwrap();
    }
}
