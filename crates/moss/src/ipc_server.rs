//! Nonblocking calloop adapter for the shared versioned Unix-socket protocol.

use crate::state::CompositorState;
use calloop::{
    generic::Generic, Interest, LoopHandle, Mode as PollMode, PostAction, RegistrationToken,
};
use moss_ipc::{Command, Request, RequestFrame, ResponseFrame, MAX_FRAME_BYTES, PROTOCOL_VERSION};
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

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

pub fn register<S: IpcState + 'static>(
    handle: &LoopHandle<'_, S>,
    path: &Path,
) -> io::Result<RegistrationToken> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let listener = UnixListener::bind(path)?;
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
                            match read_request(client) {
                                Ok(Some(frame)) => {
                                    let response = handle_request(
                                        frame,
                                        state.compositor_state(),
                                        &client.stream,
                                    );
                                    let result =
                                        moss_ipc::write_frame(&mut &client.stream, &response);
                                    if result.is_err() {
                                        return Ok(PostAction::Remove);
                                    }
                                    Ok(PostAction::Remove)
                                }
                                Ok(None) => Ok(PostAction::Continue),
                                Err(_) => Ok(PostAction::Remove),
                            }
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
                        serde_json::from_slice(&frame).map_err(io::Error::other)?;
                    return Ok(Some(request));
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(None),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn handle_request(
    frame: RequestFrame,
    state: &mut CompositorState,
    stream: &UnixStream,
) -> ResponseFrame {
    let id = frame.id;
    if frame.version != PROTOCOL_VERSION {
        return ResponseFrame::error(
            id,
            "version_mismatch",
            format!(
                "client protocol {}, server protocol {}",
                frame.version, PROTOCOL_VERSION
            ),
        );
    }
    match frame.request {
        Request::Command(Command::Spawn(command)) => {
            let result = std::process::Command::new("/bin/sh")
                .arg("-lc")
                .arg(command)
                .spawn();
            match result {
                Ok(_) => ResponseFrame::ok(id),
                Err(error) => ResponseFrame::error(id, "spawn_failed", error.to_string()),
            }
        }
        Request::Command(Command::Quit) => {
            let events = state.apply(&Command::Quit).unwrap_or_default();
            state.publish(&events);
            ResponseFrame::ok(id)
        }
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moss_ipc::{Direction, Event, EventKind, Query, Reply};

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
