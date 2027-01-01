//! Moving and resizing windows with the pointer or a finger.

use crate::{
    handlers::wayland::WaylandState,
    layout::{Edge, Splits},
    state::Rect,
};
use smithay::{
    input::{
        pointer::{
            AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, Focus, GestureHoldBeginEvent,
            GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
            GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
            GestureSwipeUpdateEvent, GrabStartData as PointerStart, MotionEvent, PointerGrab,
            PointerInnerHandle, RelativeMotionEvent,
        },
        touch::{
            DownEvent, GrabStartData as TouchStart, MotionEvent as TouchMotion, OrientationEvent,
            ShapeEvent, TouchGrab, TouchInnerHandle, UpEvent,
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Serial},
};

type Position = Point<f64, Logical>;
type PointerFocus = Option<(WlSurface, Position)>;

/// A window on its way somewhere.
#[derive(Debug)]
pub struct Drag {
    window: String,
    start: Position,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    /// A floating window follows the pointer.
    Move { rect: Rect },
    /// A tiled window changes places with the one under the pointer.
    Swap,
    /// The edges that were taken hold of follow the pointer: -1 for left or top, 1 for right
    /// or bottom, 0 for neither.
    Resize {
        rect: Rect,
        edges: (i32, i32),
        /// How the space was shared at the start. Nothing for floating windows.
        splits: Option<Splits>,
    },
}

/// The smallest size that a floating window can be dragged to.
const SMALLEST: u32 = 60;

fn rounded(length: f64) -> i32 {
    length.round().clamp(-1e6, 1e6) as i32
}

impl Drag {
    pub fn moving(state: &mut WaylandState, id: &str, at: Position) -> Option<Self> {
        let window = state.layout.window(id)?.clone();
        if window.fullscreen {
            return None;
        }
        let kind = if state.layout.floats(id) {
            let mut rect = window.float.unwrap_or(window.rect);
            if window.maximized {
                // It shrinks back under the pointer.
                let along = (at.x - f64::from(window.rect.x)) / f64::from(window.rect.width.max(1));
                rect.x = rounded(at.x - along * f64::from(rect.width));
                rect.y = window.rect.y;
            }
            Kind::Move { rect }
        } else if window.maximized {
            return None;
        } else {
            Kind::Swap
        };
        state.cursor = CursorImageStatus::Named(CursorIcon::Grabbing);
        Some(Self {
            window: id.to_owned(),
            start: at,
            kind,
        })
    }

    pub fn resizing(
        state: &mut WaylandState,
        id: &str,
        at: Position,
        edges: (i32, i32),
    ) -> Option<Self> {
        let window = state.layout.window(id)?.clone();
        if window.fullscreen || window.maximized || edges == (0, 0) {
            return None;
        }
        let floats = state.layout.floats(id);
        let entry = state.windows.iter_mut().find(|entry| entry.id == id)?;
        entry.anchored = (edges.0 < 0, edges.1 < 0);
        state.resizing = Some(id.to_owned());
        state.cursor = CursorImageStatus::Named(match edges {
            (0, _) => CursorIcon::NsResize,
            (_, 0) => CursorIcon::EwResize,
            (x, y) if x == y => CursorIcon::NwseResize,
            _ => CursorIcon::NeswResize,
        });
        let splits = if floats {
            None
        } else {
            state.layout.splits_of(id)
        };
        Some(Self {
            window: id.to_owned(),
            start: at,
            kind: Kind::Resize {
                rect: window.float.filter(|_| floats).unwrap_or(window.rect),
                edges,
                splits,
            },
        })
    }

    fn update(&self, state: &mut WaylandState, at: Position) {
        let (dx, dy) = (rounded(at.x - self.start.x), rounded(at.y - self.start.y));
        let events = match &self.kind {
            Kind::Move { rect } => {
                let rect = Rect {
                    x: rect.x.saturating_add(dx),
                    y: rect.y.saturating_add(dy),
                    ..*rect
                };
                state.layout.place_float(&self.window, rect)
            }
            Kind::Swap => {
                let target = state.layout.tile_at(at.x, at.y).map(|tile| tile.id.clone());
                match target {
                    Some(target) if target != self.window => {
                        state.layout.move_tile_to(&self.window, &target)
                    }
                    Some(_) => Vec::new(),
                    None => state.layout.move_to_output_at(&self.window, at.x, at.y),
                }
            }
            Kind::Resize {
                edges,
                splits: Some(splits),
                ..
            } => {
                let mut moves = Vec::new();
                match edges.0 {
                    -1 => moves.push((Edge::Left, dx)),
                    1 => moves.push((Edge::Right, dx)),
                    _ => {}
                }
                match edges.1 {
                    -1 => moves.push((Edge::Top, dy)),
                    1 => moves.push((Edge::Bottom, dy)),
                    _ => {}
                }
                state.layout.move_tile_edges(&self.window, splits, &moves);
                Vec::new()
            }
            Kind::Resize { rect, edges, .. } => {
                let Some(window) = state.layout.window(&self.window) else {
                    return;
                };
                let grown = |length: u32, edge: i32, delta: i32| {
                    length.saturating_add_signed(edge * delta).max(SMALLEST)
                };
                let (width, height) = window.allowed_size(
                    grown(rect.width, edges.0, dx),
                    grown(rect.height, edges.1, dy),
                );
                let rect = Rect {
                    x: if edges.0 < 0 {
                        rect.right().saturating_sub_unsigned(width)
                    } else {
                        rect.x
                    },
                    y: if edges.1 < 0 {
                        rect.bottom().saturating_sub_unsigned(height)
                    } else {
                        rect.y
                    },
                    width,
                    height,
                };
                state.layout.place_float(&self.window, rect)
            }
        };
        state.layout.publish(&events);
        state.needs_redraw = true;
    }

    fn finish(&self, state: &mut WaylandState) {
        if state.resizing.as_ref() == Some(&self.window) {
            state.resizing = None;
        }
        state.cursor = CursorImageStatus::default_named();
        state.needs_redraw = true;
    }
}

impl WaylandState {
    /// Starts a drag that a client asks for, if the button or finger that it names is down on
    /// one of its surfaces.
    pub fn start_client_drag(
        &mut self,
        surface: &WlSurface,
        serial: Serial,
        drag: impl FnOnce(&mut Self, Position) -> Option<Drag>,
    ) {
        let on_client = |focus: &Option<(WlSurface, Position)>| {
            let focus = focus.as_ref().map(|(focus, _)| focus);
            focus.is_some_and(|focus| Self::same_client(focus, surface))
        };
        let (pointer, touch) = (self.pointer.clone(), self.touch.clone());
        let pressed = pointer
            .grab_start_data()
            .filter(|start| pointer.has_grab(serial) && on_client(&start.focus));
        if let Some(start) = pressed {
            if let Some(drag) = drag(self, start.location) {
                pointer.set_grab(self, PointerDrag { drag, start }, serial, Focus::Clear);
            }
            return;
        }
        let touched = touch
            .grab_start_data()
            .filter(|start| touch.has_grab(serial) && on_client(&start.focus));
        if let Some(start) = touched {
            if let Some(drag) = drag(self, start.location) {
                touch.set_grab(self, TouchDrag { drag, start }, serial);
            }
        }
    }

    /// Starts a drag with the pointer, from the button that is being pressed.
    pub fn start_pointer_drag(&mut self, drag: Drag, button: u32, serial: Serial) {
        let start = PointerStart {
            focus: None,
            button,
            location: drag.start,
        };
        let pointer = self.pointer.clone();
        pointer.set_grab(self, PointerDrag { drag, start }, serial, Focus::Clear);
    }
}

struct PointerDrag {
    drag: Drag,
    start: PointerStart<WaylandState>,
}

impl PointerGrab<WaylandState> for PointerDrag {
    fn motion(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        _focus: PointerFocus,
        event: &MotionEvent,
    ) {
        // Nothing gets the pointer while a window is under way.
        handle.motion(data, None, event);
        self.drag.update(data, event.location);
    }

    fn relative_motion(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        _focus: PointerFocus,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, None, event);
    }

    fn button(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
    ) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerStart<WaylandState> {
        &self.start
    }

    fn unset(&mut self, data: &mut WaylandState) {
        self.drag.finish(data);
    }
}

