//! Turning the scene into something a renderer can draw, for the screen or for a screenshot.

use crate::{
    cursor::CursorTheme,
    handlers::wayland::{BorderLook, SceneItem, WaylandState},
    state::Rect,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{
                memory::MemoryRenderBufferRenderElement,
                solid::{SolidColorBuffer, SolidColorRenderElement},
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                utils::CropRenderElement,
                Kind,
            },
            gles::{GlesRenderer, GlesTexture},
            Bind, Color32F, ExportMem, Offscreen,
        },
    },
    desktop::utils::{
        send_frames_surface_tree, take_presentation_feedback_surface_tree,
        OutputPresentationFeedback,
    },
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    reexports::{
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback,
        wayland_server::{protocol::wl_surface::WlSurface, Resource},
    },
    render_elements,
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::compositor::with_states,
};
use std::{collections::HashMap, time::Duration};

render_elements! {
    pub Element<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Cropped=CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    Solid=SolidColorRenderElement,
    Cursor=MemoryRenderBufferRenderElement<GlesRenderer>,
}

/// What stands in for a private window in a screenshot.
const BLANK: Color32F = Color32F::new(0.1, 0.1, 0.12, 1.0);

/// Turns a position on the desktop into one on an output, in its pixels.
#[derive(Debug, Clone, Copy)]
struct Projection {
    origin: Point<i32, Logical>,
    scale: f64,
}

impl Projection {
    fn point(&self, point: Point<i32, Logical>) -> Point<i32, Physical> {
        let relative = point - self.origin;
        relative
            .to_f64()
            .to_physical(Scale::from(self.scale))
            .to_i32_round()
    }

    /// Rounds the edges and not the size, so that what touches keeps touching.
    fn rect(&self, rect: Rect) -> Rectangle<i32, Physical> {
        let start = self.point((rect.x, rect.y).into());
        let end = self.point((rect.right(), rect.bottom()).into());
        Rectangle::new(start, Size::from((end.x - start.x, end.y - start.y)))
    }
}

/// Keeps what has to stay the same from frame to frame, so that only changes are drawn.
pub struct Painter {
    cursors: CursorTheme,
    cursor_settings: crate::config::Cursor,
    /// The four sides of each window's border, on each output.
    borders: HashMap<(usize, String), [SolidColorBuffer; 4]>,
}

