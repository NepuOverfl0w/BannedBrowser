//! Grid containers (CSS Grid Layout 2). Not done: subgrids, and rows and columns in vertical text.

pub mod place;
pub mod tracks;

use std::rc::Rc;

use bb_style::grid::{Count, Grid, Item, Line, Names, TrackList, TrackSize, Tracks, UsedTracks, MOST};
use bb_style::{Align, Alignment, ComputedStyle, Overflow, Position, LP, LPA};

use self::place::{auto_place, Area, Explicit, Place};
use self::tracks::{gaps_before, Contributions, Max, Min, Sizing, Space, Spanned, Track};
use crate::block::{lpa, percent_high, Bfc, Layout};
use crate::tree::{BoxId, BoxKind, Control, Replaced};

/// What a grid came out as, for what refers to it later.
#[derive(Debug)]
pub struct Info {
    pub tracks: UsedTracks,
    explicit: [Explicit; 2],
    /// The first track (or line) of each axis.
    first: [i32; 2],
    /// Where each track begins and ends, from the start of the content box.
    at: [Vec<(f32, f32)>; 2],
}

/// The columns or rows of a grid while they are being laid out.
struct Axis {
    explicit: Explicit,
    /// The explicit tracks, then what implicit ones are like.
    sizes: Vec<TrackSize<LP>>,
    auto: Vec<TrackSize<LP>>,
    /// Those that `auto-fit` made.
    fitted: std::ops::Range<usize>,
    first: i32,
    last: i32,
    /// Those of `first..last` that `auto-fit` leaves out.
    empty: Vec<bool>,
}

struct GridItem {
    id: BoxId,
    area: Area,
}

/// The width or height that a list of tracks is to fill, if known, and the most and least there is.
#[derive(Debug, Clone, Copy, Default)]
struct Room {
    size: Option<f32>,
    most: Option<f32>,
    least: Option<f32>,
}

/// §7.2.3.2 "Repeat-to-fill": how often tracks that take `each` are repeated beside others that take
/// `others`, both with a gap for each track.
fn repetitions(each: f32, others: f32, gap: f32, room: Room) -> usize {
    let fits = |space: f32| ((space + gap - others) / each.max(1.0) + 1e-3).floor();
    let n = match room {
        Room { size: Some(v), .. } | Room { size: None, most: Some(v), .. } => fits(v),
        Room { least: Some(v), .. } => ((v + gap - others) / each.max(1.0) - 1e-3).ceil(),
        _ => 1.0,
    };
    (n.max(1.0) as usize).min(MOST as usize)
}

/// The tracks that a list stands for, with the names of the lines, and those of `auto-fit`.
fn expand(
    list: &TrackList<LP>,
    gap: f32,
    room: Room,
) -> (Vec<TrackSize<LP>>, Vec<Names>, std::ops::Range<usize>) {
    let (mut sizes, mut names, mut fitted) = (Vec::new(), vec![Names::new()], 0..0);
    let base = room.size;
    // (These have a fixed size, as a minimum or a maximum.)
    let one = |t: &TrackSize<LP>| {
        let t = Track::new(t, base);
        let (min, max) = (t.min, t.max);
        let size = match (min, max) {
            (Min::Fixed(a), Max::Fixed(b)) => a.max(b),
            (Min::Fixed(v), _) | (_, Max::Fixed(v)) => v,
            _ => 0.0,
        };
        size + gap
    };
    let others: f32 = list
        .items
        .iter()
        .map(|i| match i {
            Item::Track(t) => one(t),
            Item::Repeat(Count::Times(n), of) => of.items.iter().map(one).sum::<f32>() * f32::from(*n),
            Item::Repeat(..) => 0.0,
        })
        .sum();
    for (i, item) in list.items.iter().enumerate() {
        if let Some(n) = names.last_mut() {
            n.extend(list.names[i].iter().cloned());
        }
        match item {
            Item::Track(t) => {
                sizes.push(t.clone());
                names.push(Names::new());
            }
            Item::Repeat(count, of) => {
                let n = match count {
                    Count::Times(n) => usize::from(*n),
                    _ => repetitions(of.items.iter().map(one).sum(), others, gap, room),
                };
                let from = sizes.len();
                for _ in 0..n {
                    if sizes.len() > MOST as usize {
                        break;
                    }
                    for (t, before) in of.items.iter().zip(&of.names) {
                        if let Some(n) = names.last_mut() {
                            n.extend(before.iter().cloned());
                        }
                        sizes.push(t.clone());
                        names.push(Names::new());
                    }
                    if let (Some(n), Some(after)) = (names.last_mut(), of.names.last()) {
                        n.extend(after.iter().cloned());
                    }
                }
                if *count == Count::AutoFit {
                    fitted = from..sizes.len();
                }
            }
        }
    }
    if let (Some(n), Some(last)) = (names.last_mut(), list.names.get(list.items.len())) {
        n.extend(last.iter().cloned());
    }
    (sizes, names, fitted)
}

