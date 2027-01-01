//! Versioned JSON-lines IPC contract shared by MOSS and its companion tools.

mod command;
mod telemetry;

pub use command::{parse_command, COMMAND_HELP, DEFAULT_RESIZE};
pub use telemetry::{
    encode_privacy_status_feed, encode_provider_status_feed, parse_privacy_status_feed,
    parse_provider_status_feed, write_privacy_status_feed, write_provider_status_feed,
    PrivacyStatusFeed, ProviderHealth, ProviderStatusFeed, StatusFeedError, StatusProvider,
    WriteFeedError, STATUS_FEED_SCHEMA_VERSION,
};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

/// The version both sides must agree on. New commands, queries, events, and reply fields do not
/// change it, since they leave every existing message as it was: an older compositor answers a
/// command it does not know with `invalid_request`.
pub const PROTOCOL_VERSION: &str = "0.1.0";
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Resolve the compositor socket, honoring `MOSS_SOCKET` first and then XDG.
/// Without `XDG_RUNTIME_DIR` the socket lives in `/run/user/<uid>` of the
/// *calling* user (not a hard-coded uid 1000, which would point other users at
/// someone else's runtime directory).
pub fn socket_path() -> PathBuf {
    socket_path_from(
        std::env::var_os("MOSS_SOCKET"),
        std::env::var_os("XDG_RUNTIME_DIR"),
        current_uid(),
    )
}

/// Pure resolution logic behind [`socket_path`]. Empty variables are treated
/// as unset (an empty runtime dir would otherwise yield a relative path).
fn socket_path_from(
    moss_socket: Option<std::ffi::OsString>,
    runtime_dir: Option<std::ffi::OsString>,
    uid: u32,
) -> PathBuf {
    if let Some(path) = moss_socket.filter(|p| !p.is_empty()) {
        return path.into();
    }
    runtime_dir
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")))
        .join("moss.sock")
}

