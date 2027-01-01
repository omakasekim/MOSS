//! Menus, tooltips, and other popups: where they go, and which of them holds the input.

use crate::{
    handlers::wayland::{bounded_rectangle, has_buffer, window_geometry, SceneItem, WaylandState},
    state::{Rect, Window},
};
use smithay::{
    desktop::{
        find_popup_root_surface, PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab,
        PopupUngrabStrategy,
    },
    input::pointer::Focus,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor::{get_role, with_states},
        shell::xdg::{PopupSurface, PositionerState, XdgPopupSurfaceData, XDG_POPUP_ROLE},
    },
};

/// No chain of menus is deeper than this.
const MAX_DEPTH: usize = 32;

impl WaylandState {
    pub fn add_popup(&mut self, popup: PopupSurface, positioner: PositionerState) {
        self.place_popup(&popup, positioner);
        if let Err(error) = self.popups.track_popup(PopupKind::Xdg(popup)) {
            eprintln!("moss: a popup was gone before it opened: {error}");
        }
    }

    /// Works out where a popup goes, so that it stays on the screen of its window.
    pub fn place_popup(&mut self, popup: &PopupSurface, positioner: PositionerState) {
        let positioner = bounded_positioner(positioner);
        let geometry = match self.popup_space(popup) {
            Some(space) => positioner.get_unconstrained_geometry(space),
            None => positioner.get_geometry(),
        };
        popup.with_pending_state(|state| {
            state.positioner = positioner;
            state.geometry = geometry;
        });
    }

    /// The space a popup can use, relative to its parent.
    fn popup_space(&self, popup: &PopupSurface) -> Option<Rectangle<i32, Logical>> {
        let kind = PopupKind::Xdg(popup.clone());
        let root = find_popup_root_surface(&kind).ok()?;
        let (origin, space) = self.popup_root(&root)?;
        let parent = origin + parent_offset(popup.get_parent_surface()?);
        Some(Rectangle::new(
            Point::from((space.x, space.y)) - parent,
            Size::from((space.width as i32, space.height as i32)),
        ))
    }

    /// Where a window or layer surface that can have popups is, and the space around it.
    fn popup_root(&self, root: &WlSurface) -> Option<(Point<i32, Logical>, Rect)> {
        if let Some(entry) = self.window_entry(root) {
            let window = self.layout.window(&entry.id)?;
            let output = self.layout.output_of_window(&entry.id)?;
            let output = &self.layout.outputs[output];
            let floats = self.layout.floats(&entry.id);
            let area = entry.area(window, floats, window_geometry(root).size);
            let space = if window.fullscreen {
                output.rect
            } else {
                output.usable_area()
            };
            return Some(((area.x, area.y).into(), space));
        }
        let layer = self.layer_entry(root)?;
        let name = layer.output.name();
        let output = self.layout.outputs.iter().find(|o| o.name == name)?;
        Some(((layer.rect.x, layer.rect.y).into(), output.rect))
    }

    /// Places popups again that want to keep up with their window.
    pub fn reposition_reactive_popups(&mut self, root: &WlSurface) {
        for (popup, _) in PopupManager::popups_for_surface(root) {
            let PopupKind::Xdg(popup) = popup else {
                continue;
            };
            let positioner = popup.with_pending_state(|state| state.positioner);
            if positioner.reactive && popup.is_initial_configure_sent() {
                self.place_popup(&popup, positioner);
                if let Err(error) = popup.send_pending_configure() {
                    eprintln!("moss: could not move a popup: {error}");
                }
            }
        }
    }