impl Axis {
    fn new(g: &Grid, axis: usize, gap: f32, room: Room) -> Axis {
        let (list, auto) = if axis == 0 { (&g.columns, &g.auto_columns) } else { (&g.rows, &g.auto_rows) };
        let (mut sizes, mut names, fitted) = expand(list, gap, room);
        sizes.truncate(MOST as usize);
        names.truncate(sizes.len() + 1);
        let explicit = Explicit::new(names, g.areas.as_ref(), axis);
        let last = explicit.count as i32;
        Axis { explicit, sizes, auto: auto.clone(), fitted, first: 0, last, empty: Vec::new() }
    }

    /// Make it hold these items.
    fn cover(&mut self, items: &[GridItem], axis: usize) {
        for i in items {
            self.first = self.first.min(i.area[axis].0);
            self.last = self.last.max(i.area[axis].1);
        }
        self.empty = vec![false; (self.last - self.first) as usize];
        let base = -self.first as usize;
        for t in self.fitted.clone() {
            self.empty[base + t] = true;
        }
        if self.fitted.is_empty() {
            return;
        }
        for i in items {
            let there = self.spanned(i.area[axis]);
            self.empty[there].fill(false);
        }
    }

    fn spanned(&self, (from, to): (i32, i32)) -> std::ops::Range<usize> {
        (from - self.first) as usize..(to - self.first) as usize
    }

    /// The tracks, before they are sized.
    fn tracks(&self, size: Option<f32>) -> Vec<Track> {
        let n = self.auto.len() as i32;
        (self.first..self.last)
            .zip(&self.empty)
            .map(|(i, empty)| {
                if *empty {
                    return Track::nothing();
                }
                // (Tracks that only areas make are explicit, but have the size of implicit ones.)
                let of = match usize::try_from(i).ok().and_then(|i| self.sizes.get(i)) {
                    Some(t) => t,
                    None if i < 0 => &self.auto[i.rem_euclid(n) as usize],
                    None => &self.auto[(i - self.sizes.len() as i32).rem_euclid(n) as usize],
                };
                Track::new(of, size)
            })
            .collect()
    }

    /// Whether any size of the tracks depends on that of the container.
    fn has_percent(&self) -> bool {
        use bb_style::grid::Breadth;
        let of = |b: &Breadth<LP>| matches!(b, Breadth::Length(l) if l.has_percent());
        self.sizes.iter().chain(&self.auto).any(|t| match t {
            TrackSize::One(b) => of(b),
            TrackSize::MinMax(a, b) => of(a) || of(b),
            TrackSize::FitContent(l) => l.has_percent(),
        })
    }

    /// Lines with their names and the sizes between them, where it isn't all implicit.
    fn used(&self, tracks: &[Track]) -> Tracks<f32> {
        let names = (self.first..=self.last)
            .map(|i| usize::try_from(i).ok().and_then(|i| self.explicit.names.get(i)).cloned())
            .map(|n| n.unwrap_or_default())
            .collect();
        Tracks { names, items: tracks.iter().map(|t| t.base).collect() }
    }
}

/// Where tracks are in `size`, from its start: CSS Box Alignment 3 §5 "Content Distribution". Each
/// begins and ends somewhere.
fn distribute(tracks: &[Track], gap: f32, size: f32, how: Alignment, rtl: bool) -> Vec<(f32, f32)> {
    let gaps = gaps_before(tracks);
    let n = tracks.iter().filter(|t| !t.collapsed).count() as f32;
    let used = tracks.iter().map(|t| t.base).sum::<f32>() + gaps.iter().filter(|g| **g).count() as f32 * gap;
    let free = size - used;
    let (start, between) = match how.at {
        Align::End | Align::FlexEnd if free >= 0.0 || how.safe != Some(true) => (free, 0.0),
        Align::Left | Align::Right if free >= 0.0 || how.safe != Some(true) => {
            (if (how.at == Align::Right) != rtl { free } else { 0.0 }, 0.0)
        }
        Align::Center if free >= 0.0 || how.safe != Some(true) => (free / 2.0, 0.0),
        Align::LastBaseline => (free.max(0.0), 0.0),
        Align::SpaceBetween if free > 0.0 && n > 1.0 => (0.0, free / (n - 1.0)),
        Align::SpaceAround if free > 0.0 && n > 0.0 => (free / n / 2.0, free / n),
        Align::SpaceEvenly if free > 0.0 => (free / (n + 1.0), free / (n + 1.0)),
        _ => (0.0, 0.0),
    };
    let mut at = start;
    tracks
        .iter()
        .zip(gaps)
        .map(|(t, spaced)| {
            if spaced {
                at += gap + between;
            }
            let from = at;
            at += t.base;
            (from, at)
        })
        .collect()
}