impl Painter {
    pub fn new(settings: &crate::config::Cursor) -> Self {
        let theme = match settings.theme.as_str() {
            "" => std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "default".into()),
            theme => theme.to_owned(),
        };
        Self {
            cursors: CursorTheme::new(&theme, settings.size),
            cursor_settings: settings.clone(),
            borders: HashMap::new(),
        }
    }

    /// Everything to draw on an output, from front to back.
    pub fn elements(
        &mut self,
        renderer: &mut GlesRenderer,
        state: &WaylandState,
        index: usize,
        output: &Output,
        for_screenshot: bool,
    ) -> Vec<Element> {
        if self.cursor_settings != state.config.cursor {
            *self = Self::new(&state.config.cursor);
        }
        let model = &state.layout.outputs[index];
        let projection = Projection {
            origin: (model.rect.x, model.rect.y).into(),
            scale: output.current_scale().fractional_scale(),
        };
        let mut elements = Vec::new();
        if !for_screenshot {
            self.push_cursor(renderer, state, model.rect, projection, &mut elements);
        }
        let mut seen = Vec::new();
        for item in state.scene(index) {
            match item {
                SceneItem::Surface {
                    clip,
                    private: true,
                    ..
                } if for_screenshot => {
                    // Menus of a private window are left out altogether.
                    if let Some(clip) = clip {
                        let mut blank = SolidColorBuffer::default();
                        elements.extend(solid(&mut blank, projection.rect(clip), BLANK));
                    }
                }
                SceneItem::Surface {
                    surface,
                    location,
                    clip,
                    ..
                } => {
                    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                        render_elements_from_surface_tree(
                            renderer,
                            &surface,
                            projection.point(location),
                            projection.scale,
                            1.0,
                            Kind::Unspecified,
                        );
                    match clip.map(|clip| projection.rect(clip)) {
                        None => elements.extend(surfaces.into_iter().map(Element::from)),
                        // A client can draw more than its window has room for.
                        Some(clip) => elements.extend(
                            surfaces
                                .into_iter()
                                .filter_map(|surface| {
                                    let scale = Scale::from(projection.scale);
                                    CropRenderElement::from_element(surface, scale, clip)
                                })
                                .map(Element::from),
                        ),
                    }
                }
                SceneItem::Border {
                    window,
                    inner,
                    look,
                } => {
                    let colors = &state.config.colors;
                    let color = match look {
                        BorderLook::Active => colors.border_active,
                        BorderLook::Inactive => colors.border_inactive,
                        BorderLook::Urgent => colors.border_urgent,
                    };
                    let color = Color32F::from(color.premultiplied());
                    let outer = projection.rect(inner.outset(state.layout.border_width));
                    let sides = border_sides(outer, projection.rect(inner));
                    let key = (index, window);
                    let buffers = self.borders.entry(key.clone()).or_default();
                    for (buffer, side) in buffers.iter_mut().zip(sides) {
                        elements.extend(solid(buffer, side, color));
                    }
                    seen.push(key);
                }
            }
        }
        if !for_screenshot {
            self.borders
                .retain(|key, _| key.0 != index || seen.contains(key));
        }
        elements
    }

    /// Whether the cursor changes by itself.
    pub fn is_animated(&mut self, state: &WaylandState, output: &Output) -> bool {
        match state.cursor {
            CursorImageStatus::Named(icon) => {
                let scale = output.current_scale().integer_scale();
                self.cursors.images(icon, scale).is_animated()
            }
            _ => false,
        }
    }

    fn push_cursor(
        &mut self,
        renderer: &mut GlesRenderer,
        state: &WaylandState,
        screen: Rect,
        projection: Projection,
        elements: &mut Vec<Element>,
    ) {
        let position = state.pointer.current_location();
        // A cursor near the edge reaches over to the next screen.
        const REACH: u32 = 128;
        if state.cursor_away || !screen.outset(REACH).contains(position.x, position.y) {
            return;
        }
        let relative = position - projection.origin.to_f64();
        let physical = relative.to_physical(Scale::from(projection.scale));
        match &state.cursor {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) if surface.is_alive() => {
                let hotspot = cursor_hotspot(surface).to_f64();
                let at = (relative - hotspot).to_physical(Scale::from(projection.scale));
                elements.extend(render_elements_from_surface_tree::<_, Element>(
                    renderer,
                    surface,
                    at.to_i32_round(),
                    projection.scale,
                    1.0,
                    Kind::Cursor,
                ));
            }
            named => {
                let icon = match named {
                    CursorImageStatus::Named(icon) => *icon,
                    _ => smithay::input::pointer::CursorIcon::Default,
                };
                let time = Duration::from(state.clock.now());
                // Made for the next whole scale and drawn a little smaller, if need be.
                let whole = projection.scale.ceil() as i32;
                let frame = self.cursors.images(icon, whole).frame(time);
                let at = (relative - frame.hotspot).to_physical(Scale::from(projection.scale));
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    at.to_i32_round::<i32>().to_f64(),
                    &frame.buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                ) {
                    Ok(element) => elements.push(element.into()),
                    Err(error) => eprintln!("moss: could not draw the cursor: {error}"),
                }
            }
        }
        if let Some(icon) = state.dnd_icon.as_ref().filter(|icon| icon.is_alive()) {
            elements.extend(render_elements_from_surface_tree::<_, Element>(
                renderer,
                icon,
                physical.to_i32_round(),
                projection.scale,
                1.0,
                Kind::Unspecified,
            ));
        }
    }
}

fn cursor_hotspot(surface: &WlSurface) -> Point<i32, Logical> {
    with_states(surface, |states| {
        let attributes = states.data_map.get::<CursorImageSurfaceData>();
        attributes
            .and_then(|attributes| attributes.lock().ok())
            .map_or((0, 0).into(), |attributes| attributes.hotspot)
    })
}

fn solid(
    buffer: &mut SolidColorBuffer,
    rect: Rectangle<i32, Physical>,
    color: Color32F,
) -> Option<Element> {
    if rect.is_empty() {
        return None;
    }
    buffer.update((rect.size.w, rect.size.h), color);
    let element =
        SolidColorRenderElement::from_buffer(buffer, rect.loc, 1.0, 1.0, Kind::Unspecified);
    Some(element.into())
}

/// The top, bottom, left, and right side of a border, without overlaps.
fn border_sides(
    outer: Rectangle<i32, Physical>,
    inner: Rectangle<i32, Physical>,
) -> [Rectangle<i32, Physical>; 4] {
    let (right, bottom) = (outer.loc.x + outer.size.w, outer.loc.y + outer.size.h);
    let (inner_right, inner_bottom) = (inner.loc.x + inner.size.w, inner.loc.y + inner.size.h);
    let rect = |x: i32, y: i32, to_x: i32, to_y: i32| {
        let size = Size::from(((to_x - x).max(0), (to_y - y).max(0)));
        Rectangle::new(Point::from((x, y)), size)
    };
    [
        rect(outer.loc.x, outer.loc.y, right, inner.loc.y),
        rect(outer.loc.x, inner_bottom, right, bottom),
        rect(outer.loc.x, inner.loc.y, inner.loc.x, inner_bottom),
        rect(inner_right, inner.loc.y, right, inner_bottom),
    ]
}