    pub fn popup_committed(&mut self, surface: &WlSurface) {
        self.popups.commit(surface);
        let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface) else {
            return;
        };
        if !popup.is_initial_configure_sent() {
            // Its parent may have been unknown until now.
            let positioner = popup.with_pending_state(|state| state.positioner);
            self.place_popup(&popup, positioner);
            if let Err(error) = popup.send_configure() {
                eprintln!("moss: could not open a popup: {error}");
            }
        }
    }

    /// Adds the popups of a surface whose content starts at `origin`, from front to back.
    pub fn push_popups(
        &self,
        parent: &WlSurface,
        origin: Point<i32, Logical>,
        window: Option<&Window>,
        items: &mut Vec<SceneItem>,
    ) {
        for (popup, offset) in PopupManager::popups_for_surface(parent) {
            let surface = popup.wl_surface();
            if !has_buffer(surface) {
                continue;
            }
            items.push(SceneItem::Surface {
                surface: surface.clone(),
                location: origin + offset - window_geometry(surface).loc,
                clip: None,
                window: window.map(|window| window.id.clone()),
                private: window.is_some_and(|window| window.private),
            });
        }
    }

    /// Gives a menu the input, so that a click outside closes it. Only the client that the
    /// user is dealing with can have it: others could catch keys this way.
    pub fn grab_popup(&mut self, popup: PopupKind, serial: Serial) {
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        let focused = |surface: Option<WlSurface>| {
            surface.is_some_and(|surface| Self::same_client(&surface, &root))
        };
        let allowed = !self.lock.is_locked()
            && (focused(self.keyboard.current_focus()) || focused(self.pointer.current_focus()))
            && (self.layer_entry(&root).is_some() || self.window_entry(&root).is_some());
        if !allowed {
            if let PopupKind::Xdg(popup) = &popup {
                popup.send_popup_done();
            }
            return;
        }
        let seat = self.seat.clone();
        let Ok(mut grab) = self.popups.grab_popup(root, popup, &seat, serial) else {
            return;
        };
        let (keyboard, pointer) = (self.keyboard.clone(), self.pointer.clone());
        let previous = grab.previous_serial().unwrap_or(serial);
        let taken = |grabbed: bool, ours: bool| grabbed && !ours;
        if taken(
            keyboard.is_grabbed(),
            keyboard.has_grab(serial) || keyboard.has_grab(previous),
        ) || taken(
            pointer.is_grabbed(),
            pointer.has_grab(serial) || pointer.has_grab(previous),
        ) {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        keyboard.set_focus(self, grab.current_grab(), serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        self.popup_grab = Some(grab);
    }

    /// Closes the open menus, if a finger came down outside of them.
    pub fn dismiss_popups_unless(&mut self, touched: Option<&WlSurface>) {
        let Some(grab) = &mut self.popup_grab else {
            return;
        };
        let current = grab.current_grab();
        let inside = match (touched, current) {
            (Some(touched), Some(current)) => Self::same_client(touched, &current),
            _ => false,
        };
        if !inside {
            grab.ungrab(PopupUngrabStrategy::All);
        }
    }
}

/// The position of a popup's parent relative to the window at the root of both.
fn parent_offset(mut parent: WlSurface) -> Point<i32, Logical> {
    let mut offset = Point::from((0, 0));
    for _ in 0..MAX_DEPTH {
        if get_role(&parent) != Some(XDG_POPUP_ROLE) {
            break;
        }
        let next = with_states(&parent, |states| {
            let data = states.data_map.get::<XdgPopupSurfaceData>()?;
            let data = data.lock().ok()?;
            Some((data.current.geometry.loc, data.parent.clone()))
        });
        let Some((location, next)) = next else {
            break;
        };
        offset += location;
        match next {
            Some(next) => parent = next,
            None => break,
        }
    }
    offset
}

/// Keeps a client's numbers small enough to calculate with.
fn bounded_positioner(mut positioner: PositionerState) -> PositionerState {
    let size = Rectangle::new((0, 0).into(), positioner.rect_size);
    positioner.rect_size = bounded_rectangle(size).size;
    positioner.anchor_rect = bounded_rectangle(positioner.anchor_rect);
    let offset = Rectangle::new(positioner.offset, (0, 0).into());
    positioner.offset = bounded_rectangle(offset).loc;
    positioner
}