/// How far something is from the start of the room it is in, `free` wider than it. `rtl` is the
/// direction of the container, and of what is in it.
pub fn offset(free: f32, how: Alignment, rtl: (bool, bool)) -> f32 {
    let same = rtl.0 == rtl.1;
    let v = match how.at {
        Align::End | Align::FlexEnd | Align::LastBaseline => free,
        Align::Center => free / 2.0,
        Align::SelfEnd if same => free,
        Align::SelfStart if !same => free,
        Align::Left if rtl.0 => free,
        Align::Right if !rtl.0 => free,
        _ => 0.0,
    };
    if how.safe == Some(true) {
        v.max(0.0)
    } else {
        v
    }
}

/// How item `s` is aligned along an axis: `auto` is what the container says.
pub fn self_alignment(s: &ComputedStyle, container: &ComputedStyle, axis: usize) -> Alignment {
    let (own, items) = match axis {
        0 => (s.justify_self, container.justify_items),
        _ => (s.align_self, container.align_items),
    };
    if own.at == Align::Auto {
        items
    } else {
        own
    }
}

impl Layout<'_> {
    /// Whether item `k` fills its area along an axis, if nothing else says how big it is.
    fn stretches(&self, k: BoxId, container: BoxId, axis: usize) -> bool {
        let b = &self.tree.boxes[k];
        let s = &b.style;
        let how = self_alignment(s, &self.tree.boxes[container].style, axis).at;
        let (margins, fit) = match axis {
            0 => ([&s.margin[3], &s.margin[1]], s.fit_width.is_some()),
            _ => ([&s.margin[0], &s.margin[2]], s.fit_height.is_some()),
        };
        // (§6.2: what has a natural size keeps that, unless it is told to stretch.)
        let natural = match &b.kind {
            BoxKind::Replaced(Replaced::Control(Control::Checkbox { .. })) => true,
            BoxKind::Replaced(Replaced::Control(_)) => false,
            BoxKind::Replaced(_) => true,
            _ => false,
        };
        (how == Align::Stretch || how == Align::Normal && !natural)
            && !fit
            && margins.iter().all(|m| !m.is_auto())
    }

    /// How high item `k` is stretched to be in an area `h` high, if it is. Its margins have been set.
    fn stretched(&self, k: BoxId, container: BoxId, h: f32) -> Option<f32> {
        // (§6.2: `normal` leaves the height to a ratio.)
        let explicit =
            self_alignment(self.style(k), &self.tree.boxes[container].style, 1).at != Align::Normal;
        let stretches = self.style(k).height.is_auto()
            && self.stretches(k, container, 1)
            && (explicit || self.ratio(k).is_none());
        let m = &self.tree.boxes[k].margin;
        stretches.then(|| self.clamp_height(k, (h - m[0] - m[2]).max(0.0), Some(h)))
    }

    /// The width that item `k` has in an area of that size (§6.2). Sets its margins and the like.
    fn item_width(&mut self, k: BoxId, container: BoxId, (w, h): (f32, Option<f32>)) -> f32 {
        self.resolve_box_model(k, w);
        let table = matches!(self.tree.boxes[k].kind, BoxKind::Table);
        let own = if let Some(own) = self.specified_border_width(k, w) {
            self.clamp_width(k, own, w)
        } else {
            let m = &self.tree.boxes[k].margin;
            let room = (w - m[1] - m[3]).max(0.0);
            let explicit =
                self_alignment(self.style(k), &self.tree.boxes[container].style, 0).at != Align::Normal;
            let stretches = self.stretches(k, container, 0);
            if stretches && explicit {
                self.clamp_width(k, room, w)
            } else {
                // (What it is stretched to is as good as a height that it has.)
                let was = self.tree.boxes[k].given_h;
                self.tree.boxes[k].given_h = h.and_then(|h| self.stretched(k, container, h));
                let own = if !stretches && matches!(self.tree.boxes[k].kind, BoxKind::Replaced(_)) {
                    crate::intrinsic::replaced_size(self, k, None, (w, h)).0
                } else {
                    self.auto_width(k, (w, h), |l| if stretches { room } else { l.shrink_to_fit(k, room) })
                };
                self.tree.boxes[k].given_h = was;
                own
            }
        };
        match table {
            true => own.max(self.preferred_widths(k).0),
            false => own,
        }
    }

    /// Lay out item `k`, `w` wide, in an area of that size, if that isn't how it is already. Its height
    /// is `stretched`, if given.
    fn lay_item(&mut self, k: BoxId, w: f32, area: (f32, Option<f32>), stretched: Option<f32>) {
        let key = [w.to_bits(), area.0.to_bits(), bits(area.1), bits(stretched)];
        if let Some(was) = self.laid.insert(k, key) {
            let same = was[..2] == key[..2] && (was[2] == key[2] || !percent_high(self.style(k)));
            if same && was[3] == key[3] {
                return;
            }
            if let Some(h) = stretched.filter(|_| same && !self.minds_height(k)) {
                // Only its own box is another then.
                return self.stretch_height(k, h, true);
            }
        }
        self.resolve_box_model(k, area.0);
        let b = &mut self.tree.boxes[k];
        (b.x, b.y, b.w, b.given_h) = (0.0, 0.0, w, stretched);
        self.layout_contents(k, area.1, &mut Bfc::default(), false);
        self.laid.insert(k, key);
    }

    /// Whether what is in box `k` depends on how high that is.
    pub(crate) fn minds_height(&self, k: BoxId) -> bool {
        let b = &self.tree.boxes[k];
        !matches!(b.kind, BoxKind::Block | BoxKind::InlineBlock) || self.minds_height_within(k)
    }

    /// The same for its children, and what is in those that aren't containing blocks.
    fn minds_height_within(&self, k: BoxId) -> bool {
        self.tree.boxes[k].children.iter().any(|&c| {
            let b = &self.tree.boxes[c];
            match b.kind {
                BoxKind::Text(_) | BoxKind::LineBreak => false,
                BoxKind::Inline => self.minds_height_within(c),
                _ => percent_high(&b.style) || b.anonymous && self.minds_height(c),
            }
        })
    }

    /// Where the baseline of a laid out item is, from its top; `last` for that of its last line.
    fn item_baseline(&self, k: BoxId, last: bool) -> f32 {
        let b = &self.tree.boxes[k];
        crate::inline::own_baseline(self.tree, k, last).map_or(b.h, |y| y - b.y)
    }
}

