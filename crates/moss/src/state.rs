//! The model of the session: outputs, workspaces, and windows, without any Wayland object.

use crate::config::{Config, Rule};
pub use crate::layout::{layout_by_name, Rect, Reserved, MAX_GAP};
use crate::layout::{nearest, Edge, Splits, Tiling};
use crate::privacy::read_privacy_status;
use moss_ipc::{Command, Direction, Event, EventKind, Layout, Query};
use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;

#[derive(Debug, Clone)]
pub struct Window {
    pub id: String,
    pub title: String,
    pub app_id: String,
    /// Whether the window floats in a tiled workspace. In the floating layout, all do.
    pub floating: bool,
    pub fullscreen: bool,
    pub maximized: bool,
    /// Whether it asked for attention while it did not have the focus.
    pub urgent: bool,
    /// Whether screenshots leave it blank.
    pub private: bool,
    /// Where its content goes. Borders lie outside of it.
    pub rect: Rect,
    /// Where it floats, or last did. Nothing until its client has chosen a size.
    pub float: Option<Rect>,
    /// The smallest and largest size its client can use. 0 means no limit.
    pub min_size: (u32, u32),
    pub max_size: (u32, u32),
    /// When it was last focused, which decides what lies in front.
    raised: u64,
}

impl Window {
    /// The size closest to this one that the client can use.
    pub fn allowed_size(&self, width: u32, height: u32) -> (u32, u32) {
        let clamp = |size: u32, min: u32, max: u32| {
            let size = if max > 0 { size.min(max) } else { size };
            size.max(min).clamp(1, MAX_SIDE)
        };
        (
            clamp(width, self.min_size.0, self.max_size.0),
            clamp(height, self.min_size.1, self.max_size.1),
        )
    }
}

/// What is known about a window when it opens.
#[derive(Debug, Clone, Default)]
pub struct NewWindow {
    pub title: String,
    pub app_id: String,
    pub parent: Option<String>,
    /// Whether it is a dialog or has a fixed size, so that tiling would not suit it.
    pub floating: bool,
    pub fullscreen: bool,
    pub min_size: (u32, u32),
    pub max_size: (u32, u32),
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub windows: Vec<Window>,
    pub focused: Option<usize>,
    pub layout: Layout,
    pub splits: Splits,
    /// The name of the output it was last shown on.
    home: Option<String>,
}

/// A screen, as far as the layout is concerned.
#[derive(Debug, Clone)]
pub struct OutputModel {
    pub name: String,
    pub rect: Rect,
    /// Space along the edges that bars have reserved.
    pub reserved: Reserved,
    pub scale: f64,
    /// In thousandths of a hertz.
    pub refresh: i32,
    /// The workspace it shows.
    pub workspace: u8,
    /// False for what is left of the last output after it was unplugged, so that windows
    /// always have somewhere to be.
    pub connected: bool,
}

impl OutputModel {
    pub fn new(name: impl Into<String>, rect: Rect) -> Self {
        Self {
            name: name.into(),
            rect,
            reserved: Reserved::default(),
            scale: 1.0,
            refresh: 60_000,
            workspace: 1,
            connected: true,
        }
    }

    pub fn usable_area(&self) -> Rect {
        self.reserved.remaining(self.rect)
    }
}

#[derive(Debug)]
pub struct CompositorState {
    pub workspaces: BTreeMap<u8, Workspace>,
    pub quit_requested: bool,
    subscribers: Vec<Subscriber>,
    /// Never empty.
    pub outputs: Vec<OutputModel>,
    /// The output whose workspace has the focus.
    pub active_output: usize,
    pub inner_gap: u32,
    pub outer_gap: u32,
    pub border_width: u32,
    /// Programs behind the terminal, launcher, and lock keybindings.
    pub terminal: String,
    pub launcher: String,
    pub lock_command: String,
    pub rules: Vec<Rule>,
    /// The layout that the configuration asks for.
    configured_layout: Layout,
    /// Whether the screen is locked, as subscribers were told.
    pub locked: bool,
    /// What the Wayland side and the backend still have to do.
    pub requests: Vec<Request>,
    next_id: u64,
    clock: u64,
}

/// Something a command asks for that needs more than the model.
#[derive(Debug)]
pub enum Request {
    Close(String),
    ClearClipboard,
    Lock,
    OutputsPower(bool),
    Reload(Box<Config>),
    Screenshot {
        path: Option<String>,
        /// Who waits for the outcome, and the number of their request.
        reply: Option<(UnixStream, u64)>,
    },
}

const MAX_TITLE_CHARS: usize = 256;
/// Longest side of a window, in logical pixels. Renderers cannot draw much larger ones.
pub const MAX_SIDE: u32 = 16_384;
/// How far a floating window moves with each `move` command.
const MOVE_STEP: i32 = 40;
/// Distance between floating windows that would otherwise cover each other exactly.
const CASCADE: i32 = 32;
const WORKSPACES: std::ops::RangeInclusive<u8> = 1..=9;

impl Default for Workspace {
    fn default() -> Self {
        Self {
            windows: Vec::new(),
            focused: None,
            layout: Layout::Bsp,
            splits: Splits::default(),
            home: None,
        }
    }
}

impl Workspace {
    /// Removes a window. The focus stays where it is, unless it was on that window: then it
    /// goes to the one that takes its place, or back to where it was before a floating one.
    fn take(&mut self, index: usize) -> Window {
        let window = self.windows.remove(index);
        self.focused = match self.focused {
            _ if self.windows.is_empty() => None,
            Some(focused) if focused > index => Some(focused - 1),
            Some(focused) if focused == index && self.floats(&window) => self.last_raised(),
            Some(focused) => Some(focused.min(self.windows.len() - 1)),
            None => None,
        };
        window
    }

