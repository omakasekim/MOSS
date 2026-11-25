use moss_ipc::{Command, Direction, Event, EventKind, Layout, Query};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Read;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
#[cfg(not(target_os = "linux"))]
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct Window {
    pub id: String,
    pub title: String,
    pub floating: bool,
    pub rect: Rect,
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub windows: Vec<Window>,
    pub focused: Option<usize>,
    pub layout: Layout,
}

#[derive(Debug)]
pub struct CompositorState {
    pub workspaces: BTreeMap<u8, Workspace>,
    pub quit_requested: bool,
    subscribers: Vec<Subscriber>,
    pub active_workspace: u8,
    pub inner_gap: u32,
    pub outer_gap: u32,
    pub output: Rect,
    next_id: u64,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            windows: Vec::new(),
            focused: None,
            layout: Layout::Bsp,
        }
    }
}
impl Default for CompositorState {
    fn default() -> Self {
        let workspaces = (1..=9).map(|id| (id, Workspace::default())).collect();
        Self {
            workspaces,
            quit_requested: false,
            subscribers: Vec::new(),
            active_workspace: 1,
            inner_gap: 5,
            outer_gap: 10,
            output: Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            next_id: 1,
        }
    }
}

#[derive(Debug)]
struct Subscriber {
    stream: UnixStream,
    request_id: u64,
    events: Vec<EventKind>,
}

impl CompositorState {
    pub fn from_settings(layout: &str, inner_gap: u32, outer_gap: u32) -> Self {
        let mut state = Self::default();
        state.inner_gap = inner_gap;
        state.outer_gap = outer_gap;
        let layout = match layout.to_ascii_lowercase().as_str() {
            "master-stack" | "master_stack" => Layout::MasterStack,
            "floating" => Layout::Floating,
            "monocle" => Layout::Monocle,
            _ => Layout::Bsp,
        };
        for workspace in state.workspaces.values_mut() {
            workspace.layout = layout.clone();
        }
        state
    }

    pub fn add_window(&mut self, title: impl Into<String>) -> String {
        let id = self.next_id.to_string();
        self.next_id += 1;
        let ws = self
            .workspaces
            .get_mut(&self.active_workspace)
            .expect("workspaces 1..9 exist");
        ws.windows.push(Window {
            id: id.clone(),
            title: title.into(),
            floating: false,
            rect: Rect::default(),
        });
        ws.focused = Some(ws.windows.len() - 1);
        self.retile();
        id
    }

    pub fn remove_window(&mut self, id: &str) -> Option<Event> {
        for workspace in self.workspaces.values_mut() {
            if let Some(index) = workspace.windows.iter().position(|window| window.id == id) {
                workspace.windows.remove(index);
                workspace.focused = workspace.windows.len().checked_sub(1);
                self.retile();
                return Some(Event::WindowClosed {
                    window_id: id.to_owned(),
                });
            }
        }
        None
    }

    pub fn focused_window(&self) -> Option<&Window> {
        let ws = self.workspaces.get(&self.active_workspace)?;
        ws.windows.get(ws.focused?)
    }