fn bits(v: Option<f32>) -> u32 {
    v.map_or(u32::MAX, f32::to_bits)
}

fn is_scroller(s: &ComputedStyle, axis: usize) -> bool {
    let o = if axis == 0 { s.overflow_x } else { s.overflow_y };
    !matches!(o, Overflow::Visible | Overflow::Clip)
}

/// How much of the "automatic minimum size" of an item (§6.6) its contents count for: up to what the
/// tracks that it spans can be at most, if that is fixed. None if they don't count.
fn automatic(tracks: &[Track], gaps: f32) -> Option<f32> {
    let spans_auto = tracks.iter().any(|t| t.min == Min::Auto);
    let flexible = tracks.len() > 1 && tracks.iter().any(|t| t.flex().is_some());
    if !spans_auto || flexible {
        return None;
    }
    let most = tracks
        .iter()
        .map(|t| match t.max {
            Max::Fixed(v) => Some(v),
            _ => None,
        })
        .sum::<Option<f32>>();
    Some(most.map_or(f32::INFINITY, |v| v + gaps))
}

/// How wide items want to be.
struct Widths<'l, 't> {
    l: &'l mut Layout<'t>,
    items: &'l [GridItem],
}

impl Widths<'_, '_> {
    fn of(&mut self, item: usize) -> (f32, f32) {
        let k = self.items[item].id;
        let (min, max) = crate::intrinsic::intrinsic_widths(self.l, k);
        self.l.resolve_box_model(k, 0.0);
        let b = &self.l.tree.boxes[k];
        let s = &b.style;
        // CSS Sizing 3 §5.2.2 "Compressible Replaced Elements".
        let shrinks = matches!(b.kind, BoxKind::Replaced(_))
            && (s.width.has_percent() || s.max_width.as_ref().is_some_and(|m| m.has_percent()));
        let margins = b.margin[1] + b.margin[3];
        let min = if shrinks { self.l.clamp_width(k, 0.0, 0.0) } else { min };
        ((min + margins).max(0.0), (max + margins).max(0.0))
    }
}

impl Contributions for Widths<'_, '_> {
    fn min_content(&mut self, item: usize) -> f32 {
        self.of(item).0
    }

    fn max_content(&mut self, item: usize) -> f32 {
        self.of(item).1
    }

    fn minimum(&mut self, item: usize, tracks: &[Track], gaps: f32) -> f32 {
        let k = self.items[item].id;
        let s = self.l.tree.boxes[k].style.clone();
        let content = self.of(item).0;
        if !s.width.is_auto() && !s.width.has_percent()
            || s.fit_width.is_some_and(|f| f != bb_style::Fit::Stretch)
        {
            return content;
        }
        let b = &self.l.tree.boxes[k];
        let (margins, extra) = (b.margin[1] + b.margin[3], self.l.horiz_extra(k));
        if let Some(f) = s.min_fit {
            let (min, max) = b.fitting;
            return (if f == bb_style::Fit::MaxContent { max } else { min } + margins).max(0.0);
        }
        let least = match lpa(&s.min_width, 0.0) {
            Some(v) => {
                let v = if s.box_sizing == bb_style::BoxSizing::BorderBox { v } else { v + extra };
                v.max(extra)
            }
            None if is_scroller(&s, 0) => extra,
            None => match automatic(tracks, gaps) {
                Some(most) => (content - margins).min((most - margins).max(extra)),
                None => extra,
            },
        };
        (least + margins).max(0.0)
    }
}

