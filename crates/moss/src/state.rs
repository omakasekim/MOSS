use crate::config::Config;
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
    /// Space along the output's edges that bars have reserved.
    pub reserved: Reserved,
    /// Programs behind the terminal and launcher keybindings.
    pub terminal: String,
    pub launcher: String,
    close_requests: Vec<String>,
    next_id: u64,
}

/// Largest gap in pixels. Beyond this no window would be visible on any real output.
pub const MAX_GAP: u32 = 1000;

/// Space taken from each edge of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Reserved {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

/// What a layer-shell client asked for: a size (0 means as large as possible), the edges it
/// is attached to, its distance from them, and the depth of the strip it reserves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayerRequest {
    pub width: u32,
    pub height: u32,
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
    pub margin_top: i32,
    pub margin_bottom: i32,
    pub margin_left: i32,
    pub margin_right: i32,
    pub exclusive: u32,
}

impl LayerRequest {
    /// Where the surface goes on `output`.
    pub fn place(&self, output: Rect) -> Rect {
        let axis = |start: i32, total: u32, size: u32, near: bool, far: bool, m0: i32, m1: i32| {
            let (m0, m1) = (i64::from(m0), i64::from(m1));
            let total = i64::from(total);
            let length = match i64::from(size) {
                0 => total - if near { m0 } else { 0 } - if far { m1 } else { 0 },
                size => size,
            }
            .clamp(1, total.max(1));
            let offset = match (near, far) {
                (true, false) => m0,
                (false, true) => total - length - m1,
                _ => (total - length) / 2,
            };
            let position = (i64::from(start) + offset).clamp(i32::MIN.into(), i32::MAX.into());
            (position as i32, length as u32)
        };
        let (x, width) = axis(
            output.x,
            output.width,
            self.width,
            self.left,
            self.right,
            self.margin_left,
            self.margin_right,
        );
        let (y, height) = axis(
            output.y,
            output.height,
            self.height,
            self.top,
            self.bottom,
            self.margin_top,
            self.margin_bottom,
        );
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// Adds the strip this surface reserves. It only has one if it is attached to a single
    /// edge, or to an edge and both edges next to it.
    pub fn reserve(&self, reserved: &mut Reserved) {
        if self.exclusive == 0 {
            return;
        }
        let depth = |margin: i32| self.exclusive.saturating_add_signed(margin);
        match (self.top, self.bottom, self.left, self.right) {
            (true, false, left, right) if left == right => {
                reserved.top = reserved.top.saturating_add(depth(self.margin_top));
            }
            (false, true, left, right) if left == right => {
                reserved.bottom = reserved.bottom.saturating_add(depth(self.margin_bottom));
            }
            (top, bottom, true, false) if top == bottom => {
                reserved.left = reserved.left.saturating_add(depth(self.margin_left));
            }
            (top, bottom, false, true) if top == bottom => {
                reserved.right = reserved.right.saturating_add(depth(self.margin_right));
            }
            _ => {}
        }
    }
}

/// The layout with this name in the configuration file.
pub fn layout_by_name(name: &str) -> Option<Layout> {
    match name.to_ascii_lowercase().as_str() {
        "bsp" => Some(Layout::Bsp),
        "master-stack" | "master_stack" => Some(Layout::MasterStack),
        "floating" => Some(Layout::Floating),
        "monocle" => Some(Layout::Monocle),
        _ => None,
    }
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
impl Workspace {
    /// Removes a window. The focus stays where it is, unless it was on that window: then it
    /// goes to the one that takes its place.
    fn take(&mut self, index: usize) -> Window {
        let window = self.windows.remove(index);
        self.focused = match self.focused {
            _ if self.windows.is_empty() => None,
            Some(focused) if focused > index => Some(focused - 1),
            Some(focused) => Some(focused.min(self.windows.len() - 1)),
            None => None,
        };
        window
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
            reserved: Reserved::default(),
            terminal: String::new(),
            launcher: String::new(),
            close_requests: Vec::new(),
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
        let mut state = Self {
            inner_gap: inner_gap.min(MAX_GAP),
            outer_gap: outer_gap.min(MAX_GAP),
            ..Self::default()
        };
        let layout = layout_by_name(layout).unwrap_or(Layout::Bsp);
        for workspace in state.workspaces.values_mut() {
            workspace.layout = layout.clone();
        }
        state
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn from_config(config: &Config) -> Self {
        let general = &config.general;
        let mut state = Self::from_settings(&general.layout, general.inner_gap, general.outer_gap);
        state.terminal = general.terminal.clone();
        state.launcher = general.launcher.clone();
        state
    }

    /// Takes over the settings that can change while windows are open.
    pub fn reconfigure(&mut self, config: &Config) -> Vec<Event> {
        let fresh = Self::from_config(config);
        self.inner_gap = fresh.inner_gap;
        self.outer_gap = fresh.outer_gap;
        self.terminal = fresh.terminal;
        self.launcher = fresh.launcher;
        for (id, workspace) in fresh.workspaces {
            if let Some(current) = self.workspaces.get_mut(&id) {
                current.layout = workspace.layout;
            }
        }
        self.retile();
        vec![Event::ConfigReloaded]
    }

    /// Windows whose clients should be asked to close, each reported once.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn take_close_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.close_requests)
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn set_title(&mut self, id: &str, title: &str) {
        let windows = self.workspaces.values_mut().flat_map(|ws| &mut ws.windows);
        if let Some(window) = windows.into_iter().find(|window| window.id == id) {
            // Bounded, so that a list of all windows always fits in one reply.
            window.title = title.chars().take(MAX_TITLE_CHARS).collect();
        }
    }

    /// The visible windows from front to back: the focused one, floating ones, the others.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn front_to_back(&self) -> Vec<&Window> {
        let workspace = &self.workspaces[&self.active_workspace];
        let mut windows: Vec<(usize, &Window)> = workspace.windows.iter().enumerate().collect();
        windows.sort_by_key(|(i, window)| (Some(*i) != workspace.focused, !window.floating));
        windows.into_iter().map(|(_, window)| window).collect()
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

    /// Forgets a window whose client has closed it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn remove_window(&mut self, id: &str) -> Vec<Event> {
        let previous_focus = self.focused_window().map(|window| window.id.clone());
        let mut events = Vec::new();
        for workspace in self.workspaces.values_mut() {
            if let Some(index) = workspace.windows.iter().position(|window| window.id == id) {
                workspace.take(index);
                events.push(Event::WindowClosed {
                    window_id: id.to_owned(),
                });
            }
        }
        self.close_requests.retain(|request| request != id);
        self.retile();
        self.push_focus_event(previous_focus, &mut events);
        events
    }

    fn push_focus_event(&self, previous: Option<String>, events: &mut Vec<Event>) {
        let current = self.focused_window().map(|window| window.id.clone());
        if current != previous {
            if let Some(window_id) = current {
                events.push(Event::WindowFocused { window_id });
            }
        }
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
                    let window = source.take(index);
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
            Command::SetGaps { inner, outer } if *inner.max(outer) > MAX_GAP => {
                return Err(format!("gaps must be at most {MAX_GAP} pixels"));
            }
            Command::SetGaps { inner, outer } => {
                self.inner_gap = *inner;
                self.outer_gap = *outer;
            }
            Command::SetLayout(layout) => self.active_mut().unwrap().layout = layout.clone(),
            Command::KillActive => {
                // The window goes, and the event is sent, when its client has closed it. A
                // client may ask about unsaved work first, or refuse.
                if let Some(id) = previous_focus.clone() {
                    self.close_requests.push(id);
                }
            }
            Command::Quit => self.quit_requested = true,
            Command::Spawn(_) | Command::ReloadConfig => {}
        }
        self.retile();
        self.push_focus_event(previous_focus, &mut events);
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
        let area = inset(self.usable_area(), self.outer_gap);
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

    /// The output without the strips that bars have reserved.
    fn usable_area(&self) -> Rect {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.output;
        let left = self.reserved.left.min(width);
        let top = self.reserved.top.min(height);
        Rect {
            x: x.saturating_add_unsigned(left),
            y: y.saturating_add_unsigned(top),
            width: (width - left).saturating_sub(self.reserved.right),
            height: (height - top).saturating_sub(self.reserved.bottom),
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
        if matches!(ws.layout, Layout::Monocle | Layout::Floating) {
            // The windows lie on top of each other, so there is no direction to go by.
            let count = ws.windows.len();
            ws.focused = Some(match direction {
                Direction::Left | Direction::Up => (current + count - 1) % count,
                Direction::Right | Direction::Down => (current + 1) % count,
            });
            return;
        }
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

const MAX_TITLE_CHARS: usize = 256;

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
                // The gap belongs between the windows, not around the stack, which would
                // put its outer edges out of line with the master window.
                let above = if i > 0 { gap / 2 } else { 0 };
                let below = if i + 1 < stack_count { gap / 2 } else { 0 };
                rects.push(Rect {
                    x: right_x,
                    y: area.y + yoff as i32 + above as i32,
                    width: stack_width,
                    height: height.saturating_sub(above + below),
                });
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

fn split_bsp(area: Rect, count: usize, gap: u32, horizontal: bool, out: &mut Vec<Rect>) {
    if count == 1 {
        out.push(area);
        return;
    }
    let first_count = count.div_ceil(2);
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

    fn ids(state: &CompositorState, workspace: u8) -> Vec<String> {
        let windows = &state.workspaces[&workspace].windows;
        windows.iter().map(|window| window.id.clone()).collect()
    }

    #[test]
    fn closing_waits_for_the_client() {
        // The window used to vanish from the layout while its program kept running unseen.
        let mut state = CompositorState::default();
        let id = state.add_window("editor");
        assert_eq!(state.apply(&Command::KillActive).unwrap(), []);
        assert_eq!(ids(&state, 1), std::slice::from_ref(&id));
        assert_eq!(state.take_close_requests(), std::slice::from_ref(&id));
        assert!(state.take_close_requests().is_empty());
        assert_eq!(
            state.remove_window(&id),
            [Event::WindowClosed { window_id: id }]
        );
        assert!(ids(&state, 1).is_empty());
    }

    #[test]
    fn a_window_closing_in_the_background_does_not_move_the_focus() {
        let mut state = CompositorState::default();
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|title| state.add_window(title));
        state
            .apply(&Command::FocusDirection(Direction::Left))
            .unwrap();
        state.workspaces.get_mut(&1).unwrap().focused = Some(1);
        assert_eq!(state.remove_window(&d).len(), 1);
        assert_eq!(state.focused_window().unwrap().id, b);
        assert_eq!(state.remove_window(&a).len(), 1);
        assert_eq!(state.focused_window().unwrap().id, b);
        // Closing the focused window hands the focus on, and says so.
        assert_eq!(
            state.remove_window(&b),
            [
                Event::WindowClosed { window_id: b },
                Event::WindowFocused {
                    window_id: c.clone()
                }
            ]
        );
        state.remove_window(&c);
        assert!(state.focused_window().is_none());
        assert_eq!(state.remove_window("no such window"), []);
    }

    #[test]
    fn stacked_windows_can_all_be_reached_and_the_focused_one_is_in_front() {
        for layout in [Layout::Monocle, Layout::Floating] {
            let mut state = CompositorState::default();
            state.apply(&Command::SetLayout(layout)).unwrap();
            for title in ["a", "b", "c"] {
                state.add_window(title);
            }
            let mut seen = Vec::new();
            for direction in [Direction::Right, Direction::Right, Direction::Up] {
                state.apply(&Command::FocusDirection(direction)).unwrap();
                let front = state.front_to_back()[0];
                assert_eq!(front.id, state.focused_window().unwrap().id);
                seen.push(front.title.clone());
            }
            assert_eq!(seen, ["a", "b", "a"]);
        }
        let mut state = CompositorState::default();
        state.add_window("floats");
        state.apply(&Command::ToggleFloating).unwrap();
        state.add_window("tiled");
        state.add_window("focused");
        let order: Vec<_> = state.front_to_back().iter().map(|w| &w.title).collect();
        assert_eq!(order, ["focused", "floats", "tiled"]);
    }

    #[test]
    fn absurd_gaps_are_refused_and_never_overflow() {
        let mut state = CompositorState::default();
        state.output.x = 100;
        state.add_window("one");
        state.add_window("two");
        for gap in [MAX_GAP + 1, i32::MAX as u32, u32::MAX] {
            let (inner, outer) = (5, gap);
            assert!(state.apply(&Command::SetGaps { inner, outer }).is_err());
            assert!(state
                .apply(&Command::SetGaps {
                    inner: gap,
                    outer: 5
                })
                .is_err());
            CompositorState::from_settings("bsp", gap, gap).retile();
        }
        assert_eq!((state.inner_gap, state.outer_gap), (5, 10));
    }

    #[test]
    fn tiled_windows_stay_apart_and_inside_the_area() {
        let area = Rect {
            x: 10,
            y: 30,
            width: 1900,
            height: 1000,
        };
        for layout in [Layout::Bsp, Layout::MasterStack] {
            for count in 1..=12 {
                for gap in [0, 1, 5, 8, 20] {
                    let rects = layout_rects(area, count, &layout, gap);
                    assert_eq!(rects.len(), count);
                    let right = |r: &Rect| r.x + r.width as i32;
                    let bottom = |r: &Rect| r.y + r.height as i32;
                    // Together the windows reach every edge of the area.
                    assert_eq!(rects.iter().map(|r| r.x).min(), Some(area.x));
                    assert_eq!(rects.iter().map(|r| r.y).min(), Some(area.y));
                    assert_eq!(rects.iter().map(right).max(), Some(right(&area)));
                    assert_eq!(rects.iter().map(bottom).max(), Some(bottom(&area)));
                    for (i, a) in rects.iter().enumerate() {
                        for b in &rects[i + 1..] {
                            let dx = (b.x - right(a)).max(a.x - right(b));
                            let dy = (b.y - bottom(a)).max(a.y - bottom(b));
                            let apart = dx.max(dy);
                            assert!(apart >= gap as i32 / 2 * 2, "{layout:?} {count} {gap}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_top_bar_gets_its_strip_and_the_windows_get_the_rest() {
        let mut state = CompositorState::default();
        let bar = LayerRequest {
            height: 28,
            top: true,
            left: true,
            right: true,
            exclusive: 28,
            ..LayerRequest::default()
        };
        // It used to be given the whole output, and covered every window.
        assert_eq!(
            bar.place(state.output),
            Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 28
            }
        );
        bar.reserve(&mut state.reserved);
        state.outer_gap = 0;
        state.add_window("one");
        assert_eq!(
            state.workspaces[&1].windows[0].rect,
            Rect {
                x: 0,
                y: 28,
                width: 1280,
                height: 692
            }
        );
    }

    #[test]
    fn layer_surfaces_follow_their_anchors_and_margins() {
        let output = Rect {
            x: 0,
            y: 0,
            width: 1000,
            height: 500,
        };
        let place = |request: LayerRequest| {
            let r = request.place(output);
            (r.x, r.y, r.width, r.height)
        };
        let centered = LayerRequest {
            width: 200,
            height: 100,
            ..LayerRequest::default()
        };
        assert_eq!(place(centered), (400, 200, 200, 100));
        let corner = LayerRequest {
            bottom: true,
            right: true,
            margin_bottom: 5,
            margin_right: 10,
            exclusive: 50,
            ..centered
        };
        assert_eq!(place(corner), (790, 395, 200, 100));
        let mut reserved = Reserved::default();
        corner.reserve(&mut reserved);
        assert_eq!(reserved, Reserved::default(), "a corner reserves nothing");
        let hostile = LayerRequest {
            width: u32::MAX,
            margin_left: i32::MIN,
            margin_right: i32::MIN,
            left: true,
            exclusive: u32::MAX,
            ..LayerRequest::default()
        };
        assert_eq!(hostile.place(output).width, 1000);
        hostile.reserve(&mut reserved);
        let mut state = CompositorState {
            reserved: Reserved {
                top: u32::MAX,
                bottom: u32::MAX,
                left: u32::MAX,
                right: u32::MAX,
            },
            ..CompositorState::default()
        };
        state.add_window("squeezed");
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