    fn last_raised(&self) -> Option<usize> {
        (0..self.windows.len()).max_by_key(|i| self.windows[*i].raised)
    }

    pub fn floats(&self, window: &Window) -> bool {
        window.floating || self.layout == Layout::Floating
    }

    fn is_tiled(&self, window: &Window) -> bool {
        !self.floats(window)
    }

    pub fn focused_window(&self) -> Option<&Window> {
        self.windows.get(self.focused?)
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.windows.iter().position(|window| window.id == id)
    }

    /// The windows from front to back: one in fullscreen that has the focus, floating ones by
    /// when they were last used, and the others likewise.
    pub fn front_to_back(&self) -> Vec<&Window> {
        let focused = self.focused_window().map(|window| &window.id);
        let mut windows: Vec<&Window> = self.windows.iter().collect();
        windows.sort_by_key(|window| {
            let has_focus = Some(&window.id) == focused;
            let level = if window.fullscreen && has_focus {
                0
            } else if window.fullscreen {
                3
            } else if self.floats(window) {
                1
            } else {
                2
            };
            (level, !has_focus, std::cmp::Reverse(window.raised))
        });
        windows
    }
}

impl Default for CompositorState {
    fn default() -> Self {
        let output = Rect {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        };
        Self {
            workspaces: WORKSPACES.map(|id| (id, Workspace::default())).collect(),
            quit_requested: false,
            subscribers: Vec::new(),
            outputs: vec![OutputModel::new("default", output)],
            active_output: 0,
            inner_gap: 5,
            outer_gap: 10,
            border_width: 0,
            terminal: String::new(),
            launcher: String::new(),
            lock_command: String::new(),
            rules: Vec::new(),
            configured_layout: Layout::Bsp,
            locked: false,
            requests: Vec::new(),
            next_id: 1,
            clock: 0,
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
        state.configured_layout = layout;
        state
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn from_config(config: &Config) -> Self {
        let general = &config.general;
        let mut state = Self::from_settings(&general.layout, general.inner_gap, general.outer_gap);
        state.border_width = general.border_width.min(MAX_GAP);
        state.terminal = general.terminal.clone();
        state.launcher = general.launcher.clone();
        state.lock_command = general.lock_command.clone();
        state.rules = config.rules.clone();
        state
    }

    /// Takes over the settings that can change while windows are open.
    pub fn reconfigure(&mut self, config: &Config) -> Vec<Event> {
        let fresh = Self::from_config(config);
        self.inner_gap = fresh.inner_gap;
        self.outer_gap = fresh.outer_gap;
        self.border_width = fresh.border_width;
        self.terminal = fresh.terminal;
        self.launcher = fresh.launcher;
        self.lock_command = fresh.lock_command;
        self.rules = fresh.rules;
        // Otherwise the layouts chosen by hand stay.
        if self.configured_layout != fresh.configured_layout {
            for workspace in self.workspaces.values_mut() {
                workspace.layout = fresh.configured_layout.clone();
            }
            self.configured_layout = fresh.configured_layout;
        }
        for window in self.workspaces.values_mut().flat_map(|ws| &mut ws.windows) {
            window.private = is_private(&self.rules, &window.app_id, &window.title);
        }
        self.requests
            .push(Request::Reload(Box::new(config.clone())));
        self.retile();
        vec![Event::ConfigReloaded]
    }

    // --- Outputs -------------------------------------------------------------------------

    pub fn active_workspace(&self) -> u8 {
        self.outputs[self.active_output].workspace
    }

    fn active_mut(&mut self) -> &mut Workspace {
        let id = self.active_workspace();
        self.workspaces
            .get_mut(&id)
            .expect("outputs show workspaces 1 to 9")
    }

    fn active(&self) -> &Workspace {
        &self.workspaces[&self.active_workspace()]
    }

    /// The output that shows this workspace, if any does.
    fn output_showing(&self, workspace: u8) -> Option<usize> {
        self.outputs
            .iter()
            .position(|output| output.workspace == workspace)
    }

    /// The output a workspace belongs to: where it is, or else where it was last seen.
    fn output_of(&self, workspace: u8) -> usize {
        self.output_showing(workspace)
            .or_else(|| {
                let home = self.workspaces[&workspace].home.as_ref()?;
                self.outputs.iter().position(|output| output.name == *home)
            })
            .unwrap_or(self.active_output)
    }

    /// Adds an output. It shows the workspace it showed last, or the first free one.
    pub fn add_output(&mut self, mut output: OutputModel) -> Vec<Event> {
        let previous = self.focus_id();
        if let Some(index) = self.outputs.iter().position(|known| !known.connected) {
            // It takes the place of the one that was unplugged last, and its windows.
            output.workspace = self.outputs[index].workspace;
            self.outputs[index] = output;
        } else {
            let free = |id: &&u8| self.output_showing(**id).is_none();
            let was_here = |id: &&u8| {
                let workspace = &self.workspaces[id];
                workspace.home.as_ref() == Some(&output.name) && !workspace.windows.is_empty()
            };
            let empty = |id: &&u8| self.workspaces[id].windows.is_empty();
            let mut ids = self.workspaces.keys();
            let Some(workspace) = ids
                .clone()
                .filter(free)
                .find(was_here)
                .or_else(|| ids.clone().filter(free).find(empty))
                .or_else(|| ids.find(free))
            else {
                return Vec::new();
            };
            output.workspace = *workspace;
            self.outputs.push(output);
        }
        self.remember_homes();
        self.retile();
        self.finish(previous, vec![Event::OutputsChanged])
    }

    /// Forgets an output. Its workspace can be shown on another one, and comes back with it.
    pub fn remove_output(&mut self, name: &str) -> Vec<Event> {
        let Some(index) = self.outputs.iter().position(|output| output.name == name) else {
            return Vec::new();
        };
        let previous = self.focus_id();
        if self.outputs.len() == 1 {
            self.outputs[0].connected = false;
            return vec![Event::OutputsChanged];
        }
        self.outputs.remove(index);
        if self.active_output >= index {
            self.active_output = self.active_output.saturating_sub(1);
        }
        self.retile();
        self.finish(previous, vec![Event::OutputsChanged])
    }

    /// Updates the place, size, scale, or refresh rate of an output.
    pub fn update_output(&mut self, name: &str, rect: Rect, scale: f64, refresh: i32) -> bool {
        let Some(output) = self.outputs.iter_mut().find(|output| output.name == name) else {
            return false;
        };
        if (output.rect, output.scale, output.refresh) == (rect, scale, refresh) {
            return false;
        }
        (output.rect, output.scale, output.refresh) = (rect, scale, refresh);
        self.retile();
        true
    }

    pub fn set_reserved(&mut self, name: &str, reserved: Reserved) {
        if let Some(output) = self.outputs.iter_mut().find(|output| output.name == name) {
            if output.reserved != reserved {
                output.reserved = reserved;
                self.retile();
            }
        }
    }

    fn remember_homes(&mut self) {
        for output in &self.outputs {
            if let Some(workspace) = self.workspaces.get_mut(&output.workspace) {
                workspace.home = Some(output.name.clone());
            }
        }
    }

    /// The output at this position, or the closest one.
    pub fn output_at(&self, x: f64, y: f64) -> usize {
        let distance = |rect: &Rect| {
            let dx = (f64::from(rect.x) - x)
                .max(x - f64::from(rect.right()))
                .max(0.0);
            let dy = (f64::from(rect.y) - y)
                .max(y - f64::from(rect.bottom()))
                .max(0.0);
            dx.hypot(dy)
        };
        let outputs = self.outputs.iter().enumerate();
        outputs
            .min_by(|(_, a), (_, b)| {
                let inside = |output: &OutputModel| !output.rect.contains(x, y);
                inside(a)
                    .cmp(&inside(b))
                    .then(distance(&a.rect).total_cmp(&distance(&b.rect)))
            })
            .map_or(0, |(index, _)| index)
    }

    /// Gives the focus to the workspace at this position, without changing which window of it
    /// is focused.
    pub fn activate_output_at(&mut self, x: f64, y: f64) -> Vec<Event> {
        let previous = self.focus_id();
        let index = self.output_at(x, y);
        let mut events = Vec::new();
        if index != self.active_output {
            self.active_output = index;
            events.push(Event::WorkspaceChanged {
                workspace: self.active_workspace(),
            });
        }
        self.finish(previous, events)
    }

    fn neighbour_output(&self, direction: &Direction) -> Option<usize> {
        let others = self.outputs.iter().enumerate();
        nearest(
            self.outputs[self.active_output].rect,
            direction,
            others.map(|(index, output)| (index, output.rect)),
        )
    }

    // --- Windows -------------------------------------------------------------------------

    pub fn window(&self, id: &str) -> Option<&Window> {
        let mut windows = self.workspaces.values().flat_map(|ws| &ws.windows);
        windows.find(|window| window.id == id)
    }

    pub fn window_mut(&mut self, id: &str) -> Option<&mut Window> {
        let windows = self.workspaces.values_mut().flat_map(|ws| &mut ws.windows);
        windows.into_iter().find(|window| window.id == id)
    }

    /// The number of the workspace a window is on.
    pub fn workspace_of(&self, id: &str) -> Option<u8> {
        let mut workspaces = self.workspaces.iter();
        workspaces
            .find(|(_, workspace)| workspace.position(id).is_some())
            .map(|(number, _)| *number)
    }

    /// Whether the window floats, by itself or because of its workspace's layout.
    pub fn floats(&self, id: &str) -> bool {
        self.workspace_of(id).is_some_and(|number| {
            let workspace = &self.workspaces[&number];
            let window = workspace.position(id).map(|i| &workspace.windows[i]);
            window.is_some_and(|window| workspace.floats(window))
        })
    }

    /// The output that shows a window, if its workspace is visible.
    pub fn output_of_window(&self, id: &str) -> Option<usize> {
        self.output_showing(self.workspace_of(id)?)
    }

    pub fn set_title(&mut self, id: &str, title: &str) {
        let title = bounded(title);
        let rules = std::mem::take(&mut self.rules);
        if let Some(window) = self.window_mut(id) {
            window.title = title;
            window.private = is_private(&rules, &window.app_id, &window.title);
        }
        self.rules = rules;
    }

    pub fn set_app_id(&mut self, id: &str, app_id: &str) {
        let app_id = bounded(app_id);
        let rules = std::mem::take(&mut self.rules);
        if let Some(window) = self.window_mut(id) {
            window.app_id = app_id;
            window.private = is_private(&rules, &window.app_id, &window.title);
        }
        self.rules = rules;
    }

    #[cfg(test)]
    pub fn add_window(&mut self, title: impl Into<String>) -> String {
        self.open_window(NewWindow {
            title: title.into(),
            ..NewWindow::default()
        })
        .0
    }

    /// The settings for a new window, after the rules: workspace, floating, fullscreen.
    fn settle(&self, new: &NewWindow) -> (u8, bool, bool) {
        let parent = new.parent.as_deref().and_then(|id| self.workspace_of(id));
        let mut workspace = parent.unwrap_or(self.active_workspace());
        // The launcher comes and goes, and the tiles should not jump for it.
        let (mut floating, mut fullscreen) =
            (new.floating || new.app_id == "moss-launch", new.fullscreen);
        for rule in self
            .rules
            .iter()
            .filter(|r| r.matches(&new.app_id, &new.title))
        {
            workspace = rule.workspace.unwrap_or(workspace);
            floating = rule.floating.unwrap_or(floating);
            fullscreen = rule.fullscreen.unwrap_or(fullscreen);
        }
        (workspace, floating, fullscreen)
    }

    /// The size a window would get if it opened now, or nothing if that is up to its client.
    pub fn preview_size(&self, new: &NewWindow) -> Option<(u32, u32)> {
        let (number, floating, fullscreen) = self.settle(new);
        let output = &self.outputs[self.output_of(number)];
        if fullscreen {
            return Some((output.rect.width, output.rect.height));
        }
        let workspace = &self.workspaces[&number];
        if floating || workspace.layout == Layout::Floating {
            return None;
        }
        let tiled = workspace.windows.iter().filter(|w| workspace.is_tiled(w));
        let tiling = self.tiling(output, workspace, tiled.count() + 1);
        let rect = tiling
            .rects(&workspace.splits)
            .last()?
            .inset(self.border_width);
        Some((rect.width, rect.height))
    }

    /// Adds a window in front and focuses it, unless that would cover one in fullscreen or its
    /// workspace is not on the screen.
    pub fn open_window(&mut self, new: NewWindow) -> (String, Vec<Event>) {
        let previous = self.focus_id();
        let (number, floating, fullscreen) = self.settle(&new);
        let id = self.next_id.to_string();
        self.next_id += 1;
        let behind = self.workspaces[&number]
            .focused_window()
            .is_some_and(|focused| {
                focused.fullscreen && !fullscreen && new.parent.as_ref() != Some(&focused.id)
            });
        let window = Window {
            id: id.clone(),
            private: is_private(&self.rules, &new.app_id, &new.title),
            title: bounded(&new.title),
            app_id: bounded(&new.app_id),
            floating,
            fullscreen,
            maximized: false,
            urgent: false,
            rect: Rect::default(),
            float: None,
            min_size: new.min_size,
            max_size: new.max_size,
            raised: 0,
        };
        let workspace = self.workspaces.get_mut(&number).expect("settled on 1 to 9");
        workspace.windows.push(window);
        if !behind {
            workspace.focused = Some(workspace.windows.len() - 1);
        }
        self.retile();
        let opened = Event::WindowOpened {
            window_id: id.clone(),
            // Titles can be sensitive, and events are easily logged.
            title: "Wayland window".into(),
            workspace: number,
        };
        let events = self.finish(previous, vec![opened]);
        (id, events)
    }

    /// Forgets a window whose client has closed it.
    pub fn remove_window(&mut self, id: &str) -> Vec<Event> {
        let previous = self.focus_id();
        let mut events = Vec::new();
        for workspace in self.workspaces.values_mut() {
            if let Some(index) = workspace.position(id) {
                workspace.take(index);
                events.push(Event::WindowClosed {
                    window_id: id.to_owned(),
                });
            }
        }
        self.requests
            .retain(|request| !matches!(request, Request::Close(closing) if closing == id));
        self.retile();
        self.finish(previous, events)
    }

    pub fn focused_window(&self) -> Option<&Window> {
        self.active().focused_window()
    }

    fn focus_id(&self) -> Option<String> {
        self.focused_window().map(|window| window.id.clone())
    }

    /// Completes a change: the focused window moves to the front, and the events say so if it
    /// is another one than before.
    fn finish(&mut self, previous: Option<String>, mut events: Vec<Event>) -> Vec<Event> {
        let current = self.focus_id();
        if let Some(id) = current.as_deref() {
            let newest = self.clock;
            let window = self.window_mut(id).expect("the focused window exists");
            window.urgent = false;
            if window.raised != newest || newest == 0 {
                window.raised = newest + 1;
                self.clock = newest + 1;
            }
        }
        if current != previous {
            if let Some(window_id) = current {
                events.push(Event::WindowFocused { window_id });
            }
        }
        events
    }

    /// Focuses a window and shows its workspace.
    pub fn focus_window(&mut self, id: &str) -> Option<Vec<Event>> {
        let previous = self.focus_id();
        let number = self.workspace_of(id)?;
        let mut events = Vec::new();
        self.show_workspace(number, &mut events);
        let workspace = self.active_mut();
        workspace.focused = workspace.position(id);
        Some(self.finish(previous, events))
    }

    /// Marks a window that wants the focus but may not take it.
    pub fn mark_urgent(&mut self, id: &str) -> Vec<Event> {
        if self.focus_id().as_deref() == Some(id) {
            return Vec::new();
        }
        match self.window_mut(id) {
            Some(window) if !window.urgent => {
                window.urgent = true;
                vec![Event::WindowUrgent {
                    window_id: id.to_owned(),
                }]
            }
            _ => Vec::new(),
        }
    }

    fn show_workspace(&mut self, number: u8, events: &mut Vec<Event>) {
        if self.active_workspace() == number {
            return;
        }
        match self.output_showing(number) {
            Some(output) => self.active_output = output,
            None => {
                let empty = self.workspaces[&number].windows.is_empty();
                if !empty {
                    self.active_output = self.output_of(number);
                }
                self.outputs[self.active_output].workspace = number;
            }
        }
        self.remember_homes();
        events.push(Event::WorkspaceChanged { workspace: number });
    }

    fn move_to_workspace(&mut self, number: u8) {
        let source = self.active_workspace();
        if source == number {
            return;
        }
        let workspace = self.active_mut();
        if let Some(index) = workspace.focused {
            let window = workspace.take(index);
            self.put_on(number, window);
        }
    }

    /// Puts a window on a workspace, in front.
    fn put_on(&mut self, number: u8, mut window: Window) {
        let area = self.outputs[self.output_of(number)]
            .usable_area()
            .inset(self.border_width);
        // A floating window keeps its place only where it can be seen.
        window.float = window.float.map(|rect| {
            if rect.overlaps(&area) {
                rect.reachable_in(area)
            } else {
                area.centered(rect.width, rect.height).reachable_in(area)
            }
        });
        let target = self.workspaces.get_mut(&number).expect("1 to 9 exist");
        target.windows.push(window);
        target.focused = Some(target.windows.len() - 1);
    }

    // --- Floating windows ------------------------------------------------------------------

    /// Takes note of the size a floating window's client has settled on.
    /// `from_right` and `from_bottom` say which of its edges stay where they are.
    pub fn float_resized(
        &mut self,
        id: &str,
        size: (u32, u32),
        from_right: bool,
        from_bottom: bool,
    ) {
        let Some(number) = self.workspace_of(id) else {
            return;
        };
        let (width, height) = (size.0.clamp(1, MAX_SIDE), size.1.clamp(1, MAX_SIDE));
        let area = self.outputs[self.output_of(number)].usable_area();
        let border = self.border_width;
        let workspace = self.workspaces.get_mut(&number).expect("it was just found");
        let index = workspace.position(id).expect("it was just found");
        let window = &workspace.windows[index];
        if !workspace.floats(window) || window.fullscreen || window.maximized {
            return;
        }
        let rect = match window.float {
            Some(rect) if (rect.width, rect.height) == (width, height) => return,
            Some(rect) => Rect {
                x: if from_right {
                    rect.right().saturating_sub_unsigned(width)
                } else {
                    rect.x
                },
                y: if from_bottom {
                    rect.bottom().saturating_sub_unsigned(height)
                } else {
                    rect.y
                },
                width,
                height,
            },
            None => {
                let mut rect = area.centered(width, height);
                let taken = |rect: &Rect| {
                    let others = workspace.windows.iter().filter(|w| w.id != id);
                    let mut places = others.filter_map(|w| w.float);
                    places.any(|other| (other.x, other.y) == (rect.x, rect.y))
                };
                while taken(&rect) && rect.bottom() + CASCADE < area.bottom() {
                    rect.x += CASCADE;
                    rect.y += CASCADE;
                }
                // A window larger than the screen shows its top left corner.
                let inner = area.inset(border);
                rect.x = rect.x.max(inner.x);
                rect.y = rect.y.max(inner.y);
                rect
            }
        };
        workspace.windows[index].float = Some(rect);
        self.retile();
    }

    /// Moves or resizes a floating window. It goes to the workspace of the output that its
    /// centre is on, and can always be reached.
    pub fn place_float(&mut self, id: &str, rect: Rect) -> Vec<Event> {
        let previous = self.focus_id();
        let Some(number) = self.workspace_of(id) else {
            return Vec::new();
        };
        let (x, y) = rect.center();
        let output = self.output_at(x.into(), y.into());
        let area = self.outputs[output].usable_area().inset(self.border_width);
        let window = self.window_mut(id).expect("it was just found");
        let (width, height) = window.allowed_size(rect.width, rect.height);
        window.float = Some(
            Rect {
                width,
                height,
                ..rect
            }
            .reachable_in(area),
        );
        window.maximized = false;
        let target = self.outputs[output].workspace;
        let events = if target != number && self.output_showing(number).is_some() {
            // It would be tiled there, in the middle of being dragged.
            let window = self.window_mut(id).expect("it was just found");
            window.floating = true;
            self.carry(id, target)
        } else {
            Vec::new()
        };
        self.retile();
        self.finish(previous, events)
    }

    /// Exchanges the places of two tiled windows on the same workspace.
    pub fn swap_tiles(&mut self, first: &str, second: &str) {
        for workspace in self.workspaces.values_mut() {
            let (Some(a), Some(b)) = (workspace.position(first), workspace.position(second)) else {
                continue;
            };
            let focused = workspace.focused_window().map(|window| window.id.clone());
            workspace.windows.swap(a, b);
            workspace.focused = focused.and_then(|id| workspace.position(&id));
        }
        self.retile();
    }

    /// Moves a tiled window to the place of another one. On the same workspace, they change
    /// places.
    pub fn move_tile_to(&mut self, id: &str, target: &str) -> Vec<Event> {
        let (from, to) = (self.workspace_of(id), self.workspace_of(target));
        match (from, to) {
            (Some(from), Some(to)) if from != to => self.carry(id, to),
            _ => {
                self.swap_tiles(id, target);
                Vec::new()
            }
        }
    }

    /// Moves a window to the workspace that the output at this position shows.
    pub fn move_to_output_at(&mut self, id: &str, x: f64, y: f64) -> Vec<Event> {
        let target = self.outputs[self.output_at(x, y)].workspace;
        match self.workspace_of(id) {
            Some(number) if number != target => self.carry(id, target),
            _ => Vec::new(),
        }
    }

    /// Takes a window along to another workspace that is on the screen.
    fn carry(&mut self, id: &str, target: u8) -> Vec<Event> {
        let previous = self.focus_id();
        let (Some(number), Some(output)) = (self.workspace_of(id), self.output_showing(target))
        else {
            return Vec::new();
        };
        let workspace = self.workspaces.get_mut(&number).expect("1 to 9 exist");
        let index = workspace.position(id).expect("it was just found");
        let window = workspace.take(index);
        let workspace = self.workspaces.get_mut(&target).expect("1 to 9 exist");
        workspace.windows.push(window);
        workspace.focused = Some(workspace.windows.len() - 1);
        self.active_output = output;
        self.retile();
        self.finish(
            previous,
            vec![Event::WorkspaceChanged { workspace: target }],
        )
    }

    /// The tiled window at this position of a workspace on the screen.
    pub fn tile_at(&self, x: f64, y: f64) -> Option<&Window> {
        let output = &self.outputs[self.output_at(x, y)];
        let workspace = &self.workspaces[&output.workspace];
        let mut windows = workspace.windows.iter();
        windows.find(|window| {
            workspace.is_tiled(window)
                && !window.fullscreen
                && !window.maximized
                && window.rect.outset(self.border_width).contains(x, y)
        })
    }

    /// How a workspace's space is shared, to go back to while a drag is under way.
    pub fn splits_of(&self, id: &str) -> Option<Splits> {
        let number = self.workspace_of(id)?;
        Some(self.workspaces[&number].splits.clone())
    }

    /// Moves edges of a tiled window, starting from the given splits.
    pub fn move_tile_edges(&mut self, id: &str, start: &Splits, moves: &[(Edge, i32)]) -> bool {
        let Some(number) = self.workspace_of(id) else {
            return false;
        };
        let workspace = &self.workspaces[&number];
        let mut tiled = workspace.windows.iter().filter(|w| workspace.is_tiled(w));
        let Some(index) = tiled.clone().position(|window| window.id == id) else {
            return false;
        };
        let output = &self.outputs[self.output_of(number)];
        let count = tiled.by_ref().count();
        let tiling = self.tiling(output, workspace, count);
        let mut splits = start.clone();
        let mut any = false;
        for (edge, delta) in moves {
            any |= splits.move_edge(&tiling, index, *edge, *delta);
        }
        self.workspaces
            .get_mut(&number)
            .expect("1 to 9 exist")
            .splits = splits;
        self.retile();
        any
    }

    // --- Commands ------------------------------------------------------------------------

    pub fn apply(&mut self, command: &Command) -> Result<Vec<Event>, String> {
        let previous = self.focus_id();
        let mut events = Vec::new();
        match command {
            Command::FocusDirection(direction) => self.focus_direction(direction, &mut events),
            Command::MoveWindow(direction) => self.move_focused(direction),
            Command::SwitchWorkspace(id) | Command::MoveToWorkspace(id)
                if !WORKSPACES.contains(id) =>
            {
                return Err("workspace must be in 1..=9".into())
            }
            Command::SwitchWorkspace(id) => self.show_workspace(*id, &mut events),
            Command::MoveToWorkspace(id) => self.move_to_workspace(*id),
            Command::FocusWindow(id) => {
                return self
                    .focus_window(id)
                    .ok_or_else(|| format!("there is no window '{id}'"));
            }
            Command::ToggleFloating => self.change_focused(|window| {
                window.floating = !window.floating;
                window.maximized = false;
                window.fullscreen = false;
            }),
            Command::ToggleFullscreen => self.change_focused(|window| {
                window.fullscreen = !window.fullscreen;
            }),
            Command::ToggleMaximized => self.change_focused(|window| {
                window.maximized = !window.maximized;
                window.fullscreen = false;
            }),
            Command::SetGaps { inner, outer } if *inner.max(outer) > MAX_GAP => {
                return Err(format!("gaps must be at most {MAX_GAP} pixels"));
            }
            Command::SetGaps { inner, outer } => {
                self.inner_gap = *inner;
                self.outer_gap = *outer;
            }
            Command::SetLayout(layout) => self.active_mut().layout = layout.clone(),
            Command::NextLayout => {
                let workspace = self.active_mut();
                workspace.layout = match workspace.layout {
                    Layout::Bsp => Layout::MasterStack,
                    Layout::MasterStack => Layout::Floating,
                    Layout::Floating => Layout::Monocle,
                    Layout::Monocle => Layout::Bsp,
                };
            }
            Command::Resize { direction, pixels } => self.resize_focused(direction, *pixels),
            Command::FocusOutput(direction) => {
                if let Some(output) = self.neighbour_output(direction) {
                    self.active_output = output;
                    events.push(Event::WorkspaceChanged {
                        workspace: self.active_workspace(),
                    });
                }
            }
            Command::MoveToOutput(direction) => {
                if let Some(output) = self.neighbour_output(direction) {
                    self.move_to_workspace(self.outputs[output].workspace);
                    self.active_output = output;
                    events.push(Event::WorkspaceChanged {
                        workspace: self.active_workspace(),
                    });
                }
            }
            Command::KillActive => {
                // The window goes, and the event is sent, when its client has closed it. A
                // client may ask about unsaved work first, or refuse.
                if let Some(id) = previous.clone() {
                    self.requests.push(Request::Close(id));
                }
            }
            Command::ClearClipboard => self.requests.push(Request::ClearClipboard),
            Command::Lock if self.lock_command.trim().is_empty() => {
                return Err("no lock_command is configured".into());
            }
            Command::Lock => self.requests.push(Request::Lock),
            Command::SetOutputsPower(on) => self.requests.push(Request::OutputsPower(*on)),
            Command::Screenshot { path } => self.requests.push(Request::Screenshot {
                path: path.clone(),
                reply: None,
            }),
            Command::Quit => self.quit_requested = true,
            Command::Spawn(_) | Command::ReloadConfig => {}
        }
        self.retile();
        Ok(self.finish(previous, events))
    }

    fn change_focused(&mut self, change: impl FnOnce(&mut Window)) {
        let workspace = self.active_mut();
        if let Some(index) = workspace.focused {
            change(&mut workspace.windows[index]);
        }
    }

    fn resize_focused(&mut self, direction: &Direction, pixels: u32) {
        let pixels = pixels.min(MAX_SIDE) as i32;
        let Some(window) = self.focused_window().cloned() else {
            return;
        };
        if window.fullscreen || window.maximized {
            return;
        }
        let (far, near, delta) = match direction {
            Direction::Right => (Edge::Right, Edge::Left, pixels),
            Direction::Left => (Edge::Right, Edge::Left, -pixels),
            Direction::Down => (Edge::Bottom, Edge::Top, pixels),
            Direction::Up => (Edge::Bottom, Edge::Top, -pixels),
        };
        if self.floats(&window.id) {
            let Some(rect) = window.float else {
                return;
            };
            let grown = |length: u32| length.saturating_add_signed(delta).max(MOVE_STEP as u32);
            let rect = match far {
                Edge::Right => Rect {
                    width: grown(rect.width),
                    ..rect
                },
                _ => Rect {
                    height: grown(rect.height),
                    ..rect
                },
            };
            self.place_float(&window.id, rect);
        } else if let Some(start) = self.splits_of(&window.id) {
            // The far edge moves, unless it is at the edge of the screen: then the near one.
            if !self.move_tile_edges(&window.id, &start, &[(far, delta)]) {
                self.move_tile_edges(&window.id, &start, &[(near, -delta)]);
            }
        }
    }

    fn focus_direction(&mut self, direction: &Direction, events: &mut Vec<Event>) {
        let workspace = self.active_mut();
        let count = workspace.windows.len();
        let stacked = matches!(workspace.layout, Layout::Monocle | Layout::Floating);
        if stacked && count > 1 {
            // The windows lie on top of each other, so there is no direction to go by.
            let current = workspace.focused.unwrap_or(0);
            workspace.focused = Some(match direction {
                Direction::Left | Direction::Up => (current + count - 1) % count,
                Direction::Right | Direction::Down => (current + 1) % count,
            });
            return;
        }
        let found = workspace.focused.and_then(|current| {
            let windows = workspace.windows.iter().enumerate();
            let others = windows.filter(|(i, _)| *i != current);
            nearest(
                workspace.windows[current].rect,
                direction,
                others.map(|(i, window)| (i, window.rect)),
            )
        });
        match found {
            Some(index) => workspace.focused = Some(index),
            // Past the last window lies the next screen.
            None => {
                if let Some(output) = self.neighbour_output(direction) {
                    self.active_output = output;
                    events.push(Event::WorkspaceChanged {
                        workspace: self.active_workspace(),
                    });
                }
            }
        }
    }

    fn move_focused(&mut self, direction: &Direction) {
        let Some(window) = self.focused_window().cloned() else {
            return;
        };
        if window.fullscreen || window.maximized {
            return;
        }
        if self.floats(&window.id) {
            if let Some(mut rect) = window.float {
                match direction {
                    Direction::Left => rect.x -= MOVE_STEP,
                    Direction::Right => rect.x += MOVE_STEP,
                    Direction::Up => rect.y -= MOVE_STEP,
                    Direction::Down => rect.y += MOVE_STEP,
                }
                self.place_float(&window.id, rect);
            }
            return;
        }
        let workspace = self.active_mut();
        let Some(current) = workspace.focused else {
            return;
        };
        let tiles: Vec<usize> = (0..workspace.windows.len())
            .filter(|i| workspace.is_tiled(&workspace.windows[*i]))
            .collect();
        let place = tiles.iter().position(|i| *i == current).unwrap_or(0);
        // The neighbour on that side, or else the one before or after it in order.
        let others = tiles.iter().filter(|i| **i != current);
        let neighbour = nearest(
            window.rect,
            direction,
            others.map(|i| (*i, workspace.windows[*i].rect)),
        );
        let in_order = match direction {
            Direction::Left | Direction::Up => place.checked_sub(1),
            Direction::Right | Direction::Down => Some(place + 1),
        };
        let target = neighbour.or_else(|| tiles.get(in_order?).copied());
        if let Some(target) = target {
            workspace.windows.swap(current, target);
            workspace.focused = Some(target);
        }
    }

    // --- Socket --------------------------------------------------------------------------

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
        use serde_json::json;
        match query {
            Query::GetVersion => json!({
                "protocol": moss_ipc::PROTOCOL_VERSION,
                "compositor": env!("CARGO_PKG_VERSION"),
            }),
            Query::GetWorkspaces => self
                .workspaces
                .iter()
                .map(|(id, workspace)| {
                    let output = self.output_showing(*id).map(|i| &self.outputs[i].name);
                    json!({
                        "id": id,
                        "windows": workspace.windows.len(),
                        "active": *id == self.active_workspace(),
                        "output": output,
                        "layout": workspace.layout,
                        "urgent": workspace.windows.iter().any(|window| window.urgent),
                    })
                })
                .collect(),
            Query::GetWindows => self.describe_windows(),
            Query::GetActiveWindow => match self.focused_window() {
                Some(window) => json!({
                    "id": window.id,
                    "title": window.title,
                    "app_id": window.app_id,
                }),
                None => serde_json::Value::Null,
            },
            Query::GetOutputs => self
                .outputs
                .iter()
                .enumerate()
                .filter(|(_, output)| output.connected)
                .map(|(index, output)| {
                    json!({
                        "name": output.name,
                        "x": output.rect.x,
                        "y": output.rect.y,
                        "width": output.rect.width,
                        "height": output.rect.height,
                        "scale": output.scale,
                        "refresh_mhz": output.refresh,
                        "workspace": output.workspace,
                        "focused": index == self.active_output,
                    })
                })
                .collect(),
            Query::GetPrivacyStatus => {
                serde_json::to_value(read_privacy_status()).unwrap_or_else(|_| {
                    json!({
                        "network": "unknown",
                        "proxy": "unknown",
                        "tor": "unknown",
                        "mesh": "unknown",
                        "radio": "unknown",
                        "kill_switch": "unknown",
                    })
                })
            }
        }
    }

    /// The list of all windows. Names are cut short if it would not fit in one reply.
    fn describe_windows(&self) -> serde_json::Value {
        const ENVELOPE: usize = 1024;
        let mut list = serde_json::Value::Null;
        for length in [MAX_TITLE_CHARS, 32, 0] {
            let cut = |text: &str| text.chars().take(length).collect::<String>();
            let windows = self.workspaces.iter().flat_map(|(number, workspace)| {
                let focused = workspace.focused_window().map(|window| &window.id);
                workspace.windows.iter().map(move |window| {
                    serde_json::json!({
                        "id": window.id,
                        "title": cut(&window.title),
                        "app_id": cut(&window.app_id),
                        "workspace": number,
                        "floating": workspace.floats(window),
                        "fullscreen": window.fullscreen,
                        "maximized": window.maximized,
                        "urgent": window.urgent,
                        "focused": focused == Some(&window.id),
                        "x": window.rect.x,
                        "y": window.rect.y,
                        "width": window.rect.width,
                        "height": window.rect.height,
                    })
                })
            });
            list = windows.collect();
            if list.to_string().len() + ENVELOPE <= moss_ipc::MAX_FRAME_BYTES {
                break;
            }
        }
        list
    }

    // --- Layout --------------------------------------------------------------------------

    fn tiling(&self, output: &OutputModel, workspace: &Workspace, count: usize) -> Tiling {
        Tiling {
            area: output.usable_area().inset(self.outer_gap),
            count,
            layout: workspace.layout.clone(),
            gap: self.inner_gap,
        }
    }

    /// Works out where every window goes.
    pub fn retile(&mut self) {
        let border = self.border_width;
        let numbers: Vec<u8> = self.workspaces.keys().copied().collect();
        for number in numbers {
            let output = &self.outputs[self.output_of(number)];
            let (screen, usable) = (output.rect, output.usable_area());
            let workspace = &self.workspaces[&number];
            let tiled = workspace.windows.iter().filter(|w| workspace.is_tiled(w));
            let tiling = self.tiling(output, workspace, tiled.count());
            let mut tiles = tiling.rects(&workspace.splits).into_iter();
            let workspace = self.workspaces.get_mut(&number).expect("it was just read");
            let all_float = workspace.layout == Layout::Floating;
            for window in &mut workspace.windows {
                let floats = window.floating || all_float;
                // A window in fullscreen or maximized keeps its tile for when it comes back.
                let tile = if floats { None } else { tiles.next() };
                window.rect = if window.fullscreen {
                    screen
                } else if window.maximized {
                    usable.inset(border)
                } else if floats {
                    window.float.unwrap_or_else(|| {
                        usable.centered((usable.width / 2).max(1), (usable.height / 2).max(1))
                    })
                } else {
                    tile.map(|rect| rect.inset(border)).unwrap_or_default()
                };
            }
        }
    }
}

/// Programs can use names of any length, but nobody reads more than this.
fn bounded(text: &str) -> String {
    text.chars().take(MAX_TITLE_CHARS).collect()
}

fn is_private(rules: &[Rule], app_id: &str, title: &str) -> bool {
    let matching = rules.iter().filter(|rule| rule.matches(app_id, title));
    matching.filter_map(|rule| rule.private).next_back() == Some(true)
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
            | (&EventKind::WindowUrgent, &Event::WindowUrgent { .. })
            | (&EventKind::OutputsChanged, &Event::OutputsChanged)
            | (&EventKind::LockChanged, &Event::LockChanged { .. })
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayerRequest;

    #[test]
    fn config_layout_and_gaps_seed_initial_state() {
        let state = CompositorState::from_settings("master-stack", 7, 14);
        assert_eq!(state.inner_gap, 7);
        assert_eq!(state.outer_gap, 14);
        assert_eq!(state.workspaces[&1].layout, Layout::MasterStack);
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
        assert!(
            matches!(&state.requests[..], [Request::Close(closing)] if *closing == id),
            "{:?}",
            state.requests
        );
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
                let front = state.workspaces[&1].front_to_back()[0];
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
        let order: Vec<_> = state.workspaces[&1]
            .front_to_back()
            .iter()
            .map(|w| &w.title)
            .collect();
        // A dialog must not vanish behind the window that it belongs to.
        assert_eq!(order, ["floats", "focused", "tiled"]);
    }

    #[test]
    fn absurd_gaps_are_refused_and_never_overflow() {
        let mut state = CompositorState::default();
        state.outputs[0].rect.x = 100;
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
            bar.place(state.outputs[0].rect),
            Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 28
            }
        );
        bar.reserve(&mut state.outputs[0].reserved);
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
    fn commands_mutate_workspace_state() {
        let mut state = CompositorState::default();
        state.add_window("one");
        state.add_window("two");
        state.apply(&Command::SwitchWorkspace(3)).unwrap();
        state.add_window("three");
        assert_eq!(state.active_workspace(), 3);
        state.apply(&Command::MoveToWorkspace(2)).unwrap();
        assert_eq!(state.workspaces[&3].windows.len(), 0);
        assert_eq!(state.workspaces[&2].windows.len(), 1);
    }

    #[test]
    fn a_window_moved_to_its_own_workspace_stays_where_it_is() {
        let mut state = CompositorState::default();
        for title in ["one", "two", "three"] {
            state.add_window(title);
        }
        state.apply(&Command::FocusWindow("2".into())).unwrap();
        let before: Vec<Rect> = state.workspaces[&1]
            .windows
            .iter()
            .map(|w| w.rect)
            .collect();
        state.apply(&Command::MoveToWorkspace(1)).unwrap();
        let after: Vec<Rect> = state.workspaces[&1]
            .windows
            .iter()
            .map(|w| w.rect)
            .collect();
        assert_eq!(before, after);
    }

    #[test]
    fn reloading_keeps_layouts_that_were_chosen_by_hand() {
        let mut config = Config::default();
        let mut state = CompositorState::from_config(&config);
        state.apply(&Command::SetLayout(Layout::Monocle)).unwrap();
        state.reconfigure(&config);
        assert_eq!(state.workspaces[&1].layout, Layout::Monocle);
        config.general.layout = "master-stack".into();
        state.reconfigure(&config);
        assert_eq!(state.workspaces[&1].layout, Layout::MasterStack);
        assert_eq!(state.workspaces[&9].layout, Layout::MasterStack);
    }
}