/// How high they want to be: all is one there (CSS Sizing 3 §2.1 "min-content block size").
struct Heights<'l, 't> {
    l: &'l mut Layout<'t>,
    container: BoxId,
    items: &'l [GridItem],
    /// The width of each area, and its height where that is known beforehand.
    areas: &'l [(f32, Option<f32>)],
    /// How far each is moved down (or, along the end of its area, up) to be on a baseline with others.
    shims: &'l [f32],
}

impl Heights<'_, '_> {
    fn of(&mut self, item: usize) -> f32 {
        let (k, area) = (self.items[item].id, self.areas[item]);
        let w = self.l.item_width(k, self.container, area);
        let key = (k, [w.to_bits(), area.0.to_bits(), bits(area.1)]);
        let h = match self.l.heights.get(&key) {
            Some(h) => *h,
            None => {
                self.l.lay_item(k, w, area, None);
                let h = self.l.tree.boxes[k].h;
                self.l.heights.insert(key, h);
                h
            }
        };
        let b = &self.l.tree.boxes[k];
        (h + b.margin[0] + b.margin[2] + self.shims[item]).max(0.0)
    }
}

impl Contributions for Heights<'_, '_> {
    fn min_content(&mut self, item: usize) -> f32 {
        self.of(item)
    }

    fn max_content(&mut self, item: usize) -> f32 {
        self.of(item)
    }

    fn minimum(&mut self, item: usize, tracks: &[Track], gaps: f32) -> f32 {
        let content = self.of(item);
        let k = self.items[item].id;
        let b = &self.l.tree.boxes[k];
        let s = b.style.clone();
        if !s.height.is_auto() && !s.height.has_percent() || s.fit_height.is_some() {
            return content;
        }
        let (margins, extra) = (b.margin[0] + b.margin[2] + self.shims[item], self.l.vert_extra(k));
        let least = match lpa(&s.min_height, 0.0) {
            Some(v) => {
                let v = if s.box_sizing == bb_style::BoxSizing::BorderBox { v } else { v + extra };
                v.max(extra)
            }
            None if is_scroller(&s, 1) => extra,
            None => match automatic(tracks, gaps) {
                Some(most) => (content - margins).min((most - margins).max(extra)),
                None => extra,
            },
        };
        (least + margins).max(0.0)
    }
}

/// The grid of box `id` with its items placed, before anything has a size.
fn build(l: &mut Layout, id: BoxId, gaps: [f32; 2], rooms: [Room; 2]) -> ([Axis; 2], Vec<GridItem>) {
    let style = l.tree.boxes[id].style.clone();
    let g = style.grid.as_deref().cloned().unwrap_or_default();
    let mut axes = [Axis::new(&g, 0, gaps[0], rooms[0]), Axis::new(&g, 1, gaps[1], rooms[1])];
    let mut kids: Vec<BoxId> = l.tree.boxes[id].children.clone();
    kids.retain(|&k| {
        let b = &l.tree.boxes[k];
        !matches!(b.style.position, Position::Absolute | Position::Fixed)
            && !matches!(&b.kind, BoxKind::Text(t) if t.trim().is_empty())
    });
    kids.sort_by_key(|&k| l.tree.boxes[k].style.order);
    let places: Vec<[Place; 2]> = kids
        .iter()
        .map(|&k| {
            let lines = lines_of(&l.tree.boxes[k].style);
            [0, 1].map(|axis| axes[axis].explicit.place(&lines[1 - axis], &lines[3 - axis]))
        })
        .collect();
    let areas = auto_place(&places, [axes[0].explicit.count, axes[1].explicit.count], g.flow);
    let items: Vec<GridItem> = kids.into_iter().zip(areas).map(|(id, area)| GridItem { id, area }).collect();
    axes[0].cover(&items, 0);
    axes[1].cover(&items, 1);
    (axes, items)
}

/// `grid-row-start`, `grid-column-start`, `grid-row-end` and `grid-column-end`.
fn lines_of(s: &ComputedStyle) -> [Line; 4] {
    s.grid.as_deref().map(|g| g.lines.clone()).unwrap_or_default()
}

fn spanned(axis: &Axis, items: &[GridItem], i: usize) -> Vec<Spanned> {
    items
        .iter()
        .map(|item| {
            let r = axis.spanned(item.area[i]);
            Spanned { from: r.start, to: r.end }
        })
        .collect()
}