/// The colour behind everything. Behind a lock without a locker, it is black.
pub fn background(state: &WaylandState) -> Color32F {
    if state.lock.is_locked() {
        Color32F::BLACK
    } else {
        state.config.colors.background.premultiplied().into()
    }
}

impl WaylandState {
    /// The surfaces that an output shows, the cursor and a dragged icon included.
    fn surfaces_on(&self, index: usize) -> Vec<WlSurface> {
        let scene = self.scene(index).into_iter();
        let shown = scene.filter_map(|item| match item {
            SceneItem::Surface { surface, .. } => Some(surface),
            SceneItem::Border { .. } => None,
        });
        let cursor = match &self.cursor {
            CursorImageStatus::Surface(surface) => Some(surface.clone()),
            _ => None,
        };
        let extra = cursor.into_iter().chain(self.dnd_icon.clone());
        shown
            .chain(extra.filter(|surface| surface.is_alive()))
            .collect()
    }

    /// Tells the clients on an output that it is a good time to draw the next frame. Windows
    /// that are not on the screen do not hear of it and can rest.
    pub fn send_frames(&self, output: &Output) {
        let time = Duration::from(self.clock.now());
        for index in 0..self.layout.outputs.len() {
            if self.output(index) != Some(output) {
                continue;
            }
            for surface in self.surfaces_on(index) {
                send_frames_surface_tree(&surface, output, time, None, |_, _| Some(output.clone()));
            }
        }
    }

    /// Collects who wants to know when the frame that was just drawn is on the screen.
    pub fn take_feedback(&self, index: usize, output: &Output) -> OutputPresentationFeedback {
        let mut feedback = OutputPresentationFeedback::new(output);
        for surface in self.surfaces_on(index) {
            take_presentation_feedback_surface_tree(
                &surface,
                &mut feedback,
                |_, _| Some(output.clone()),
                |_, _| wp_presentation_feedback::Kind::empty(),
            );
        }
        feedback
    }
}

/// A picture with 4 bytes per pixel: red, green, blue, and one that means nothing.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Draws an output into memory, upright and without the cursor.
pub fn picture(
    renderer: &mut GlesRenderer,
    painter: &mut Painter,
    state: &WaylandState,
    index: usize,
) -> Result<Picture, String> {
    let failed = |what: &str| {
        let what = what.to_owned();
        move |error: smithay::backend::renderer::gles::GlesError| format!("{what}: {error}")
    };
    let output = state.output(index).ok_or("there is no screen")?.clone();
    let scale = output.current_scale().fractional_scale();
    let mode = output.current_mode().ok_or("the screen has no mode")?;
    let size = output.current_transform().transform_size(mode.size);
    let elements = painter.elements(renderer, state, index, &output, true);
    let buffer_size = Size::<i32, Buffer>::from((size.w, size.h));
    let mut texture: GlesTexture = renderer
        .create_buffer(Fourcc::Abgr8888, buffer_size)
        .map_err(failed("there is no memory for the picture"))?;
    let mut framebuffer = renderer
        .bind(&mut texture)
        .map_err(failed("could not draw into memory"))?;
    let mut tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
    tracker
        .render_output(renderer, &mut framebuffer, 0, &elements, background(state))
        .map_err(|error| format!("could not draw the picture: {error}"))?;
    let region = Rectangle::from_size(buffer_size);
    let mapping = renderer
        .copy_framebuffer(&framebuffer, region, Fourcc::Abgr8888)
        .map_err(failed("could not read the picture"))?;
    let pixels = renderer
        .map_texture(&mapping)
        .map_err(failed("could not read the picture"))?
        .to_vec();
    Ok(Picture {
        width: size.w as u32,
        height: size.h as u32,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borders_close_around_the_window_at_any_scale() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.3] {
            for x in 0..7 {
                let projection = Projection {
                    origin: (0, 0).into(),
                    scale,
                };
                let inner = Rect {
                    x: 10 + x,
                    y: 20 + x,
                    width: 101 + x as u32,
                    height: 53,
                };
                let outer = projection.rect(inner.outset(2));
                let hole = projection.rect(inner);
                let sides = border_sides(outer, hole);
                let area = |r: &Rectangle<i32, Physical>| i64::from(r.size.w) * i64::from(r.size.h);
                let covered: i64 = sides.iter().map(area).sum();
                assert_eq!(covered, area(&outer) - area(&hole), "{scale} {x}");
                for (i, a) in sides.iter().enumerate() {
                    assert!(!a.is_empty());
                    assert!(!a.overlaps(hole), "{scale} {x}");
                    assert!(sides[i + 1..].iter().all(|b| !a.overlaps(*b)));
                }
            }
        }
    }
}
