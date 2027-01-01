//! Where things go on the screen: rectangles, the tiling layouts, and layer surfaces.

use moss_ipc::{Direction, Layout};
use std::collections::BTreeMap;

/// A rectangle in logical pixels, the unit that clients and the layouts use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// The first column to the right of the rectangle.
    pub fn right(&self) -> i32 {
        self.x.saturating_add_unsigned(self.width)
    }

    /// The first row below the rectangle.
    pub fn bottom(&self) -> i32 {
        self.y.saturating_add_unsigned(self.height)
    }

    pub fn center(&self) -> (i32, i32) {
        (
            self.x.saturating_add_unsigned(self.width / 2),
            self.y.saturating_add_unsigned(self.height / 2),
        )
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= f64::from(self.x)
            && y >= f64::from(self.y)
            && x < f64::from(self.right())
            && y < f64::from(self.bottom())
    }

    pub fn overlaps(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// The rectangle without a strip of this width along each edge.
    pub fn inset(&self, amount: u32) -> Rect {
        let twice = amount.saturating_mul(2);
        Rect {
            x: self.x.saturating_add_unsigned(amount),
            y: self.y.saturating_add_unsigned(amount),
            width: self.width.saturating_sub(twice),
            height: self.height.saturating_sub(twice),
        }
    }

    /// The rectangle with a strip of this width added along each edge.
    pub fn outset(&self, amount: u32) -> Rect {
        let twice = amount.saturating_mul(2);
        Rect {
            x: self.x.saturating_sub_unsigned(amount),
            y: self.y.saturating_sub_unsigned(amount),
            width: self.width.saturating_add(twice),
            height: self.height.saturating_add(twice),
        }
    }

    /// A rectangle of this size in the middle of this one.
    pub fn centered(&self, width: u32, height: u32) -> Rect {
        let offset = |outer: u32, inner: u32| (i64::from(outer) - i64::from(inner)) / 2;
        Rect {
            x: self.x.saturating_add(offset(self.width, width) as i32),
            y: self.y.saturating_add(offset(self.height, height) as i32),
            width,
            height,
        }
    }

    /// Moves the rectangle as little as possible, so that enough of it lies within `area` to
    /// take hold of it there. The top edge always stays within.
    pub fn reachable_in(&self, area: Rect) -> Rect {
        const GRIP: u32 = 48;
        let grip = |length: u32| GRIP.min(length) as i32;
        let low = area.x.saturating_sub_unsigned(self.width) + grip(self.width);
        let high = area.right() - grip(self.width);
        let lowest = area.bottom() - grip(self.height).min(grip(area.height));
        Rect {
            x: self.x.clamp(low.min(high), high.max(low)),
            y: self.y.clamp(area.y, lowest.max(area.y)),
            ..*self
        }
    }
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

impl Reserved {
    /// The output without the strips that bars have reserved.
    pub fn remaining(&self, output: Rect) -> Rect {
        let left = self.left.min(output.width);
        let top = self.top.min(output.height);
        Rect {
            x: output.x.saturating_add_unsigned(left),
            y: output.y.saturating_add_unsigned(top),
            width: (output.width - left).saturating_sub(self.right),
            height: (output.height - top).saturating_sub(self.bottom),
        }
    }
}

/// What a layer-shell client asked for: a size (0 means as large as possible), the edges it
/// is attached to, its distance from them, and the depth of the strip it reserves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(not(feature = "smithay-backend"), allow(dead_code))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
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

#[cfg_attr(not(feature = "smithay-backend"), allow(dead_code))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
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

/// An edge of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    fn is_vertical_line(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Whether the edge comes after the window, going right or down.
    fn is_far(self) -> bool {
        matches!(self, Self::Right | Self::Bottom)
    }
}

/// Shares of the space are kept in ten-thousandths, so that the defaults divide exactly.
const WHOLE: u32 = 10_000;
const HALF: u32 = WHOLE / 2;
/// What resizing leaves to either side, in pixels, as long as there is that much.
const SMALLEST: u32 = 48;

/// How the tiled windows of a workspace share the space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Splits {
    /// The first half's share of each bsp split that is not even. The whole area is split 1;
    /// the halves of split `n` are `2n` and `2n + 1`.
    bsp: BTreeMap<u32, u32>,
    master: u32,
    /// The weights of the windows next to the master window that are not the default.
    stack: BTreeMap<usize, u32>,
}

impl Default for Splits {
    fn default() -> Self {
        Self {
            bsp: BTreeMap::new(),
            master: WHOLE * 3 / 5,
            stack: BTreeMap::new(),
        }
    }
}