fn gap(v: &LPA, size: f32) -> f32 {
    v.resolve(size).unwrap_or(0.0).max(0.0)
}

/// The least and most that the content box of `id` may be along an axis.
pub(crate) fn limits(l: &Layout, id: BoxId, axis: usize, size: Option<f32>) -> (Option<f32>, Option<f32>) {
    let s = &l.tree.boxes[id].style;
    let (least, most, extra) = match axis {
        0 => (&s.min_width, &s.max_width, l.horiz_extra(id)),
        _ => (&s.min_height, &s.max_height, l.vert_extra(id)),
    };
    let inner = |v: f32| match s.box_sizing {
        bb_style::BoxSizing::BorderBox => (v - extra).max(0.0),
        _ => v.max(0.0),
    };
    let known = |percent: bool| !percent || size.is_some();
    let base = size.unwrap_or(0.0);
    let least = lpa(least, base).filter(|_| known(least.has_percent())).map(inner);
    let most = most.as_ref().filter(|m| known(m.has_percent())).map(|m| inner(m.resolve(base)));
    // (`min-…` wins.)
    (least, most.map(|m| m.max(least.unwrap_or(0.0))))
}

fn stretches_tracks(how: Alignment) -> bool {
    matches!(how.at, Align::Normal | Align::Stretch)
}

/// (min-content, max-content) widths of the contents of grid container `id`.
pub fn grid_intrinsic(l: &mut Layout, id: BoxId) -> (f32, f32) {
    let style = l.tree.boxes[id].style.clone();
    let gap = gap(&style.column_gap, 0.0);
    let (least, most) = limits(l, id, 0, None);
    let room = Room { size: None, most, least };
    // (How many rows there are can matter for how many columns there are.)
    let height = l.definite_height(id, 0);
    let around = l.tree.boxes[id].parent.filter(|_| percent_high(&style));
    let (low, high) = limits(l, id, 1, around.and_then(|p| l.definite_height(p, 0)));
    let rows = Room { size: height, most: high, least: low };
    let row_gap = self::gap(&style.row_gap, height.unwrap_or(0.0));
    let (axes, items) = build(l, id, [gap, row_gap], [room, rows]);
    let spans = spanned(&axes[0], &items, 0);
    [Space::MinContent, Space::MaxContent]
        .map(|space| {
            let mut tracks = axes[0].tracks(None);
            let limits = (least, most);
            Sizing { tracks: &mut tracks, items: &spans, gap, space, limits, stretch: false }
                .run(&mut Widths { l, items: &items });
            total(&tracks, gap)
        })
        .into()
}

fn total(tracks: &[Track], gap: f32) -> f32 {
    let gaps = gaps_before(tracks).iter().filter(|g| **g).count();
    tracks.iter().map(|t| t.base).sum::<f32>() + gaps as f32 * gap
}