    pub fn apply(&mut self, command: &Command) -> Result<Vec<Event>, String> {
        let previous_focus = self.focused_window().map(|window| window.id.clone());
        let mut events = Vec::new();
        match command {
            Command::FocusDirection(direction) => self.focus_direction(direction.clone()),
            Command::MoveWindow(direction) => self.move_focused(direction.clone()),
            Command::SwitchWorkspace(id) if (1..=9).contains(id) => {
                self.active_workspace = *id;
                events.push(Event::WorkspaceChanged { workspace: *id });
            }
            Command::SwitchWorkspace(_) => return Err("workspace must be in 1..=9".into()),
            Command::MoveToWorkspace(id) if (1..=9).contains(id) => {
                let source = self.workspaces.get_mut(&self.active_workspace).unwrap();
                if let Some(index) = source.focused {
                    let window = source.windows.remove(index);
                    source.focused = source.windows.len().checked_sub(1);
                    let target = self.workspaces.get_mut(id).unwrap();
                    target.windows.push(window);
                    target.focused = Some(target.windows.len() - 1);
                }
            }
            Command::MoveToWorkspace(_) => return Err("workspace must be in 1..=9".into()),
            Command::ToggleFloating => {
                if let Some(window) = self
                    .active_mut()
                    .and_then(|ws| ws.windows.get_mut(ws.focused?))
                {
                    window.floating = !window.floating;
                }
            }
            Command::SetGaps { inner, outer } => {
                self.inner_gap = *inner;
                self.outer_gap = *outer;
            }
            Command::SetLayout(layout) => self.active_mut().unwrap().layout = layout.clone(),
            Command::KillActive => {
                let ws = self.active_mut().unwrap();
                if let Some(index) = ws.focused {
                    let window = ws.windows.remove(index);
                    events.push(Event::WindowClosed {
                        window_id: window.id,
                    });
                    ws.focused = ws.windows.len().checked_sub(1);
                }
            }
            Command::Quit => self.quit_requested = true,
            Command::Spawn(_) | Command::ReloadConfig => {}
        }
        self.retile();
        let new_focus = self.focused_window().map(|window| window.id.clone());
        if new_focus != previous_focus {
            if let Some(window_id) = new_focus {
                events.push(Event::WindowFocused { window_id });
            }
        }
        Ok(events)
    }

    pub fn add_subscriber(&mut self, stream: UnixStream, request_id: u64, events: Vec<EventKind>) {
        self.subscribers.push(Subscriber {
            stream,
            request_id,
            events,
        });
    }

    pub fn publish(&mut self, events: &[Event]) {
        self.subscribers.retain_mut(|subscriber| {
            for event in events {
                if subscriber
                    .events
                    .iter()
                    .any(|kind| event_matches(kind, event))
                {
                    let frame = moss_ipc::ResponseFrame {
                        version: moss_ipc::PROTOCOL_VERSION.into(),
                        id: subscriber.request_id,
                        reply: moss_ipc::Reply::Event(event.clone()),
                    };
                    if moss_ipc::write_frame(&mut subscriber.stream, &frame).is_err() {
                        return false;
                    }
                }
            }
            true
        });
    }

    pub fn query(&self, query: &Query) -> serde_json::Value {
        match query {
            Query::GetVersion => serde_json::json!({"protocol": moss_ipc::PROTOCOL_VERSION, "compositor": env!("CARGO_PKG_VERSION")}),
            Query::GetWorkspaces => serde_json::json!(self.workspaces.iter().map(|(id, ws)| serde_json::json!({"id": id, "windows": ws.windows.len(), "active": *id == self.active_workspace})).collect::<Vec<_>>()),
            Query::GetWindows => serde_json::json!(self.workspaces.iter().flat_map(|(workspace, ws)| ws.windows.iter().map(move |w| serde_json::json!({"id": w.id, "title": w.title, "workspace": workspace, "floating": w.floating, "focused": ws.focused.and_then(|i| ws.windows.get(i)).map(|f| f.id == w.id).unwrap_or(false)}))).collect::<Vec<_>>()),
            Query::GetActiveWindow => serde_json::to_value(self.focused_window().map(|w| serde_json::json!({"id": w.id, "title": w.title}))).unwrap_or(serde_json::Value::Null),
            Query::GetOutputs => serde_json::json!([{"name":"default","x":self.output.x,"y":self.output.y,"width":self.output.width,"height":self.output.height}]),
            Query::GetPrivacyStatus => serde_json::to_value(read_privacy_status()).unwrap_or_else(|_| serde_json::json!({"network":"unknown","proxy":"unknown","tor":"unknown","mesh":"unknown","radio":"unknown","kill_switch":"unknown"})),
        }
    }