fn share(length: u32, part: u64, whole: u64) -> u32 {
    (u64::from(length) * part / whole.max(1)) as u32
}

/// The length of the first of two parts. A share that suited a larger space still leaves
/// something to either part of a smaller one.
fn first_part(length: u32, part: u32) -> u32 {
    let least = SMALLEST.min(length / 2);
    share(length, part.into(), WHOLE.into()).clamp(least, length - least)
}

impl Splits {
    fn bsp(&self, split: u32) -> u32 {
        self.bsp.get(&split).copied().unwrap_or(HALF)
    }

    fn weight(&self, index: usize) -> u64 {
        u64::from(self.stack.get(&index).copied().unwrap_or(WHOLE))
    }

    /// Moves one edge of a tiled window by `delta` pixels, right or down if positive. The
    /// windows on the other side of the edge give or take the space. Returns whether there is
    /// such an edge: the outermost ones do not move.
    pub fn move_edge(&mut self, tiling: &Tiling, index: usize, edge: Edge, delta: i32) -> bool {
        if index >= tiling.count || tiling.count < 2 {
            return false;
        }
        match tiling.layout {
            Layout::Bsp => self.move_bsp_edge(tiling, index, edge, delta),
            Layout::MasterStack => self.move_stack_edge(tiling, index, edge, delta),
            Layout::Floating | Layout::Monocle => false,
        }
    }

    fn move_bsp_edge(&mut self, tiling: &Tiling, index: usize, edge: Edge, delta: i32) -> bool {
        // Of all splits around the window, the innermost one on that side is the edge.
        let mut found = None;
        let (mut split, mut index, mut count) = (1u32, index, tiling.count);
        let mut size = [tiling.area.width, tiling.area.height];
        let mut horizontal = true;
        while count > 1 {
            let axis = usize::from(!horizontal);
            let first = count.div_ceil(2);
            let in_first = index < first;
            if horizontal == edge.is_vertical_line() && in_first == edge.is_far() {
                found = Some((split, size[axis]));
            }
            let length = first_part(size[axis], self.bsp(split));
            size[axis] = if in_first {
                length
            } else {
                size[axis] - length
            };
            (split, index, count) = if in_first {
                (split.saturating_mul(2), index, first)
            } else {
                (split.saturating_mul(2) + 1, index - first, count - first)
            };
            horizontal = !horizontal;
        }
        let Some((split, length)) = found else {
            return false;
        };
        let moved = moved_share(self.bsp(split), length, delta);
        self.bsp.insert(split, moved);
        true
    }

    fn move_stack_edge(&mut self, tiling: &Tiling, index: usize, edge: Edge, delta: i32) -> bool {
        match (index, edge) {
            (0, Edge::Right) | (1.., Edge::Left) => {
                self.master = moved_share(self.master, tiling.area.width, delta);
                true
            }
            (1.., Edge::Top | Edge::Bottom) => {
                // The windows in the stack count from 0.
                let above = if edge == Edge::Bottom {
                    index - 1
                } else if index > 1 {
                    index - 2
                } else {
                    return false;
                };
                if above + 2 > tiling.count - 1 {
                    return false;
                }
                let total: u64 = (0..tiling.count - 1).map(|i| self.weight(i)).sum();
                let both = self.weight(above) + self.weight(above + 1);
                let height = u64::from(tiling.area.height.max(1));
                let change = i64::from(delta) * total as i64 / height as i64;
                let least = (u64::from(SMALLEST) * total / height).clamp(1, both / 2) as i64;
                let most = both as i64 - least;
                let upper = (self.weight(above) as i64 + change).clamp(least, most);
                self.stack.insert(above, upper as u32);
                self.stack.insert(above + 1, (both as i64 - upper) as u32);
                true
            }
            _ => false,
        }
    }
}

/// The share of `length` after its end has moved by `delta` pixels.
fn moved_share(current: u32, length: u32, delta: i32) -> u32 {
    let in_shares = |pixels: i64| pixels * i64::from(WHOLE) / i64::from(length.max(1));
    let least = in_shares(SMALLEST.into()).min(HALF.into());
    let moved = i64::from(current) + in_shares(delta.into());
    moved.clamp(least, i64::from(WHOLE) - least) as u32
}

/// What a tiled workspace looks like: the space, the number of windows, and the layout.
#[derive(Debug, Clone)]
pub struct Tiling {
    pub area: Rect,
    pub count: usize,
    pub layout: Layout,
    pub gap: u32,
}