/// Lay out grid container `id`, whose content box is at (`cx`, `cy`), `cw` wide and `ch` high, if that
/// is known, in a containing block that is `cb_h` high. Returns the height of its contents.
pub fn layout_grid(
    l: &mut Layout,
    id: BoxId,
    (cx, cy, cw): (f32, f32, f32),
    ch: Option<f32>,
    cb_h: Option<f32>,
) -> f32 {
    let style = l.tree.boxes[id].style.clone();
    let rtl = style.direction_rtl;
    let column_gap = gap(&style.column_gap, cw);
    let mut row_gap = gap(&style.row_gap, ch.unwrap_or(0.0));
    let (least, most) = limits(l, id, 1, cb_h);
    let rooms = [Room { size: Some(cw), ..Room::default() }, Room { size: ch, most, least }];
    let (axes, items) = build(l, id, [column_gap, row_gap], rooms);
    let [columns, rows] = &axes;

    // Columns.
    let spans = [spanned(columns, &items, 0), spanned(rows, &items, 1)];
    let mut column_tracks = columns.tracks(Some(cw));
    Sizing {
        tracks: &mut column_tracks,
        items: &spans[0],
        gap: column_gap,
        space: Space::Definite(cw),
        limits: (None, None),
        stretch: stretches_tracks(style.justify_content),
    }
    .run(&mut Widths { l, items: &items });
    let xs = distribute(&column_tracks, column_gap, cw, style.justify_content, rtl);
    let widths: Vec<f32> = spans[0].iter().map(|s| xs[s.to - 1].1 - xs[s.from].0).collect();

    // Rows, twice if some are a percentage of what they come to.
    let mut row_tracks;
    let mut size = ch;
    let mut height;
    // (The container is as high as they are before that.)
    let mut auto_height = None;
    let mut areas: Vec<(f32, Option<f32>)>;
    let mut shims;
    loop {
        row_tracks = rows.tracks(size);
        areas = widths
            .iter()
            .zip(&spans[1])
            .map(|(w, s)| {
                let fixed = row_tracks[s.from..s.to].iter().map(Track::fixed).sum::<Option<f32>>();
                (*w, fixed.map(|h| h + (s.to - s.from - 1) as f32 * row_gap))
            })
            .collect();
        shims = baseline_shims(l, id, &items, &areas, &spans[1]);
        Sizing {
            tracks: &mut row_tracks,
            items: &spans[1],
            gap: row_gap,
            space: size.map_or(Space::Indefinite, Space::Definite),
            limits: (least, most),
            stretch: stretches_tracks(style.align_content),
        }
        .run(&mut Heights { l, container: id, items: &items, areas: &areas, shims: &shims });
        height = total(&row_tracks, row_gap);
        if size.is_some() {
            break;
        }
        let inner = height.min(most.unwrap_or(f32::INFINITY)).max(least.unwrap_or(0.0));
        size = Some(inner);
        if !rows.has_percent() && !style.row_gap.has_percent() {
            break;
        }
        row_gap = gap(&style.row_gap, inner);
        auto_height = Some(height);
    }
    let height = auto_height.unwrap_or(height);
    let inner = size.unwrap_or(height);
    let ys = distribute(&row_tracks, row_gap, inner, style.align_content, false);

    // The items.
    for (i, item) in items.iter().enumerate() {
        let (k, w) = (item.id, widths[i]);
        let (top, bottom) = (ys[spans[1][i].from].0, ys[spans[1][i].to - 1].1);
        let h = (bottom - top).max(0.0);
        let own_w = l.item_width(k, id, (w, Some(h)));
        l.tree.boxes[k].area = Some((w, h));
        let s = l.tree.boxes[k].style.clone();
        let m = l.tree.boxes[k].margin;
        let stretched = l.stretched(k, id, h);
        // (A table is as high as its contents at least; laid out, it knows.)
        l.lay_item(k, own_w, (w, Some(h)), stretched);
        let (dx, dy) = {
            let b = &l.tree.boxes[k];
            let free = (w - b.w - m[1] - m[3], h - b.h - m[0] - m[2]);
            let aligned = |axis: usize| self_alignment(&s, &style, axis);
            let start = if rtl { &s.margin[1] } else { &s.margin[3] };
            let end = if rtl { &s.margin[3] } else { &s.margin[1] };
            let x = match auto_margins(free.0, start, end) {
                Some(v) => v,
                // (There is only one baseline in a column.)
                None => offset(free.0, aligned(0), (rtl, s.direction_rtl)),
            };
            let from = xs[spans[0][i].from].0 + x;
            let x = if rtl { cx + cw - from - b.w - m[1] } else { cx + from + m[3] };
            let y = match auto_margins(free.1, &s.margin[0], &s.margin[2]) {
                Some(v) => v,
                None => match aligned(1).at {
                    Align::Baseline => shims[i],
                    Align::LastBaseline => free.1 - shims[i],
                    _ => offset(free.1, aligned(1), (false, false)),
                },
            };
            (x - b.x, cy + top + y + m[0] - b.y)
        };
        crate::translate(l.tree, k, dx, dy);
    }

    let explicit = axes.each_ref().map(|a| a.explicit.clone());
    let first = [axes[0].first, axes[1].first];
    let tracks = Rc::new([axes[0].used(&column_tracks), axes[1].used(&row_tracks)]);
    let b = &mut l.tree.boxes[id];
    b.grid = Some(Rc::new(Info { tracks, explicit, first, at: [xs, ys] }));

    // What isn't in its flow is where a single item would be.
    for k in l.tree.boxes[id].children.clone() {
        let b = &mut l.tree.boxes[k];
        if matches!(b.style.position, Position::Absolute | Position::Fixed) {
            b.static_pos = (cx, cy);
            b.static_size = Some((cw, inner));
            l.abs_queue.push(k);
        }
    }
    container_baselines(l, id, &items, &spans[1]);
    height
}

/// What auto margins leave at the start of something with that much `free` space around it (§10.2).
fn auto_margins(free: f32, start: &LPA, end: &LPA) -> Option<f32> {
    match (start.is_auto(), end.is_auto()) {
        (false, false) => None,
        _ if free <= 0.0 => Some(0.0),
        (true, true) => Some(free / 2.0),
        (true, false) => Some(free),
        (false, true) => Some(0.0),
    }
}

