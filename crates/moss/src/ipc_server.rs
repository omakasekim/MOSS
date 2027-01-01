//! Nonblocking calloop adapter for the shared versioned Unix-socket protocol.

use crate::state::{self, CompositorState};
use calloop::{
    generic::Generic, Interest, LoopHandle, Mode as PollMode, PostAction, RegistrationToken,
};
use moss_ipc::{Command, Request, RequestFrame, ResponseFrame, MAX_FRAME_BYTES, PROTOCOL_VERSION};
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

struct IpcClient {
    stream: UnixStream,
    input: Vec<u8>,
}
impl AsFd for IpcClient {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

pub trait IpcState {
    fn compositor_state(&mut self) -> &mut CompositorState;
}

impl IpcState for CompositorState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        self
    }
}

/// Remove a socket file left behind by a compositor that exited without
/// cleaning up, so `bind` does not fail with "address in use". A socket that
/// still accepts connections belongs to a running instance and is kept; a
/// path that is not a socket is never deleted.
fn remove_stale_socket(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !meta.file_type().is_socket() {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            format!("{} exists and is not a socket", path.display()),
        ));
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(io::Error::new(
            ErrorKind::AddrInUse,
            format!("another MOSS instance is listening on {}", path.display()),
        )),
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => fs::remove_file(path),
        Err(error) => Err(error),
    }
}

pub fn register<S: IpcState + 'static>(
    handle: &LoopHandle<'_, S>,
    path: &Path,
) -> io::Result<RegistrationToken> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    remove_stale_socket(path)?;
    let listener = UnixListener::bind(path)?;
    // The protocol can spawn shell commands, so only the owner may connect,
    // whatever the process umask is.
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let source = Generic::new(listener, Interest::READ, PollMode::Level);
    let source_handle = handle.clone();
    handle
        .insert_source(source, move |_, listener, _state| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stream.set_nonblocking(true).is_err() {
                            continue;
                        }
                        let client = IpcClient {
                            stream,
                            input: Vec::with_capacity(512),
                        };
                        let client_source = Generic::new(client, Interest::READ, PollMode::Level);
                        let _ = source_handle.insert_source(client_source, |_, client, state| {
                            // SAFETY: only connection buffers and I/O are mutated; the registered
                            // file descriptor itself remains in place until calloop removes it.
                            let client = unsafe { client.get_mut() };
                            let response = match read_request(client) {
                                Ok(Some(frame)) => {
                                    let state = state.compositor_state();
                                    match handle_request(frame, state, &client.stream) {
                                        Some(response) => response,
                                        // The answer follows once the work is done.
                                        None => return Ok(PostAction::Remove),
                                    }
                                }
                                Ok(None) => return Ok(PostAction::Continue),
                                Err(error) if error.kind() == ErrorKind::InvalidData => {
                                    ResponseFrame::error(0, "invalid_request", error.to_string())
                                }
                                Err(_) => return Ok(PostAction::Remove),
                            };
                            let _ = send_response(&client.stream, &response);
                            Ok(PostAction::Remove)
                        });
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|error| io::Error::other(format!("failed to register MOSS IPC listener: {error}")))
}

/// Removes the socket at the end of a session.
pub fn remove_socket(path: &Path) {
    let is_socket = fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket());
    if is_socket {
        if let Err(error) = fs::remove_file(path) {
            eprintln!("moss: could not remove {}: {error}", path.display());
        }
    }
}

/// Answers a request that took a while. The client may have given up, which is fine.
pub fn answer_later(stream: &UnixStream, response: &ResponseFrame) {
    let _ = send_response(stream, response);
}

/// How long a client may take to receive its answer before the compositor moves on.
const RESPONSE_TIMEOUT: Duration = Duration::from_millis(250);

/// Sends a whole response. A list of many windows is larger than a socket buffer, and a
/// nonblocking write would cut it off in the middle.
fn send_response(stream: &UnixStream, response: &ResponseFrame) -> io::Result<()> {
    stream.set_write_timeout(Some(RESPONSE_TIMEOUT))?;
    stream.set_nonblocking(false)?;
    let result = match moss_ipc::write_frame(&mut &*stream, response) {
        Err(moss_ipc::FrameError::TooLarge) => {
            let error = ResponseFrame::error(response.id, "too_large", "the answer is too long");
            moss_ipc::write_frame(&mut &*stream, &error)
        }
        result => result,
    }
    .map_err(io::Error::other);
    // A subscription keeps using this socket, for events that must never block.
    stream.set_nonblocking(true)?;
    result
}