impl Tiling {
    /// The place of each window, in order.
    pub fn rects(&self, splits: &Splits) -> Vec<Rect> {
        let Self {
            area, count, gap, ..
        } = *self;
        if count == 0 {
            return Vec::new();
        }
        match self.layout {
            Layout::Monocle | Layout::Floating => vec![area; count],
            _ if count == 1 => vec![area],
            Layout::MasterStack => master_stack(area, count, gap, splits),
            Layout::Bsp => {
                let mut out = Vec::with_capacity(count);
                split_bsp(area, count, gap, true, splits, 1, &mut out);
                out
            }
        }
    }
}

/// What the windows before and after a gap give up for it.
fn halves(gap: u32) -> (u32, u32) {
    (gap / 2, gap - gap / 2)
}

fn master_stack(area: Rect, count: usize, gap: u32, splits: &Splits) -> Vec<Rect> {
    let (before, after) = halves(gap);
    let master_width = first_part(area.width, splits.master);
    let mut rects = vec![Rect {
        width: master_width.saturating_sub(before),
        ..area
    }];
    let x = area.x.saturating_add_unsigned(master_width + after);
    let width = (area.width - master_width).saturating_sub(after);
    let stacked = count - 1;
    let total: u64 = (0..stacked).map(|i| splits.weight(i)).sum();
    let mut passed = 0;
    for i in 0..stacked {
        let start = share(area.height, passed, total);
        passed += splits.weight(i);
        let end = share(area.height, passed, total);
        // The gap belongs between the windows, not around the stack, which would put its
        // outer edges out of line with the master window.
        let above = if i > 0 { after } else { 0 };
        let below = if i + 1 < stacked { before } else { 0 };
        rects.push(Rect {
            x,
            y: area.y.saturating_add_unsigned(start + above),
            width,
            height: (end - start).saturating_sub(above + below),
        });
    }
    rects
}

fn split_bsp(
    area: Rect,
    count: usize,
    gap: u32,
    horizontal: bool,
    splits: &Splits,
    split: u32,
    out: &mut Vec<Rect>,
) {
    if count == 1 {
        out.push(area);
        return;
    }
    let first_count = count.div_ceil(2);
    let ratio = splits.bsp(split);
    let (before, after) = halves(gap);
    let (first, second) = if horizontal {
        let length = first_part(area.width, ratio);
        (
            Rect {
                width: length.saturating_sub(before),
                ..area
            },
            Rect {
                x: area.x.saturating_add_unsigned(length + after),
                width: (area.width - length).saturating_sub(after),
                ..area
            },
        )
    } else {
        let length = first_part(area.height, ratio);
        (
            Rect {
                height: length.saturating_sub(before),
                ..area
            },
            Rect {
                y: area.y.saturating_add_unsigned(length + after),
                height: (area.height - length).saturating_sub(after),
                ..area
            },
        )
    };
    let child = split.saturating_mul(2);
    split_bsp(first, first_count, gap, !horizontal, splits, child, out);
    split_bsp(
        second,
        count - first_count,
        gap,
        !horizontal,
        splits,
        child.saturating_add(1),
        out,
    );
}

