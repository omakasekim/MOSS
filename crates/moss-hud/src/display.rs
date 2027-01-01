//! What the bar says, and how it is painted.

use crate::{metrics::SystemMetrics, workspaces::Workspace};
use moss_ipc::PrivacyStatus;

/// The height of the bar, before it is scaled.
pub const HEIGHT: usize = 28;
/// The size of a dot of the font, before it is scaled.
const DOT: usize = 2;
const ADVANCE: usize = 6 * DOT;
const MARGIN: usize = 12;

/// Red, green, and blue.
type Color = [u8; 3];

const BACKGROUND: Color = [0x18, 0x1c, 0x24];
const TEXT: Color = [0xe9, 0xed, 0xf2];
const QUIET: Color = [0x8a, 0x93, 0xa3];
const WARNING: Color = [0xf3, 0x8b, 0xa8];
const ACCENT: Color = [0x89, 0xb4, 0xfa];
const URGENT: Color = [0xfa, 0xb3, 0x87];

/// Text in one colour. A label lies on a filled box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    text: String,
    color: Color,
    filled: bool,
}

impl Piece {
    fn new(text: impl Into<String>, color: Color) -> Self {
        Self {
            text: text.into(),
            color,
            filled: false,
        }
    }

    fn label(text: impl Into<String>, color: Color) -> Self {
        Self {
            filled: true,
            ..Self::new(text, color)
        }
    }
}

/// The three parts of the bar, from left to right.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Content {
    workspaces: Vec<Piece>,
    status: Vec<Piece>,
    /// The same as `status` in fewer letters, for narrow screens.
    short_status: Vec<Piece>,
    system: Vec<Piece>,
}

/// What the bar on one screen says. It names no window and shows no text that a program could
/// choose.
pub fn content(
    screen: Option<&str>,
    workspaces: &[Workspace],
    status: &PrivacyStatus,
    metrics: SystemMetrics,
    clock: &str,
) -> Content {
    Content {
        workspaces: describe_workspaces(screen, workspaces),
        status: describe_status(status, false),
        short_status: describe_status(status, true),
        system: vec![
            Piece::new(format!("CPU {}%", percent(metrics.cpu_percent)), TEXT),
            Piece::new(format!("MEM {}%", percent(metrics.memory_percent)), TEXT),
            Piece::new(clock, TEXT),
        ],
    }
}

/// The workspaces that are in use or on a screen.
fn describe_workspaces(screen: Option<&str>, workspaces: &[Workspace]) -> Vec<Piece> {
    let shown = workspaces
        .iter()
        .filter(|workspace| workspace.windows > 0 || workspace.output.is_some());
    shown
        .map(|workspace| {
            let number = workspace.id.to_string();
            let here = workspace.output.is_some() && workspace.output.as_deref() == screen;
            match (here, workspace.urgent) {
                (true, _) => Piece::label(number, ACCENT),
                (false, true) => Piece::label(number, URGENT),
                (false, false) if workspace.output.is_some() => Piece::new(number, TEXT),
                (false, false) => Piece::new(number, QUIET),
            }
        })
        .collect()
}

fn describe_status(status: &PrivacyStatus, short: bool) -> Vec<Piece> {
    let line = ["online", "offline"];
    let way = ["up", "down"];
    let parts = [
        ("NET", &status.network, line),
        ("PROXY", &status.proxy, way),
        ("TOR", &status.tor, way),
        ("MESH", &status.mesh, way),
        ("RADIO", &status.radio, way),
        ("KILL", &status.kill_switch, ["on", "off"]),
    ];
    parts
        .into_iter()
        .map(|(name, value, [good, bad])| {
            // Only these words can get to the screen, whatever a status file holds.
            if value == good {
                Piece::new(format!("{name} {}", good.to_ascii_uppercase()), TEXT)
            } else if value == bad {
                // A radio that is off is nothing to worry about.
                let color = if name == "RADIO" { TEXT } else { WARNING };
                Piece::new(format!("{name} {}", bad.to_ascii_uppercase()), color)
            } else if short {
                Piece::new(format!("{name} ?"), QUIET)
            } else {
                Piece::new(format!("{name} UNKNOWN"), QUIET)
            }
        })
        .collect()
}

fn percent(value: Option<u8>) -> String {
    value.map_or_else(|| "--".into(), |number| number.min(100).to_string())
}

/// The width of some pieces with so much space between them.
fn width_of(pieces: &[Piece], space: usize) -> usize {
    let text: usize = pieces
        .iter()
        .map(|piece| piece.text.chars().count() * ADVANCE)
        .sum();
    // The last letter needs no room after it.
    (text + pieces.len().saturating_sub(1) * space).saturating_sub(DOT)
}

/// Where each part starts, and the space between its pieces. Parts that find no room are left
/// out, those in the middle first.
struct Plan<'a> {
    parts: Vec<(&'a [Piece], usize, usize)>,
}