    pub fn retile(&mut self) {
        let area = inset(self.output, self.outer_gap);
        for ws in self.workspaces.values_mut() {
            let tiled = ws.windows.iter().filter(|w| !w.floating).count();
            let rects = layout_rects(area, tiled, &ws.layout, self.inner_gap);
            let mut next = rects.into_iter();
            for window in ws.windows.iter_mut().filter(|w| !w.floating) {
                if let Some(rect) = next.next() {
                    window.rect = rect;
                }
            }
        }
    }

    fn active_mut(&mut self) -> Option<&mut Workspace> {
        self.workspaces.get_mut(&self.active_workspace)
    }
    fn focus_direction(&mut self, direction: Direction) {
        let Some(ws) = self.active_mut() else {
            return;
        };
        if ws.windows.len() < 2 {
            return;
        }
        let current = ws.focused.unwrap_or(0);
        let current_rect = ws.windows[current].rect;
        let (cx, cy) = center(current_rect);
        let candidate = ws
            .windows
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != current)
            .filter_map(|(i, w)| {
                let (x, y) = center(w.rect);
                let is_direction = match direction {
                    Direction::Left => x < cx,
                    Direction::Right => x > cx,
                    Direction::Up => y < cy,
                    Direction::Down => y > cy,
                };
                is_direction.then_some((i, (x - cx).abs() + (y - cy).abs()))
            })
            .min_by_key(|(_, distance)| *distance)
            .map(|(i, _)| i);
        if let Some(index) = candidate {
            ws.focused = Some(index);
        }
    }
    fn move_focused(&mut self, direction: Direction) {
        let Some(ws) = self.active_mut() else {
            return;
        };
        if ws.windows.len() < 2 {
            return;
        }
        let i = ws.focused.unwrap_or(0);
        let j = match direction {
            Direction::Left | Direction::Up => i.saturating_sub(1),
            Direction::Right | Direction::Down => (i + 1).min(ws.windows.len() - 1),
        };
        ws.windows.swap(i, j);
        ws.focused = Some(j);
    }
}

const PRIVACY_STATUS_MAX_BYTES: u64 = 512;

fn read_privacy_status() -> moss_ipc::PrivacyStatus {
    let path = std::env::var_os("MOSS_PRIVACY_STATUS_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/run/moss/privacy-status".into());
    let mut status = read_privacy_status_file(&path);
    for (env_name, field) in [
        ("MOSS_NETWORK_STATUS_FILE", "network"),
        ("MOSS_KILL_SWITCH_STATUS_FILE", "kill_switch"),
    ] {
        if let Some(provider_path) = std::env::var_os(env_name) {
            let provider = read_privacy_status_file(&std::path::PathBuf::from(provider_path));
            match field {
                "network" => status.network = provider.network,
                "kill_switch" => status.kill_switch = provider.kill_switch,
                _ => unreachable!("the provider field table is fixed"),
            }
        }
    }

    let providers = [
        ("MOSS_PROXY_STATUS_FILE", moss_ipc::StatusProvider::Proxy),
        ("MOSS_TOR_STATUS_FILE", moss_ipc::StatusProvider::Tor),
        ("MOSS_MESH_STATUS_FILE", moss_ipc::StatusProvider::Mesh),
        ("MOSS_RADIO_STATUS_FILE", moss_ipc::StatusProvider::Radio),
        (
            "MOSS_YGGDRASIL_STATUS_FILE",
            moss_ipc::StatusProvider::Yggdrasil,
        ),
        ("MOSS_CJDNS_STATUS_FILE", moss_ipc::StatusProvider::Cjdns),
        ("MOSS_BIRD2_STATUS_FILE", moss_ipc::StatusProvider::Bird2),
        (
            "MOSS_WIREGUARD_STATUS_FILE",
            moss_ipc::StatusProvider::Wireguard,
        ),
        (
            "MOSS_NETSUKUKU_STATUS_FILE",
            moss_ipc::StatusProvider::Netsukuku,
        ),
        ("MOSS_RNSD_STATUS_FILE", moss_ipc::StatusProvider::Rnsd),
        ("MOSS_RNODE_STATUS_FILE", moss_ipc::StatusProvider::Rnode),
    ];
    let mut mesh_states = Vec::new();
    let mut radio_states = Vec::new();
    for (env_name, expected_provider) in providers {
        let Some(path) = std::env::var_os(env_name) else {
            continue;
        };
        let state = read_provider_status_file(&std::path::PathBuf::from(path), expected_provider);
        match expected_provider.summary_field() {
            "proxy" => status.proxy = state.as_str().into(),
            "tor" => status.tor = state.as_str().into(),
            "mesh" => mesh_states.push(state),
            "radio" => radio_states.push(state),
            _ => unreachable!("all provider groups are fixed"),
        }
    }
    if !mesh_states.is_empty() {
        status.mesh = summarize_provider_states(&mesh_states).as_str().into();
    }
    if !radio_states.is_empty() {
        status.radio = summarize_provider_states(&radio_states).as_str().into();
    }
    status
}