/// How far items have to go to be on a baseline with the others in their row: from the start of their
/// area, or for a last baseline from its end (§10.6, CSS Box Alignment 3 §9.3).
fn baseline_shims(
    l: &mut Layout,
    id: BoxId,
    items: &[GridItem],
    areas: &[(f32, Option<f32>)],
    spans: &[Spanned],
) -> Vec<f32> {
    let mut shims = vec![0.0; items.len()];
    let style = l.tree.boxes[id].style.clone();
    // (The row they share, whether it is the last baseline, how far that is from the edge.)
    let mut at: Vec<(usize, usize, bool, f32)> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let s = l.tree.boxes[item.id].style.clone();
        let last = match self_alignment(&s, &style, 1).at {
            Align::Baseline => false,
            Align::LastBaseline => true,
            _ => continue,
        };
        // (What needs its area to be sized can't have a say in that.)
        if s.margin[0].is_auto() || s.margin[2].is_auto() || percent_high(&s) && areas[i].1.is_none() {
            continue;
        }
        let w = l.item_width(item.id, id, areas[i]);
        l.lay_item(item.id, w, areas[i], None);
        let baseline = l.item_baseline(item.id, last);
        let b = &l.tree.boxes[item.id];
        let far = if last { b.h - baseline + b.margin[2] } else { baseline + b.margin[0] };
        at.push((i, if last { spans[i].to } else { spans[i].from }, last, far));
    }
    for &(i, row, last, far) in &at {
        let group = at.iter().filter(|o| o.1 == row && o.2 == last);
        shims[i] = group.map(|o| o.3).fold(far, f32::max) - far;
    }
    shims
}

/// §10.7 "Grid Container Baselines".
fn container_baselines(l: &mut Layout, id: BoxId, items: &[GridItem], rows: &[Spanned]) {
    let style = l.tree.boxes[id].style.clone();
    let of = |last: bool| {
        let row = if last { rows.iter().map(|s| s.to).max()? } else { rows.iter().map(|s| s.from).min()? };
        let mut there: Vec<usize> =
            (0..items.len()).filter(|&i| row == if last { rows[i].to } else { rows[i].from }).collect();
        // The first in the order of the grid; the last one there.
        there.sort_by_key(|&i| (rows[i].from, items[i].area[0].0));
        if last {
            there.reverse();
        }
        // Items that share a baseline go before others.
        let how = |i: usize| self_alignment(&l.tree.boxes[items[i].id].style, &style, 1).at;
        let both = [(Align::Baseline, false), (Align::LastBaseline, true)];
        let own = both.iter().filter(|b| b.1 == last).chain(both.iter().filter(|b| b.1 != last));
        let shared = own
            .into_iter()
            .find_map(|(at, last)| there.iter().find(|&&i| how(i) == *at).map(|i| (*i, *last)));
        let (i, last) = shared.or(there.first().map(|i| (*i, last)))?;
        let k = items[i].id;
        Some(l.tree.boxes[k].y + l.item_baseline(k, last))
    };
    let baselines = (of(false), of(true));
    let b = &mut l.tree.boxes[id];
    (b.baseline, b.last_baseline) = baselines;
}

impl Info {
    /// The part of a grid container that is the containing block of an absolutely positioned box with
    /// style `s` (§9.1): relative to its padding box, with that and the content box given as (x, y, w,
    /// h).
    pub fn area(
        &self,
        s: &ComputedStyle,
        rtl: bool,
        padding: (f32, f32, f32, f32),
        content: (f32, f32, f32, f32),
    ) -> (f32, f32, f32, f32) {
        let lines = lines_of(s);
        let edge = |axis: usize, line: Option<i32>, end: bool| {
            let i = line? - self.first[axis];
            let n = self.at[axis].len() as i32;
            let at = |i: i32| usize::try_from(i).ok().and_then(|i| self.at[axis].get(i));
            match end {
                _ if i < 0 || i > n => None,
                // The gap before a line isn't in the area that ends there, nor is that after one that
                // starts there.
                true => at(i - 1).map(|t| t.1).or_else(|| at(i).map(|t| t.0)),
                false => at(i).map(|t| t.0).or_else(|| at(i - 1).map(|t| t.1)),
            }
            .or_else(|| (n == 0 && i == 0).then_some(0.0))
        };
        let along = |axis: usize| {
            let (a, b) = self.explicit[axis].edges(&lines[1 - axis], &lines[3 - axis]);
            (edge(axis, a, false), edge(axis, b, true))
        };
        let (x, y) = (along(0), along(1));
        let (left, right) = if rtl {
            let from = content.0 + content.2;
            (x.1.map(|v| from - v), x.0.map(|v| from - v))
        } else {
            (x.0.map(|v| content.0 + v), x.1.map(|v| content.0 + v))
        };
        let left = left.unwrap_or(padding.0);
        let right = right.unwrap_or(padding.0 + padding.2);
        let top = y.0.map_or(padding.1, |v| content.1 + v);
        let bottom = y.1.map_or(padding.1 + padding.3, |v| content.1 + v);
        (left, top, (right - left).max(0.0), (bottom - top).max(0.0))
    }
}
