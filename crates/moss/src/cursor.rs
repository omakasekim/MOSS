//! Cursor images: from an XCursor theme, or an arrow of its own where none is installed.

use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    input::pointer::CursorIcon,
    utils::{Logical, Point, Transform},
};
use std::{collections::HashMap, time::Duration};
use xcursor::parser::{parse_xcursor, Image};

/// One picture of a cursor.
#[derive(Debug, Clone)]
pub struct CursorFrame {
    pub buffer: MemoryRenderBuffer,
    pub hotspot: Point<f64, Logical>,
    delay: Duration,
}

/// All pictures of a cursor, which take turns if there are several.
#[derive(Debug)]
pub struct CursorImages(Vec<CursorFrame>);

impl CursorImages {
    pub fn is_animated(&self) -> bool {
        self.0.len() > 1
    }

    pub fn frame(&self, time: Duration) -> &CursorFrame {
        let total: Duration = self.0.iter().map(|frame| frame.delay).sum();
        if total.is_zero() {
            return &self.0[0];
        }
        let mut passed = Duration::from_millis((time.as_millis() % total.as_millis()) as u64);
        for frame in &self.0 {
            if passed < frame.delay {
                return frame;
            }
            passed -= frame.delay;
        }
        &self.0[0]
    }
}

pub struct CursorTheme {
    theme: xcursor::CursorTheme,
    size: u32,
    loaded: HashMap<(CursorIcon, i32), CursorImages>,
}

impl CursorTheme {
    pub fn new(name: &str, size: u32) -> Self {
        Self {
            theme: xcursor::CursorTheme::load(name),
            size,
            loaded: HashMap::new(),
        }
    }

    /// The pictures of a cursor for outputs with up to this scale.
    pub fn images(&mut self, icon: CursorIcon, scale: i32) -> &CursorImages {
        let scale = scale.max(1);
        let size = self.size.saturating_mul(scale as u32);
        let theme = &self.theme;
        self.loaded.entry((icon, scale)).or_insert_with(|| {
            load(theme, icon, size, scale)
                .or_else(|| load(theme, CursorIcon::Default, size, scale))
                .unwrap_or_else(|| arrow(size, scale))
        })
    }
}

fn picture(
    pixels: &[u8],
    (width, height): (u32, u32),
    (x, y): (u32, u32),
    scale: i32,
    delay: Duration,
) -> CursorFrame {
    CursorFrame {
        buffer: MemoryRenderBuffer::from_slice(
            pixels,
            Fourcc::Argb8888,
            (width as i32, height as i32),
            scale,
            Transform::Normal,
            None,
        ),
        hotspot: (
            f64::from(x) / f64::from(scale),
            f64::from(y) / f64::from(scale),
        )
            .into(),
        delay,
    }
}

fn load(
    theme: &xcursor::CursorTheme,
    icon: CursorIcon,
    size: u32,
    scale: i32,
) -> Option<CursorImages> {
    let mut names = std::iter::once(icon.name()).chain(icon.alt_names().iter().copied());
    let path = names.find_map(|name| theme.load_icon(name))?;
    let images = parse_xcursor(&std::fs::read(path).ok()?)?;
    let closest = images
        .iter()
        .min_by_key(|image| image.size.abs_diff(size))?
        .size;
    let usable = |image: &&Image| {
        let length = image.width as usize * image.height as usize * 4;
        image.size == closest && length > 0 && image.pixels_rgba.len() >= length
    };
    let frames: Vec<CursorFrame> = images
        .iter()
        .filter(usable)
        .map(|image| {
            picture(
                &image.pixels_rgba,
                (image.width, image.height),
                (image.xhot, image.yhot),
                scale,
                Duration::from_millis(image.delay.into()),
            )
        })
        .collect();
    (!frames.is_empty()).then_some(CursorImages(frames))
}

/// An arrow: `X` is black, `o` white, and the rest lets through what is below.
const ARROW: [&[u8; 12]; 19] = [
    b"X           ",
    b"XX          ",
    b"XoX         ",
    b"XooX        ",
    b"XoooX       ",
    b"XooooX      ",
    b"XoooooX     ",
    b"XooooooX    ",
    b"XoooooooX   ",
    b"XooooooooX  ",
    b"XoooooooooX ",
    b"XooooooXXXXX",
    b"XoooXooX    ",
    b"XooXXooX    ",
    b"XoX  XooX   ",
    b"XX   XooX   ",
    b"X     XooX  ",
    b"      XooX  ",
    b"       XX   ",
];

fn arrow(size: u32, scale: i32) -> CursorImages {
    let zoom = (size / 20).clamp(1, 32) as usize;
    let (width, height) = (ARROW[0].len() * zoom, ARROW.len() * zoom);
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            pixels.extend(match ARROW[y / zoom][x / zoom] {
                b'X' => [0, 0, 0, 255],
                b'o' => [255, 255, 255, 255],
                _ => [0, 0, 0, 0],
            });
        }
    }
    let size = (width as u32, height as u32);
    CursorImages(vec![picture(&pixels, size, (0, 0), scale, Duration::ZERO)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_is_a_cursor_without_any_theme() {
        let mut theme = CursorTheme::new("no such theme is installed", 24);
        for scale in [-1, 1, 2, 3] {
            for icon in [CursorIcon::Default, CursorIcon::Text] {
                let images = theme.images(icon, scale);
                images.frame(Duration::from_millis(12_345));
            }
        }
        assert!(!arrow(1, 1).is_animated());
        arrow(u32::MAX, 8);
    }

    #[test]
    fn animations_take_turns() {
        let still = arrow(24, 1).0.remove(0);
        let frame = |x: i32, delay: u64| CursorFrame {
            hotspot: (f64::from(x), 0.0).into(),
            delay: Duration::from_millis(delay),
            ..still.clone()
        };
        let images = CursorImages(vec![frame(1, 30), frame(2, 50)]);
        let shown = |time: u64| images.frame(Duration::from_millis(time)).hotspot.x as i32;
        assert_eq!([0, 29, 30, 79, 80, 110].map(shown), [1, 1, 2, 2, 1, 2]);
    }
}