fn read_privacy_status_file(path: &std::path::Path) -> moss_ipc::PrivacyStatus {
    read_trusted_status_file(path)
        .map(|bytes| parse_privacy_status_bytes(&bytes))
        .unwrap_or_default()
}

fn read_provider_status_file(
    path: &std::path::Path,
    expected_provider: moss_ipc::StatusProvider,
) -> moss_ipc::ProviderHealth {
    let Some(bytes) = read_trusted_status_file(path) else {
        return moss_ipc::ProviderHealth::Unknown;
    };
    match moss_ipc::parse_provider_status_feed(&bytes) {
        Ok(feed) if feed.provider == expected_provider => feed.status,
        _ => moss_ipc::ProviderHealth::Unknown,
    }
}

fn read_trusted_status_file(path: &std::path::Path) -> Option<Vec<u8>> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.file_type().is_file() || !trusted_privacy_status_file(&metadata) {
        return None;
    }
    let mut bytes = Vec::new();
    if file
        .take(PRIVACY_STATUS_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > PRIVACY_STATUS_MAX_BYTES
    {
        return None;
    }
    Some(bytes)
}

fn parse_privacy_status_bytes(bytes: &[u8]) -> moss_ipc::PrivacyStatus {
    if bytes.len() as u64 > PRIVACY_STATUS_MAX_BYTES {
        return moss_ipc::PrivacyStatus::default();
    }
    if let Ok(feed) = moss_ipc::parse_privacy_status_feed(bytes) {
        return feed.status;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return moss_ipc::PrivacyStatus::default();
    };
    parse_privacy_status(text)
}

#[cfg(target_os = "linux")]
fn trusted_privacy_status_file(metadata: &std::fs::Metadata) -> bool {
    metadata.uid() == 0 && status_file_mode_is_safe(metadata.mode())
}

#[cfg(not(target_os = "linux"))]
fn trusted_privacy_status_file(metadata: &std::fs::Metadata) -> bool {
    status_file_mode_is_safe(metadata.permissions().mode())
}

fn status_file_mode_is_safe(mode: u32) -> bool {
    mode & 0o022 == 0
}

fn summarize_provider_states(states: &[moss_ipc::ProviderHealth]) -> moss_ipc::ProviderHealth {
    if states.contains(&moss_ipc::ProviderHealth::Up) {
        moss_ipc::ProviderHealth::Up
    } else if states.contains(&moss_ipc::ProviderHealth::Down) {
        moss_ipc::ProviderHealth::Down
    } else {
        moss_ipc::ProviderHealth::Unknown
    }
}

fn parse_privacy_status(text: &str) -> moss_ipc::PrivacyStatus {
    let mut status = moss_ipc::PrivacyStatus::default();
    let mut seen = std::collections::BTreeSet::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !seen.insert(key) {
            set_privacy_field(&mut status, key, "unknown");
            continue;
        }
        set_privacy_field(&mut status, key, value);
    }
    status
}