fn current_uid() -> u32 {
    // SAFETY: getuid(2) takes no arguments, cannot fail and has no side effects.
    unsafe { libc::getuid() }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    Bsp,
    MasterStack,
    Floating,
    Monocle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Command {
    FocusDirection(Direction),
    MoveWindow(Direction),
    SwitchWorkspace(u8),
    MoveToWorkspace(u8),
    ToggleFloating,
    SetGaps {
        inner: u32,
        outer: u32,
    },
    SetLayout(Layout),
    Spawn(String),
    KillActive,
    ReloadConfig,
    Quit,
    /// Focuses the window with this id, on whichever workspace it is.
    FocusWindow(String),
    /// Makes the focused window wider (right), narrower (left), taller (down), or shorter (up).
    Resize {
        direction: Direction,
        pixels: u32,
    },
    /// Goes on to the next layout: bsp, master-stack, floating, monocle.
    NextLayout,
    ToggleFullscreen,
    ToggleMaximized,
    FocusOutput(Direction),
    MoveToOutput(Direction),
    /// Switches all screens on or off. Input switches them on again.
    SetOutputsPower(bool),
    /// Forgets the clipboard and the primary selection.
    ClearClipboard,
    /// Starts the configured screen locker.
    Lock,
    /// Saves the focused output as a PNG file, which only the owner can read. Without a path,
    /// it goes to the pictures folder.
    Screenshot {
        path: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Query {
    GetWorkspaces,
    GetWindows,
    GetActiveWindow,
    GetOutputs,
    GetVersion,
    GetPrivacyStatus,
}

/// Coarse, allowlisted network state suitable for a privacy-aware status display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrivacyStatus {
    pub network: String,
    pub proxy: String,
    pub tor: String,
    pub mesh: String,
    pub radio: String,
    pub kill_switch: String,
}

impl Default for PrivacyStatus {
    fn default() -> Self {
        Self {
            network: "unknown".into(),
            proxy: "unknown".into(),
            tor: "unknown".into(),
            mesh: "unknown".into(),
            radio: "unknown".into(),
            kill_switch: "unknown".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    WorkspaceChanged,
    WindowFocused,
    WindowOpened,
    WindowClosed,
    ConfigReloaded,
    WindowUrgent,
    OutputsChanged,
    LockChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Request {
    Command(Command),
    Query(Query),
    Subscribe { events: Vec<EventKind> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub version: String,
    pub id: u64,
    pub request: Request,
}

impl RequestFrame {
    pub fn new(id: u64, request: Request) -> Self {
        Self {
            version: PROTOCOL_VERSION.into(),
            id,
            request,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Event {
    WorkspaceChanged {
        workspace: u8,
    },
    WindowFocused {
        window_id: String,
    },
    WindowOpened {
        window_id: String,
        title: String,
        workspace: u8,
    },
    WindowClosed {
        window_id: String,
    },
    ConfigReloaded,
    /// A window asks for attention that it may not take by itself.
    WindowUrgent {
        window_id: String,
    },
    /// An output was connected, disconnected, or has a new size.
    OutputsChanged,
    LockChanged {
        locked: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Reply {
    Ok,
    Data(serde_json::Value),
    Event(Event),
    Error { code: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseFrame {
    pub version: String,
    pub id: u64,
    pub reply: Reply,
}

impl ResponseFrame {
    pub fn ok(id: u64) -> Self {
        Self {
            version: PROTOCOL_VERSION.into(),
            id,
            reply: Reply::Ok,
        }
    }

    pub fn data(id: u64, value: serde_json::Value) -> Self {
        Self {
            version: PROTOCOL_VERSION.into(),
            id,
            reply: Reply::Data(value),
        }
    }

    pub fn error(id: u64, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            version: PROTOCOL_VERSION.into(),
            id,
            reply: Reply::Error {
                code: code.into(),
                message: message.into(),
            },
        }
    }
}

#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    Json(serde_json::Error),
    TooLarge,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "IPC I/O error: {e}"),
            Self::Json(e) => write!(f, "invalid IPC JSON frame: {e}"),
            Self::TooLarge => write!(f, "IPC frame exceeds {MAX_FRAME_BYTES} bytes"),
        }
    }
}

impl std::error::Error for FrameError {}
impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<serde_json::Error> for FrameError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

/// Write one compact JSON object followed by a newline.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), FrameError> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge);
    }
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

/// Read one JSON-lines frame. Returns `Ok(None)` on clean EOF between frames.
pub fn read_frame<R: BufRead, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<Option<T>, FrameError> {
    let mut bytes = Vec::new();
    let mut saw_input = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let content_len = newline.unwrap_or(available.len());
        if bytes.len() + content_len > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge);
        }
        bytes.extend_from_slice(&available[..content_len]);
        let consumed = content_len + usize::from(newline.is_some());
        saw_input = true;
        reader.consume(consumed);
        if newline.is_some() {
            break;
        }
    }
    if !saw_input {
        return Ok(None);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn socket_path_prefers_moss_socket_then_xdg_then_caller_uid() {
        assert_eq!(
            socket_path_from(Some("/tmp/x.sock".into()), Some("/run/user/5".into()), 7),
            PathBuf::from("/tmp/x.sock")
        );
        assert_eq!(
            socket_path_from(None, Some("/run/user/5".into()), 7),
            PathBuf::from("/run/user/5/moss.sock")
        );
        // Used to be /run/user/1000/moss.sock regardless of the caller.
        assert_eq!(
            socket_path_from(None, None, 1001),
            PathBuf::from("/run/user/1001/moss.sock")
        );
        // Empty variables are ignored instead of producing a relative path.
        assert_eq!(
            socket_path_from(Some("".into()), Some("".into()), 42),
            PathBuf::from("/run/user/42/moss.sock")
        );
    }

    #[test]
    fn request_round_trip_uses_versioned_json_lines() {
        let frame = RequestFrame::new(
            42,
            Request::Command(Command::SetGaps {
                inner: 6,
                outer: 12,
            }),
        );
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &frame).unwrap();
        assert!(bytes.ends_with(b"\n"));
        let decoded: RequestFrame = read_frame(&mut Cursor::new(bytes)).unwrap().unwrap();
        assert_eq!(decoded, frame);
    }

    #[test]
    fn serializes_queries_and_subscription_contract() {
        let q = RequestFrame::new(1, Request::Query(Query::GetVersion));
        assert_eq!(
            serde_json::to_string(&q).unwrap(),
            r#"{"version":"0.1.0","id":1,"request":{"kind":"query","data":"get_version"}}"#
        );
        let sub = RequestFrame::new(
            2,
            Request::Subscribe {
                events: vec![EventKind::WindowOpened],
            },
        );
        assert!(serde_json::to_string(&sub)
            .unwrap()
            .contains("window_opened"));
        let privacy = RequestFrame::new(3, Request::Query(Query::GetPrivacyStatus));
        assert!(serde_json::to_string(&privacy)
            .unwrap()
            .contains("get_privacy_status"));
    }

    #[test]
    fn privacy_status_deserializes_older_three_field_responses() {
        let status: PrivacyStatus =
            serde_json::from_str(r#"{"network":"online","proxy":"up","kill_switch":"off"}"#)
                .unwrap();
        assert_eq!(status.network, "online");
        assert_eq!(status.tor, "unknown");
        assert_eq!(status.mesh, "unknown");
        assert_eq!(status.radio, "unknown");
    }

    #[test]
    fn reports_invalid_json_and_oversized_frames() {
        let mut invalid = Cursor::new(b"{bad}\n".to_vec());
        assert!(matches!(
            read_frame::<_, RequestFrame>(&mut invalid),
            Err(FrameError::Json(_))
        ));
        let huge = vec![b'a'; MAX_FRAME_BYTES + 1];
        let mut oversized = Cursor::new(huge);
        assert!(matches!(
            read_frame::<_, RequestFrame>(&mut oversized),
            Err(FrameError::TooLarge)
        ));
    }

    #[test]
    fn accepts_crlf_and_detects_clean_eof() {
        let mut reader = Cursor::new(b"{\"version\":\"0.1.0\",\"id\":1,\"request\":{\"kind\":\"query\",\"data\":\"get_version\"}}\r\n".to_vec());
        let frame: RequestFrame = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(frame.id, 1);
        assert!(read_frame::<_, RequestFrame>(&mut reader)
            .unwrap()
            .is_none());
    }
}