/// The candidate that lies next in a direction, seen from a rectangle.
pub fn nearest<T>(
    from: Rect,
    direction: &Direction,
    candidates: impl IntoIterator<Item = (T, Rect)>,
) -> Option<T> {
    let (cx, cy) = from.center();
    candidates
        .into_iter()
        .filter_map(|(item, rect)| {
            let (x, y) = rect.center();
            let ahead = match direction {
                Direction::Left => x < cx,
                Direction::Right => x > cx,
                Direction::Up => y < cy,
                Direction::Down => y > cy,
            };
            let distance = i64::from(x.abs_diff(cx)) + i64::from(y.abs_diff(cy));
            ahead.then_some((item, distance))
        })
        .min_by_key(|(_, distance)| *distance)
        .map(|(item, _)| item)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 10,
        y: 30,
        width: 1900,
        height: 1000,
    };

    fn tiling(layout: Layout, count: usize, gap: u32) -> Tiling {
        Tiling {
            area: AREA,
            count,
            layout,
            gap,
        }
    }

    fn assert_apart_and_filling(rects: &[Rect], gap: u32, what: &str) {
        // Together the windows reach every edge of the area.
        assert_eq!(rects.iter().map(|r| r.x).min(), Some(AREA.x), "{what}");
        assert_eq!(rects.iter().map(|r| r.y).min(), Some(AREA.y), "{what}");
        let right = rects.iter().map(Rect::right).max();
        assert_eq!(right, Some(AREA.right()), "{what}");
        let bottom = rects.iter().map(Rect::bottom).max();
        assert_eq!(bottom, Some(AREA.bottom()), "{what}");
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let dx = (b.x - a.right()).max(a.x - b.right());
                let dy = (b.y - a.bottom()).max(a.y - b.bottom());
                assert!(dx.max(dy) >= gap as i32, "{what}: {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn bsp_and_master_stack_produce_expected_count_and_nonnegative_sizes() {
        for layout in [Layout::Bsp, Layout::MasterStack] {
            let result = tiling(layout, 4, 8).rects(&Splits::default());
            assert_eq!(result.len(), 4);
            assert!(result.iter().all(|r| r.width > 0 && r.height > 0));
        }
    }

    #[test]
    fn tiled_windows_stay_apart_and_inside_the_area() {
        for layout in [Layout::Bsp, Layout::MasterStack] {
            for count in 1..=12 {
                for gap in [0, 1, 5, 8, 20] {
                    let rects = tiling(layout.clone(), count, gap).rects(&Splits::default());
                    assert_eq!(rects.len(), count);
                    assert_apart_and_filling(&rects, gap, &format!("{layout:?} {count} {gap}"));
                }
            }
        }
    }

    #[test]
    fn moving_an_edge_moves_it_by_that_much_and_keeps_the_tiling_whole() {
        for layout in [Layout::Bsp, Layout::MasterStack] {
            for count in 2..=7 {
                let tiling = tiling(layout.clone(), count, 8);
                let before = tiling.rects(&Splits::default());
                for index in 0..count {
                    for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
                        let position = |r: &Rect| match edge {
                            Edge::Left => r.x,
                            Edge::Right => r.right(),
                            Edge::Top => r.y,
                            Edge::Bottom => r.bottom(),
                        };
                        let outermost = match edge {
                            Edge::Left => position(&before[index]) == AREA.x,
                            Edge::Right => position(&before[index]) == AREA.right(),
                            Edge::Top => position(&before[index]) == AREA.y,
                            Edge::Bottom => position(&before[index]) == AREA.bottom(),
                        };
                        let mut splits = Splits::default();
                        let what = format!("{layout:?} {count} {index} {edge:?}");
                        assert_eq!(
                            splits.move_edge(&tiling, index, edge, 37),
                            !outermost,
                            "{what}"
                        );
                        let after = tiling.rects(&splits);
                        let moved = position(&after[index]) - position(&before[index]);
                        let expected = if outermost { 0 } else { 37 };
                        assert!((moved - expected).abs() <= 1, "{what}: {moved}");
                        assert_apart_and_filling(&after, 8, &what);
                    }
                }
            }
        }
    }

    #[test]
    fn an_edge_dragged_far_away_leaves_room_on_both_sides() {
        for layout in [Layout::Bsp, Layout::MasterStack] {
            for delta in [i32::MIN, -100_000, 100_000, i32::MAX] {
                let tiling = tiling(layout.clone(), 5, 8);
                let mut splits = Splits::default();
                for index in 0..5 {
                    for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
                        splits.move_edge(&tiling, index, edge, delta);
                    }
                }
                let rects = tiling.rects(&splits);
                assert!(
                    rects.iter().all(|r| r.width > 0 && r.height > 0),
                    "{rects:?}"
                );
                assert_apart_and_filling(&rects, 8, &format!("{layout:?} {delta}"));
            }
        }
        let mut splits = Splits::default();
        assert!(!splits.move_edge(&tiling(Layout::Monocle, 3, 8), 1, Edge::Left, 10));
        assert!(!splits.move_edge(&tiling(Layout::Bsp, 3, 8), 7, Edge::Left, 10));
        assert_eq!(splits, Splits::default());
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
        let all = Reserved {
            top: u32::MAX,
            bottom: u32::MAX,
            left: u32::MAX,
            right: u32::MAX,
        };
        assert_eq!(all.remaining(output).width, 0);
    }

    #[test]
    fn a_rectangle_out_of_reach_is_brought_back() {
        let area = Rect {
            x: 0,
            y: 28,
            width: 1000,
            height: 700,
        };
        let window = Rect {
            x: 100,
            y: 100,
            width: 300,
            height: 200,
        };
        assert_eq!(window.reachable_in(area), window);
        for (x, y) in [
            (i32::MIN, i32::MIN),
            (i32::MAX, i32::MAX),
            (-5000, 9000),
            (5000, -9000),
        ] {
            let back = Rect { x, y, ..window }.reachable_in(area);
            assert!(back.overlaps(&area), "{back:?}");
            assert!(back.y >= area.y, "{back:?}");
        }
        // Even if the window or the area is tiny.
        let tiny = Rect {
            width: 1,
            height: 1,
            ..window
        };
        tiny.reachable_in(Rect::default());
        window.reachable_in(Rect::default());
    }
}
