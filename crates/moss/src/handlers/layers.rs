//! Bars, launchers, wallpapers, and other surfaces that are not windows.

use crate::{
    handlers::wayland::{has_buffer, SceneItem, WaylandState},
    layout::{LayerRequest, Reserved},
    state::{OutputModel, Rect},
};
use smithay::{
    delegate_layer_shell,
    output::Output,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    wayland::{
        compositor::with_states,
        shell::{
            wlr_layer::{
                Anchor, ExclusiveZone, KeyboardInteractivity, Layer, LayerSurface,
                LayerSurfaceCachedState, LayerSurfaceData, WlrLayerShellHandler,
                WlrLayerShellState,
            },
            xdg::PopupSurface,
        },
    },
};

/// A bar, launcher or similar surface, and where it goes.
#[derive(Debug)]
pub struct LayerEntry {
    pub surface: LayerSurface,
    pub layer: Layer,
    pub output: Output,
    pub rect: Rect,
    /// Whether the client has said what it wants. Before its first commit it has not.
    committed: bool,
    /// Whether it has something to show.
    mapped: bool,
}

fn cached(surface: &WlSurface) -> LayerSurfaceCachedState {
    with_states(surface, |states| {
        *states
            .cached_state
            .get::<LayerSurfaceCachedState>()
            .current()
    })
}

/// What the client of a layer surface has asked for in its last commit.
fn layer_request(wanted: &LayerSurfaceCachedState) -> LayerRequest {
    LayerRequest {
        width: wanted.size.w.max(0) as u32,
        height: wanted.size.h.max(0) as u32,
        top: wanted.anchor.contains(Anchor::TOP),
        bottom: wanted.anchor.contains(Anchor::BOTTOM),
        left: wanted.anchor.contains(Anchor::LEFT),
        right: wanted.anchor.contains(Anchor::RIGHT),
        margin_top: wanted.margin.top,
        margin_bottom: wanted.margin.bottom,
        margin_left: wanted.margin.left,
        margin_right: wanted.margin.right,
        exclusive: match wanted.exclusive_zone {
            ExclusiveZone::Exclusive(depth) => depth,
            ExclusiveZone::Neutral | ExclusiveZone::DontCare => 0,
        },
    }
}

impl WaylandState {
    pub fn layer_entry(&self, surface: &WlSurface) -> Option<&LayerEntry> {
        let mut layers = self.layers.iter();
        layers.find(|layer| layer.surface.wl_surface() == surface)
    }

    pub fn layer_committed(&mut self, surface: &WlSurface) {
        let mut layers = self.layers.iter_mut();
        let Some(entry) = layers.find(|layer| layer.surface.wl_surface() == surface) else {
            return;
        };
        let first = !entry.committed;
        entry.committed = true;
        let was_mapped = entry.mapped;
        entry.mapped = has_buffer(surface);
        if was_mapped && !entry.mapped {
            // Taken off the screen. The next commit starts over.
            entry.committed = false;
        }
        entry.layer = cached(surface).layer;
        let layer = entry.surface.clone();
        self.arrange_layers();
        if first {
            // The client waits for this, even if it gets what it asked for.
            layer.send_configure();
        }
    }

    /// Places the layer surfaces and reserves the strips they ask for.
    pub fn arrange_layers(&mut self) {
        for output in self.outputs.clone() {
            let name = output.name();
            let Some(model) = self.layout.outputs.iter().find(|o| o.name == name) else {
                continue;
            };
            let screen = model.rect;
            let mut reserved = Reserved::default();
            // Those that reserve a strip come first, the others get what is left.
            for reserving in [true, false] {
                let layers = self.layers.iter_mut();
                for entry in layers.filter(|layer| layer.committed && layer.output == output) {
                    let wanted = cached(entry.surface.wl_surface());
                    let request = layer_request(&wanted);
                    if (request.exclusive > 0) != reserving {
                        continue;
                    }
                    let space = match wanted.exclusive_zone {
                        // It wants to lie under or over the bars.
                        ExclusiveZone::DontCare => screen,
                        _ => reserved.remaining(screen),
                    };
                    entry.rect = request.place(space);
                    if entry.mapped {
                        request.reserve(&mut reserved);
                    }
                    let size = (entry.rect.width as i32, entry.rect.height as i32);
                    entry
                        .surface
                        .with_pending_state(|pending| pending.size = Some(size.into()));
                    let configured = with_states(entry.surface.wl_surface(), |states| {
                        let data = states.data_map.get::<LayerSurfaceData>();
                        data.and_then(|data| data.lock().ok())
                            .is_some_and(|data| data.initial_configure_sent)
                    });
                    if configured {
                        entry.surface.send_pending_configure();
                    }
                }
            }
            self.layout.set_reserved(&name, reserved);
        }
        self.needs_redraw = true;
    }

    /// Adds the surfaces of one layer, from front to back, with their popups.
    pub fn push_layers(&self, output: &OutputModel, layer: Layer, items: &mut Vec<SceneItem>) {
        // The last one to come is in front.
        let entries = self.layers.iter().rev();
        for entry in entries.filter(|entry| entry.mapped && entry.layer == layer) {
            if entry.output.name() != output.name {
                continue;
            }
            let surface = entry.surface.wl_surface();
            let location = (entry.rect.x, entry.rect.y).into();
            self.push_popups(surface, location, None, items);
            items.push(SceneItem::Surface {
                surface: surface.clone(),
                location,
                clip: None,
                window: None,
                private: false,
            });
        }
    }

    /// The layer surface that takes all keys while it is there, such as a launcher.
    pub fn exclusive_layer(&self) -> Option<WlSurface> {
        [Layer::Overlay, Layer::Top].into_iter().find_map(|layer| {
            let mut entries = self.layers.iter().rev();
            let entry = entries.find(|entry| {
                entry.mapped
                    && entry.layer == layer
                    && cached(entry.surface.wl_surface()).keyboard_interactivity
                        == KeyboardInteractivity::Exclusive
            })?;
            Some(entry.surface.wl_surface().clone())
        })
    }

    /// Whether a layer surface can have the keyboard.
    pub fn layer_takes_keys(&self, surface: &WlSurface) -> bool {
        self.layer_entry(surface).is_some_and(|entry| {
            entry.mapped && cached(surface).keyboard_interactivity != KeyboardInteractivity::None
        })
    }
}

impl WlrLayerShellHandler for WaylandState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.protocols.layer_shell
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        output: Option<WlOutput>,
        layer: Layer,
        _namespace: String,
    ) {
        let Some(output) = self.output_for_client(output) else {
            surface.send_close();
            return;
        };
        // The size, the anchors and the reserved strip arrive with the first commit, and the
        // client waits for its configuration until then.
        self.layers.push(LayerEntry {
            surface,
            layer,
            output,
            rect: Rect::default(),
            committed: false,
            mapped: false,
        });
    }

    fn new_popup(&mut self, _parent: LayerSurface, popup: PopupSurface) {
        let positioner = popup.with_pending_state(|state| state.positioner);
        self.place_popup(&popup, positioner);
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        self.layers.retain(|entry| entry.surface != surface);
        self.arrange_layers();
    }
}

delegate_layer_shell!(WaylandState);