impl<'a> Plan<'a> {
    fn new(content: &'a Content, width: usize) -> Self {
        const NARROW: usize = ADVANCE;
        let mut parts = Vec::new();
        let mut left = MARGIN;
        let mut right = width.saturating_sub(MARGIN);
        if left + width_of(&content.workspaces, NARROW) <= right {
            parts.push((&content.workspaces[..], left, NARROW));
            left += width_of(&content.workspaces, NARROW) + 2 * ADVANCE;
        }
        let system = width_of(&content.system, 2 * ADVANCE);
        if left + system <= right {
            parts.push((&content.system[..], right - system, 2 * ADVANCE));
            right = (right - system).saturating_sub(2 * ADVANCE);
        }
        let choices = [
            (&content.status[..], 3 * ADVANCE),
            (&content.status[..], ADVANCE),
            (&content.short_status[..], 2 * ADVANCE),
            (&content.short_status[..], ADVANCE),
        ];
        let fits = |(pieces, space): &(&[Piece], usize)| left + width_of(pieces, *space) <= right;
        if let Some((pieces, space)) = choices.into_iter().find(fits) {
            let needed = width_of(pieces, space);
            let middle = width.saturating_sub(needed) / 2;
            parts.push((pieces, middle.clamp(left, right - needed), space));
        }
        Self { parts }
    }
}

struct Canvas<'a> {
    pixels: &'a mut [u8],
    width: usize,
    height: usize,
    scale: usize,
}

impl Canvas<'_> {
    /// Fills a box, given in unscaled pixels.
    fn fill(&mut self, x: usize, y: usize, width: usize, height: usize, color: Color) {
        // The format is a number, 0xAARRGGBB, in the byte order of Wayland.
        let [r, g, b] = color;
        let pixel = [b, g, r, 0xff];
        let end = |start: usize, length: usize, limit: usize| {
            (start.saturating_add(length) * self.scale).min(limit)
        };
        let (right, bottom) = (end(x, width, self.width), end(y, height, self.height));
        for row in (y * self.scale).min(bottom)..bottom {
            let start = (row * self.width + (x * self.scale).min(right)) * 4;
            let end = (row * self.width + right) * 4;
            for target in self.pixels[start..end].as_chunks_mut::<4>().0 {
                *target = pixel;
            }
        }
    }

    fn write(&mut self, piece: &Piece, x: usize, y: usize) {
        let mut color = piece.color;
        if piece.filled {
            let width = piece.text.chars().count() * ADVANCE;
            let (pad, over) = (DOT * 2, DOT * 3);
            self.fill(
                x.saturating_sub(pad),
                y.saturating_sub(over),
                width - DOT + 2 * pad,
                7 * DOT + 2 * over,
                color,
            );
            color = BACKGROUND;
        }
        for (index, character) in piece.text.chars().enumerate() {
            for (row, bits) in glyph(character).into_iter().enumerate() {
                for column in (0..5).filter(|column| bits & (1 << (4 - column)) != 0) {
                    let at = x + index * ADVANCE + column * DOT;
                    self.fill(at, y + row * DOT, DOT, DOT, color);
                }
            }
        }
    }
}

/// Paints the bar into a buffer of this many pixels. `scale` of them make one in each direction.
pub fn paint(pixels: &mut [u8], width: usize, height: usize, scale: usize, content: &Content) {
    let needed = width.saturating_mul(height).saturating_mul(4);
    if needed == 0 || scale == 0 || pixels.len() < needed {
        return;
    }
    let mut canvas = Canvas {
        pixels,
        width,
        height,
        scale,
    };
    let (width, height) = (width.div_ceil(scale), height.div_ceil(scale));
    canvas.fill(0, 0, width, height, BACKGROUND);
    let y = height.saturating_sub(7 * DOT) / 2;
    for (pieces, start, space) in Plan::new(content, width).parts {
        let mut x = start;
        for piece in pieces {
            canvas.write(piece, x, y);
            x += piece.text.chars().count() * ADVANCE + space;
        }
    }
}