fn read_request(client: &mut IpcClient) -> io::Result<Option<RequestFrame>> {
    let mut buffer = [0u8; 4096];
    loop {
        match client.stream.read(&mut buffer) {
            Ok(0) => {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "client disconnected",
                ))
            }
            Ok(count) => {
                client.input.extend_from_slice(&buffer[..count]);
                if client.input.len() > MAX_FRAME_BYTES {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "IPC frame too large",
                    ));
                }
                if let Some(end) = client.input.iter().position(|byte| *byte == b'\n') {
                    let mut frame = client.input.drain(..=end).collect::<Vec<_>>();
                    frame.pop();
                    if frame.last() == Some(&b'\r') {
                        frame.pop();
                    }
                    let request: RequestFrame =
                        serde_json::from_slice(&frame).map_err(|error| {
                            io::Error::new(ErrorKind::InvalidData, error.to_string())
                        })?;
                    return Ok(Some(request));
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(None),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Carries out a request. Returns no answer if one follows later.
fn handle_request(
    frame: RequestFrame,
    state: &mut CompositorState,
    stream: &UnixStream,
) -> Option<ResponseFrame> {
    let id = frame.id;
    if frame.version != PROTOCOL_VERSION {
        return Some(ResponseFrame::error(
            id,
            "version_mismatch",
            format!(
                "client protocol {}, server protocol {}",
                frame.version, PROTOCOL_VERSION
            ),
        ));
    }
    Some(match frame.request {
        Request::Command(Command::Spawn(command)) => match crate::process::spawn_shell(&command) {
            Ok(()) => ResponseFrame::ok(id),
            Err(error) => ResponseFrame::error(id, "spawn_failed", error.to_string()),
        },
        Request::Command(Command::ReloadConfig) => match crate::config::Config::load() {
            Ok(config) => {
                let events = state.reconfigure(&config);
                state.publish(&events);
                ResponseFrame::ok(id)
            }
            Err(error) => ResponseFrame::error(id, "reload_failed", error.to_string()),
        },
        Request::Command(Command::Screenshot { path }) => match stream.try_clone() {
            Ok(stream) => {
                state.requests.push(state::Request::Screenshot {
                    path,
                    reply: Some((stream, id)),
                });
                return None;
            }
            Err(error) => ResponseFrame::error(id, "screenshot_failed", error.to_string()),
        },
        Request::Command(command) => match state.apply(&command) {
            Ok(events) => {
                state.publish(&events);
                ResponseFrame::ok(id)
            }
            Err(error) => ResponseFrame::error(id, "invalid_command", error),
        },
        Request::Query(query) => ResponseFrame::data(id, state.query(&query)),
        Request::Subscribe { events } => match stream.try_clone() {
            Ok(stream) => {
                state.add_subscriber(stream, id, events);
                ResponseFrame::ok(id)
            }
            Err(error) => ResponseFrame::error(id, "subscribe_failed", error.to_string()),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use moss_ipc::{Direction, Event, EventKind, Query, Reply};

    fn handle_request(
        frame: RequestFrame,
        state: &mut CompositorState,
        stream: &UnixStream,
    ) -> ResponseFrame {
        super::handle_request(frame, state, stream).expect("an answer at once")
    }

    fn request(id: u64, request: Request) -> RequestFrame {
        RequestFrame::new(id, request)
    }

    #[test]
    fn commands_queries_and_quit_use_compositor_state() {
        let (server, _client) = UnixStream::pair().unwrap();
        let mut state = CompositorState::default();
        let command = handle_request(
            request(
                1,
                Request::Command(Command::SetGaps {
                    inner: 7,
                    outer: 13,
                }),
            ),
            &mut state,
            &server,
        );
        assert!(matches!(command.reply, Reply::Ok));
        assert_eq!(state.inner_gap, 7);
        let _ = state.add_window("one");
        let focus = handle_request(
            request(
                2,
                Request::Command(Command::FocusDirection(Direction::Left)),
            ),
            &mut state,
            &server,
        );
        assert!(matches!(focus.reply, Reply::Ok));
        let query = handle_request(
            request(3, Request::Query(Query::GetVersion)),
            &mut state,
            &server,
        );
        assert!(matches!(query.reply, Reply::Data(_)));
        let quit = handle_request(
            request(4, Request::Command(Command::Quit)),
            &mut state,
            &server,
        );
        assert!(matches!(quit.reply, Reply::Ok));
        assert!(state.quit_requested);
    }

    #[test]
    fn calloop_listener_accepts_and_answers_a_json_lines_request() {
        let path = std::env::temp_dir().join(format!("moss-ipc-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut event_loop = calloop::EventLoop::<CompositorState>::try_new().unwrap();
        register(&event_loop.handle(), &path).unwrap();
        let mut state = CompositorState::default();
        let mut client = UnixStream::connect(&path).unwrap();
        moss_ipc::write_frame(&mut client, &request(77, Request::Query(Query::GetVersion)))
            .unwrap();
        event_loop
            .dispatch(Some(std::time::Duration::ZERO), &mut state)
            .unwrap();
        event_loop
            .dispatch(Some(std::time::Duration::from_millis(50)), &mut state)
            .unwrap();
        let response: ResponseFrame =
            moss_ipc::read_frame(&mut std::io::BufReader::new(&mut client))
                .unwrap()
                .unwrap();
        assert_eq!(response.id, 77);
        assert!(matches!(response.reply, Reply::Data(_)));
        drop(client);
        drop(event_loop);
        std::fs::remove_file(path).unwrap();
    }

    /// Sends raw bytes to a served socket and returns the answer.
    fn exchange(tag: &str, mut state: CompositorState, request: &[u8]) -> ResponseFrame {
        use std::io::Write;
        let path = temp_socket(tag);
        let mut event_loop = calloop::EventLoop::<CompositorState>::try_new().unwrap();
        register(&event_loop.handle(), &path).unwrap();
        let mut client = UnixStream::connect(&path).unwrap();
        client.write_all(request).unwrap();
        let reader =
            std::thread::spawn(move || moss_ipc::read_frame(&mut std::io::BufReader::new(client)));
        while !reader.is_finished() {
            event_loop
                .dispatch(Some(Duration::from_millis(5)), &mut state)
                .unwrap();
        }
        std::fs::remove_file(path).unwrap();
        reader.join().unwrap().unwrap().expect("no answer")
    }

    #[test]
    fn a_reply_larger_than_the_socket_buffer_arrives_whole() {
        let mut state = CompositorState::default();
        for i in 0..3000 {
            state.add_window(format!("window {i} {}", "x".repeat(200)));
        }
        let mut bytes = Vec::new();
        moss_ipc::write_frame(&mut bytes, &request(5, Request::Query(Query::GetWindows))).unwrap();
        let Reply::Data(windows) = exchange("large", state, &bytes).reply else {
            panic!("expected data");
        };
        let windows = windows.as_array().unwrap();
        assert_eq!(windows.len(), 3000);
        // Too much for one answer as a whole, so the titles are shortened and nothing is lost.
        assert_eq!(windows[2999]["title"], "window 2999 xxxxxxxxxxxxxxxxxxxx");
    }

    #[test]
    fn a_malformed_request_is_answered_with_its_error() {
        let response = exchange("malformed", CompositorState::default(), b"{\"id\":1}\n");
        let Reply::Error { code, .. } = response.reply else {
            panic!("expected an error");
        };
        assert_eq!(code, "invalid_request");
    }

    #[test]
    fn reloading_applies_the_settings_and_tells_subscribers() {
        let (server, client) = UnixStream::pair().unwrap();
        let mut state = CompositorState::default();
        state.add_subscriber(server, 9, vec![EventKind::ConfigReloaded]);
        let config = toml::from_str(
            "[general]\ninner_gap = 1\nouter_gap = 2\nlayout = 'monocle'\nterminal = 'xterm'\n",
        )
        .unwrap();
        let events = state.reconfigure(&config);
        state.publish(&events);
        assert_eq!((state.inner_gap, state.outer_gap), (1, 2));
        assert_eq!(state.workspaces[&4].layout, moss_ipc::Layout::Monocle);
        assert_eq!(state.terminal, "xterm");
        let event: ResponseFrame = moss_ipc::read_frame(&mut std::io::BufReader::new(client))
            .unwrap()
            .unwrap();
        assert_eq!(event.reply, Reply::Event(Event::ConfigReloaded));
    }

    fn temp_socket(tag: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("moss-{tag}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn register_replaces_a_stale_socket_left_by_a_crash() {
        let path = temp_socket("stale");
        // A listener that is dropped leaves its socket file behind; bind()
        // on it used to fail with "address in use".
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let event_loop = calloop::EventLoop::<CompositorState>::try_new().unwrap();
        register(&event_loop.handle(), &path).unwrap();
        assert!(UnixStream::connect(&path).is_ok());
        drop(event_loop);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn register_refuses_to_steal_a_live_socket_or_clobber_a_file() {
        let path = temp_socket("live");
        let _live = UnixListener::bind(&path).unwrap();
        let event_loop = calloop::EventLoop::<CompositorState>::try_new().unwrap();
        let err = register(&event_loop.handle(), &path).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AddrInUse);
        std::fs::remove_file(&path).unwrap();

        std::fs::write(&path, b"not a socket").unwrap();
        let err = register(&event_loop.handle(), &path).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"not a socket");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn socket_is_owner_only() {
        let path = temp_socket("mode");
        let event_loop = calloop::EventLoop::<CompositorState>::try_new().unwrap();
        register(&event_loop.handle(), &path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket mode {mode:o}");
        drop(event_loop);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn subscriber_receives_matching_events() {
        let (server, mut client) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut state = CompositorState::default();
        let reply = handle_request(
            request(
                12,
                Request::Subscribe {
                    events: vec![EventKind::WorkspaceChanged],
                },
            ),
            &mut state,
            &server,
        );
        assert!(matches!(reply.reply, Reply::Ok));
        state.publish(&[Event::WorkspaceChanged { workspace: 2 }]);
        let response: ResponseFrame =
            moss_ipc::read_frame(&mut std::io::BufReader::new(&mut client))
                .unwrap()
                .unwrap();
        assert_eq!(response.id, 12);
        assert!(matches!(
            response.reply,
            Reply::Event(Event::WorkspaceChanged { workspace: 2 })
        ));
    }
}
