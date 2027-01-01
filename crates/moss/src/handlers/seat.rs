//! The seat: who has the input, the clipboard, drag and drop, and input methods.

use crate::handlers::{
    security::ClientState,
    wayland::{window_geometry, WaylandState},
};
use smithay::{
    delegate_cursor_shape, delegate_data_device, delegate_input_method_manager,
    delegate_pointer_constraints, delegate_pointer_gestures, delegate_primary_selection,
    delegate_relative_pointer, delegate_seat, delegate_text_input_manager,
    delegate_virtual_keyboard_manager,
    desktop::{PopupKind, PopupManager},
    input::{
        pointer::{CursorImageStatus, PointerHandle},
        Seat, SeatHandler, SeatState,
    },
    reexports::wayland_server::{
        protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface},
        Resource,
    },
    utils::{Logical, Point, Rectangle},
    wayland::{
        input_method::{InputMethodHandler, PopupSurface as InputPopup},
        pointer_constraints::{with_pointer_constraint, PointerConstraintsHandler},
        selection::{
            data_device::{
                clear_data_device_selection, set_data_device_focus, ClientDndGrabHandler,
                DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            primary_selection::{
                clear_primary_selection, set_primary_focus, PrimarySelectionHandler,
                PrimarySelectionState,
            },
            SelectionHandler,
        },
        tablet_manager::TabletSeatHandler,
    },
};

impl WaylandState {
    /// Forgets what was copied or selected.
    pub fn clear_selections(&mut self) {
        clear_data_device_selection::<Self>(&self.display_handle, &self.seat);
        clear_primary_selection::<Self>(&self.display_handle, &self.seat);
    }
}

impl SeatHandler for WaylandState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    /// The client with the keyboard is the one that can read the clipboard. Programs behind
    /// the lock, and the locker itself, cannot.
    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused
            .filter(|_| !self.lock.is_locked())
            .and_then(|surface| self.display_handle.get_client(surface.id()).ok())
            .filter(|client| client.get_data::<ClientState>().is_some());
        set_data_device_focus(&self.display_handle, seat, client.clone());
        set_primary_focus(&self.display_handle, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor = image;
        self.needs_redraw = true;
    }
}

impl TabletSeatHandler for WaylandState {}

impl SelectionHandler for WaylandState {
    type SelectionUserData = ();
}

impl DataDeviceHandler for WaylandState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.protocols.data_device
    }
}

impl PrimarySelectionHandler for WaylandState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.protocols.primary_selection
    }
}

impl ClientDndGrabHandler for WaylandState {
    fn started(
        &mut self,
        _source: Option<WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        self.dnd_icon = icon;
        self.needs_redraw = true;
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.dnd_icon = None;
        self.needs_redraw = true;
    }
}

impl ServerDndGrabHandler for WaylandState {}

impl PointerConstraintsHandler for WaylandState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        // Only for the window that is in use. Others get theirs when the pointer enters them.
        if pointer.current_focus().as_ref() == Some(surface) {
            self.activate_pointer_constraint();
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let active = with_pointer_constraint(surface, pointer, |constraint| {
            constraint.is_some_and(|constraint| constraint.is_active())
        });
        let under = self.hit(pointer.current_location()).surface;
        let Some((focus, origin)) = under else {
            return;
        };
        if active && focus == *surface {
            let position = self.clamp_to_outputs(origin + location);
            // A game must not put the pointer on something else.
            if self
                .hit(position)
                .surface
                .map(|(surface, _)| surface)
                .as_ref()
                == Some(surface)
            {
                pointer.set_location(position);
                self.needs_redraw = true;
            }
        }
    }
}

impl InputMethodHandler for WaylandState {
    fn new_popup(&mut self, surface: InputPopup) {
        if let Err(error) = self.popups.track_popup(PopupKind::from(surface)) {
            eprintln!("moss: an input method's popup was gone before it opened: {error}");
        }
    }

    fn popup_repositioned(&mut self, _surface: InputPopup) {
        self.needs_redraw = true;
    }

    fn dismiss_popup(&mut self, surface: InputPopup) {
        if let Some(parent) = surface.get_parent().map(|parent| parent.surface.clone()) {
            let popup = PopupKind::from(surface);
            if PopupManager::dismiss_popup(&parent, &popup).is_err() {
                eprintln!("moss: an input method's popup was already gone");
            }
        }
        self.needs_redraw = true;
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        window_geometry(parent)
    }
}

delegate_seat!(WaylandState);
delegate_cursor_shape!(WaylandState);
delegate_data_device!(WaylandState);
delegate_primary_selection!(WaylandState);
delegate_pointer_constraints!(WaylandState);
delegate_pointer_gestures!(WaylandState);
delegate_relative_pointer!(WaylandState);
delegate_text_input_manager!(WaylandState);
delegate_input_method_manager!(WaylandState);
delegate_virtual_keyboard_manager!(WaylandState);