fn glyph(character: char) -> [u8; 7] {
    match character {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'J' => [7, 2, 2, 2, 18, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 16, 30, 1, 1, 30],
        '6' => [14, 16, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 1, 14],
        '%' => [24, 25, 2, 4, 8, 19, 3],
        '-' => [0, 0, 0, 31, 0, 0, 0],
        ':' => [0, 4, 4, 0, 4, 4, 0],
        '?' => [14, 17, 1, 2, 4, 0, 4],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(value: &str) -> PrivacyStatus {
        PrivacyStatus {
            network: value.into(),
            proxy: value.into(),
            tor: value.into(),
            mesh: value.into(),
            radio: value.into(),
            kill_switch: value.into(),
        }
    }

    fn all_text(content: &Content) -> String {
        let parts = [
            &content.workspaces,
            &content.status,
            &content.short_status,
            &content.system,
        ];
        let pieces = parts.into_iter().flatten();
        let words: Vec<&str> = pieces.map(|piece| piece.text.as_str()).collect();
        words.join(" ")
    }

    fn workspace(id: u8, windows: usize, output: Option<&str>, urgent: bool) -> Workspace {
        Workspace {
            id,
            windows,
            output: output.map(str::to_owned),
            urgent,
        }
    }

    #[test]
    fn only_known_words_get_to_the_screen() {
        let metrics = SystemMetrics {
            cpu_percent: Some(7),
            memory_percent: Some(54),
        };
        let mut known = status("up");
        known.network = "online".into();
        known.tor = "down".into();
        known.kill_switch = "off".into();
        let text = all_text(&content(None, &[], &known, metrics, "12:30"));
        for part in [
            "CPU 7%",
            "MEM 54%",
            "NET ONLINE",
            "TOR DOWN",
            "KILL OFF",
            "12:30",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let strange = status("server.example");
        let text = all_text(&content(None, &[], &strange, metrics, "12:30"));
        assert!(text.contains("NET UNKNOWN") && text.contains("NET ?"));
        assert!(!text.to_lowercase().contains("example"), "{text}");
    }

    #[test]
    fn what_is_down_stands_out_and_what_is_unknown_does_not() {
        let mut mixed = status("down");
        mixed.proxy = "up".into();
        mixed.mesh = "unknown".into();
        let pieces = describe_status(&mixed, false);
        let color = |name: &str| {
            let found = pieces.iter().find(|piece| piece.text.starts_with(name));
            found.unwrap().color
        };
        assert_eq!(color("TOR"), WARNING);
        assert_eq!(color("PROXY"), TEXT);
        assert_eq!(color("MESH"), QUIET);
        assert_eq!(color("RADIO"), TEXT);
        // "down" is no word for the network, so nothing is known about it.
        assert_eq!(color("NET"), QUIET);
    }

    #[test]
    fn workspaces_in_use_are_listed() {
        let list = [
            workspace(1, 2, Some("DP-1"), false),
            workspace(2, 0, Some("DP-2"), false),
            workspace(3, 1, None, true),
            workspace(4, 0, None, false),
            workspace(5, 3, None, false),
        ];
        let pieces = describe_workspaces(Some("DP-1"), &list);
        assert_eq!(
            pieces,
            [
                Piece::label("1", ACCENT),
                Piece::new("2", TEXT),
                Piece::label("3", URGENT),
                Piece::new("5", QUIET),
            ]
        );
        // Without a name for the screen, none is taken for the one that is shown here.
        assert!(describe_workspaces(None, &list[3..])
            .iter()
            .all(|p| !p.filled));
    }

    #[test]
    fn the_parts_never_overlap_and_shrink_on_narrow_screens() {
        let list: Vec<Workspace> = (1..=9).map(|id| workspace(id, 1, None, false)).collect();
        let content = content(
            None,
            &list,
            &status("unknown"),
            SystemMetrics::unknown(),
            "SAT 02 JAN 12:30",
        );
        let mut shown = Vec::new();
        for width in 0..3000 {
            let plan = Plan::new(&content, width);
            let mut ranges: Vec<(usize, usize)> = plan
                .parts
                .iter()
                .map(|(pieces, start, space)| (*start, start + width_of(pieces, *space)))
                .collect();
            ranges.sort_unstable();
            assert!(ranges.iter().all(|(_, end)| *end + MARGIN <= width));
            assert!(
                ranges.windows(2).all(|pair| pair[0].1 < pair[1].0),
                "{width}"
            );
            shown.push(plan.parts.len());
        }
        assert_eq!((shown[0], shown[1280], shown[2999]), (0, 3, 3));
        assert!(shown.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn colours_are_written_in_the_order_of_the_format() {
        let content = content(
            None,
            &[],
            &status("unknown"),
            SystemMetrics::unknown(),
            "12:30",
        );
        for scale in [1, 2, 3] {
            let (width, height) = (1280 * scale, HEIGHT * scale);
            let mut pixels = vec![0; width * height * 4];
            paint(&mut pixels, width, height, scale, &content);
            let pixels = pixels.as_chunks::<4>().0;
            // Blue comes first.
            assert_eq!(pixels[0], [0x24, 0x1c, 0x18, 0xff]);
            assert!(pixels.contains(&[0xf2, 0xed, 0xe9, 0xff]));
            assert!(!pixels.contains(&[0; 4]));
        }
    }

    #[test]
    fn a_buffer_that_is_too_small_is_left_alone() {
        let mut pixels = vec![0; 8];
        paint(&mut pixels, 320, 28, 1, &Content::default());
        assert_eq!(pixels, [0; 8]);
        // Odd sizes at the edge of a scaled buffer.
        let mut pixels = vec![0; 33 * 5 * 4];
        paint(&mut pixels, 33, 5, 2, &Content::default());
        assert!(pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 0xff));
    }
}