fn set_privacy_field(status: &mut moss_ipc::PrivacyStatus, key: &str, value: &str) {
    match key {
        "network" => {
            status.network = if matches!(value, "online" | "offline" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "proxy" => {
            status.proxy = if matches!(value, "up" | "down" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "tor" => {
            status.tor = if matches!(value, "up" | "down" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "mesh" => {
            status.mesh = if matches!(value, "up" | "down" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "radio" => {
            status.radio = if matches!(value, "up" | "down" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "kill_switch" => {
            status.kill_switch = if matches!(value, "on" | "off" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        _ => {}
    }
}

fn event_matches(kind: &EventKind, event: &Event) -> bool {
    matches!(
        (kind, event),
        (
            &EventKind::WorkspaceChanged,
            &Event::WorkspaceChanged { .. }
        ) | (&EventKind::WindowFocused, &Event::WindowFocused { .. })
            | (&EventKind::WindowOpened, &Event::WindowOpened { .. })
            | (&EventKind::WindowClosed, &Event::WindowClosed { .. })
            | (&EventKind::ConfigReloaded, &Event::ConfigReloaded)
    )
}

fn center(r: Rect) -> (i32, i32) {
    (r.x + (r.width / 2) as i32, r.y + (r.height / 2) as i32)
}
fn inset(rect: Rect, amount: u32) -> Rect {
    let twice = amount.saturating_mul(2);
    Rect {
        x: rect.x + amount as i32,
        y: rect.y + amount as i32,
        width: rect.width.saturating_sub(twice),
        height: rect.height.saturating_sub(twice),
    }
}

pub fn layout_rects(area: Rect, count: usize, layout: &Layout, gap: u32) -> Vec<Rect> {
    if count == 0 {
        return Vec::new();
    }
    if count == 1 || matches!(layout, Layout::Monocle | Layout::Floating) {
        return vec![area; count];
    }
    match layout {
        Layout::MasterStack if count > 1 => {
            let master_width = area.width * 3 / 5;
            let left = Rect {
                width: master_width.saturating_sub(gap / 2),
                ..area
            };
            let right_x = area.x + master_width as i32 + (gap / 2) as i32;
            let stack_width = area
                .width
                .saturating_sub(master_width)
                .saturating_sub(gap / 2);
            let stack_count = count - 1;
            let mut rects = vec![left];
            for i in 0..stack_count {
                let h = area.height / stack_count as u32;
                let extra = area.height % stack_count as u32;
                let yoff = i as u32 * h + i.min(extra as usize) as u32;
                let height = h + u32::from(i < extra as usize);
                rects.push(
                    Rect {
                        x: right_x,
                        y: area.y + yoff as i32,
                        width: stack_width,
                        height,
                    }
                    .inset_gap(gap),
                );
            }
            rects
        }
        _ => {
            let mut out = Vec::with_capacity(count);
            split_bsp(area, count, gap, true, &mut out);
            out
        }
    }
}

trait GapRect {
    fn inset_gap(self, gap: u32) -> Self;
}
impl GapRect for Rect {
    fn inset_gap(self, gap: u32) -> Self {
        inset(self, gap / 2)
    }
}

fn split_bsp(area: Rect, count: usize, gap: u32, horizontal: bool, out: &mut Vec<Rect>) {
    if count == 1 {
        out.push(area);
        return;
    }
    let first_count = (count + 1) / 2;
    let second_count = count - first_count;
    if horizontal {
        let half = area.width / 2;
        split_bsp(
            Rect {
                width: half.saturating_sub(gap / 2),
                ..area
            },
            first_count,
            gap,
            !horizontal,
            out,
        );
        split_bsp(
            Rect {
                x: area.x + half as i32 + (gap / 2) as i32,
                width: area.width.saturating_sub(half).saturating_sub(gap / 2),
                ..area
            },
            second_count,
            gap,
            !horizontal,
            out,
        );
    } else {
        let half = area.height / 2;
        split_bsp(
            Rect {
                height: half.saturating_sub(gap / 2),
                ..area
            },
            first_count,
            gap,
            !horizontal,
            out,
        );
        split_bsp(
            Rect {
                y: area.y + half as i32 + (gap / 2) as i32,
                height: area.height.saturating_sub(half).saturating_sub(gap / 2),
                ..area
            },
            second_count,
            gap,
            !horizontal,
            out,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    fn temp_status_path(suffix: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "moss-status-{}-{nonce}-{suffix}",
            std::process::id()
        ))
    }

    #[test]
    fn bsp_and_master_stack_produce_expected_count_and_nonnegative_sizes() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 1000,
            height: 800,
        };
        for layout in [Layout::Bsp, Layout::MasterStack] {
            let result = layout_rects(area, 4, &layout, 8);
            assert_eq!(result.len(), 4);
            assert!(result.iter().all(|r| r.width > 0 && r.height > 0));
        }
    }
    #[test]
    fn config_layout_and_gaps_seed_initial_state() {
        let state = CompositorState::from_settings("master-stack", 7, 14);
        assert_eq!(state.inner_gap, 7);
        assert_eq!(state.outer_gap, 14);
        assert_eq!(state.workspaces[&1].layout, Layout::MasterStack);
    }

    #[test]
    fn privacy_status_parser_only_returns_allowlisted_coarse_values() {
        let status = parse_privacy_status(
            "network=online\nproxy=up\ntor=down\nmesh=up\nradio=down\nkill_switch=on\ndestination=secret.example\nssid=private-net\npeer_key=hidden\n",
        );
        assert_eq!(status.network, "online");
        assert_eq!(status.proxy, "up");
        assert_eq!(status.tor, "down");
        assert_eq!(status.mesh, "up");
        assert_eq!(status.radio, "down");
        assert_eq!(status.kill_switch, "on");
        let encoded = serde_json::to_string(&status).unwrap();
        assert!(!encoded.contains("destination"));
        assert!(!encoded.contains("secret.example"));
        assert!(!encoded.contains("ssid"));
        assert!(!encoded.contains("hidden"));
    }

    #[test]
    fn privacy_status_parser_defaults_bad_and_duplicate_values_to_unknown() {
        let status = parse_privacy_status(
            "network=online\nnetwork=offline\nproxy=connected\nkill_switch=on\nmalformed\n",
        );
        assert_eq!(status.network, "unknown");
        assert_eq!(status.proxy, "unknown");
        assert_eq!(status.kill_switch, "on");
    }

    #[test]
    fn canonical_privacy_feed_is_validated_and_legacy_key_value_stays_supported() {
        let feed = moss_ipc::PrivacyStatusFeed::new(moss_ipc::PrivacyStatus {
            network: "online".into(),
            proxy: "up".into(),
            tor: "down".into(),
            mesh: "unknown".into(),
            radio: "up".into(),
            kill_switch: "on".into(),
        });
        let bytes = moss_ipc::encode_privacy_status_feed(&feed).unwrap();
        assert_eq!(parse_privacy_status_bytes(&bytes), feed.status);
        assert_eq!(
            parse_privacy_status_bytes(b"network=offline\nproxy=down\n"),
            moss_ipc::PrivacyStatus {
                network: "offline".into(),
                proxy: "down".into(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn privacy_status_byte_reader_rejects_invalid_utf8_and_oversized_input() {
        assert_eq!(
            parse_privacy_status_bytes(&[0xff, 0xfe]),
            moss_ipc::PrivacyStatus::default()
        );
        assert_eq!(
            parse_privacy_status_bytes(&vec![b'x'; PRIVACY_STATUS_MAX_BYTES as usize + 1]),
            moss_ipc::PrivacyStatus::default()
        );
    }

    #[test]
    fn privacy_status_file_reader_rejects_symlinks() {
        let target = temp_status_path("target");
        let link = temp_status_path("link");
        std::fs::write(&target, b"network=online\nproxy=up\nkill_switch=on\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            read_privacy_status_file(&link),
            moss_ipc::PrivacyStatus::default()
        );
        std::fs::remove_file(link).unwrap();
        std::fs::remove_file(target).unwrap();
    }

    #[test]
    fn privacy_status_file_reader_rejects_unix_socket_files() {
        let path = temp_status_path("socket");
        let listener = UnixListener::bind(&path).unwrap();
        assert_eq!(
            read_privacy_status_file(&path),
            moss_ipc::PrivacyStatus::default()
        );
        drop(listener);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn provider_file_reader_validates_provider_identity_and_schema() {
        let path = temp_status_path("provider");
        let feed = moss_ipc::ProviderStatusFeed::new(
            moss_ipc::StatusProvider::Yggdrasil,
            moss_ipc::ProviderHealth::Up,
        );
        std::fs::write(&path, moss_ipc::encode_provider_status_feed(&feed).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let actual = read_provider_status_file(&path, moss_ipc::StatusProvider::Yggdrasil);
        let expected = if trusted_privacy_status_file(&metadata) {
            moss_ipc::ProviderHealth::Up
        } else {
            moss_ipc::ProviderHealth::Unknown
        };
        assert_eq!(actual, expected);
        assert_eq!(
            read_provider_status_file(&path, moss_ipc::StatusProvider::Cjdns),
            moss_ipc::ProviderHealth::Unknown
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mesh_and_radio_group_statuses_reduce_provider_health_without_metadata() {
        assert_eq!(
            summarize_provider_states(&[
                moss_ipc::ProviderHealth::Down,
                moss_ipc::ProviderHealth::Up,
            ]),
            moss_ipc::ProviderHealth::Up
        );
        assert_eq!(
            summarize_provider_states(&[
                moss_ipc::ProviderHealth::Down,
                moss_ipc::ProviderHealth::Unknown,
            ]),
            moss_ipc::ProviderHealth::Down
        );
        assert_eq!(
            summarize_provider_states(&[moss_ipc::ProviderHealth::Unknown]),
            moss_ipc::ProviderHealth::Unknown
        );
    }

    #[test]
    fn mode_policy_is_platform_agnostic_and_rejects_group_or_other_writes() {
        assert!(status_file_mode_is_safe(0o600));
        assert!(status_file_mode_is_safe(0o644));
        assert!(!status_file_mode_is_safe(0o664));
        assert!(!status_file_mode_is_safe(0o666));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_trust_policy_uses_actual_file_owner() {
        let path = temp_status_path("owner");
        std::fs::write(&path, b"network=online\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        assert_eq!(trusted_privacy_status_file(&metadata), metadata.uid() == 0);
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn privacy_status_file_reader_rejects_group_or_other_writable_files() {
        let path = temp_status_path("writable");
        std::fs::write(&path, b"network=online\nproxy=up\nkill_switch=on\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(
            read_privacy_status_file(&path),
            moss_ipc::PrivacyStatus::default()
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn privacy_status_file_reader_obeys_trusted_file_policy() {
        let path = temp_status_path("regular");
        std::fs::write(&path, b"network=online\nproxy=up\nkill_switch=on\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let expected = if trusted_privacy_status_file(&metadata) {
            moss_ipc::PrivacyStatus {
                network: "online".into(),
                proxy: "up".into(),
                tor: "unknown".into(),
                mesh: "unknown".into(),
                radio: "unknown".into(),
                kill_switch: "on".into(),
            }
        } else {
            moss_ipc::PrivacyStatus::default()
        };
        assert_eq!(read_privacy_status_file(&path), expected);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn commands_mutate_workspace_state() {
        let mut state = CompositorState::default();
        state.add_window("one");
        state.add_window("two");
        state.apply(&Command::SwitchWorkspace(3)).unwrap();
        state.add_window("three");
        assert_eq!(state.active_workspace, 3);
        state.apply(&Command::MoveToWorkspace(2)).unwrap();
        assert_eq!(state.workspaces[&3].windows.len(), 0);
        assert_eq!(state.workspaces[&2].windows.len(), 1);
    }
}