struct TouchDrag {
    drag: Drag,
    start: TouchStart<WaylandState>,
}

impl TouchGrab<WaylandState> for TouchDrag {
    fn down(
        &mut self,
        data: &mut WaylandState,
        handle: &mut TouchInnerHandle<'_, WaylandState>,
        _focus: PointerFocus,
        event: &DownEvent,
        seq: Serial,
    ) {
        // Other fingers do nothing until the window has been let go.
        handle.down(data, None, event, seq);
    }

    fn up(
        &mut self,
        data: &mut WaylandState,
        handle: &mut TouchInnerHandle<'_, WaylandState>,
        event: &UpEvent,
        seq: Serial,
    ) {
        handle.up(data, event, seq);
        if event.slot == self.start.slot {
            handle.unset_grab(self, data);
        }
    }

    fn motion(
        &mut self,
        data: &mut WaylandState,
        _handle: &mut TouchInnerHandle<'_, WaylandState>,
        _focus: PointerFocus,
        event: &TouchMotion,
        _seq: Serial,
    ) {
        if event.slot == self.start.slot {
            self.drag.update(data, event.location);
        }
    }

    fn frame(
        &mut self,
        data: &mut WaylandState,
        handle: &mut TouchInnerHandle<'_, WaylandState>,
        seq: Serial,
    ) {
        handle.frame(data, seq);
    }

    fn cancel(
        &mut self,
        data: &mut WaylandState,
        handle: &mut TouchInnerHandle<'_, WaylandState>,
        seq: Serial,
    ) {
        handle.cancel(data, seq);
        handle.unset_grab(self, data);
    }

    fn shape(
        &mut self,
        data: &mut WaylandState,
        handle: &mut TouchInnerHandle<'_, WaylandState>,
        event: &ShapeEvent,
        seq: Serial,
    ) {
        handle.shape(data, event, seq);
    }

    fn orientation(
        &mut self,
        data: &mut WaylandState,
        handle: &mut TouchInnerHandle<'_, WaylandState>,
        event: &OrientationEvent,
        seq: Serial,
    ) {
        handle.orientation(data, event, seq);
    }

    fn start_data(&self) -> &TouchStart<WaylandState> {
        &self.start
    }

    fn unset(&mut self, data: &mut WaylandState) {
        self.drag.finish(data);
    }
}
