//! Scrolling: where boxes are once the document and the scroll containers they are in are
//! scrolled, what clips them, and how far each scroll container can go (CSS Overflow 3 §2, §3).
//!
//! Layout runs as if nothing were scrolled. The positions are applied like relative offsets
//! whenever something asks where a box is, so scrolling needs no relayout: the page's owner sets
//! [`LayoutTree::scroll`], and [`LayoutTree::sync_scroll`] takes the elements' from the document.

use bb_dom::Document;
use bb_style::{FlexDirection, FlexWrap, Overflow, Position};

use crate::place::Place;
use crate::tree::*;

/// The positions a scroll container can have: 0 is where it begins, and what is before that (in a
/// right-to-left or reversed one) has negative ones.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScrollRange {
    pub min: (f32, f32),
    pub max: (f32, f32),
}

impl ScrollRange {
    pub fn clamp(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (x.clamp(self.min.0, self.max.0), y.clamp(self.min.1, self.max.1))
    }
}

/// Less than this isn't worth a scrollbar: it comes from rounding.
const SLACK: f32 = 0.5;

/// The edges of what is in a box.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Extent {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

/// Whether that makes a box scroll along its axis, by scripts at least (CSS Overflow 3 §3.1
/// "scrollable values").
pub(crate) fn scrolls(o: Overflow) -> bool {
    matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
}

impl LayoutTree {
    pub(crate) fn is_absolute(&self, id: BoxId) -> bool {
        let b = &self.boxes[id];
        matches!(b.style.position, Position::Absolute | Position::Fixed)
            && !matches!(b.kind, BoxKind::Text(_) | BoxKind::LineBreak)
    }

    /// The box that box `id` moves along with, or None if that is the page or the viewport: its
    /// containing block if it is absolutely positioned, else its parent.
    pub fn container(&self, id: BoxId) -> Option<BoxId> {
        let b = &self.boxes[id];
        if self.is_absolute(id) {
            b.container
        } else {
            b.parent
        }
    }

    /// Whether the box is, or is in, one that doesn't scroll with the document.
    pub fn is_fixed(&self, id: BoxId) -> bool {
        self.has_fixed && std::iter::successors(Some(id), |&i| self.container(i)).any(|i| self.boxes[i].fixed)
    }

    /// Whether box `id` clips what overflows it.
    pub fn clips(&self, id: BoxId) -> bool {
        let b = &self.boxes[id];
        !matches!((b.style.overflow_x, b.style.overflow_y), (Overflow::Visible, Overflow::Visible))
            && !matches!(b.kind, BoxKind::Inline | BoxKind::Text(_) | BoxKind::LineBreak)
            && self.viewport_overflow != Some(id)
            && b.parent.is_some()
    }

    /// Whether box `id` is a scroll container (CSS Overflow 3 §3.1): scripts can scroll what it
    /// clips. (A text control scrolls by itself.)
    pub fn is_scroll_container(&self, id: BoxId) -> bool {
        let b = &self.boxes[id];
        (scrolls(b.style.overflow_x) || scrolls(b.style.overflow_y))
            && !matches!(b.kind, BoxKind::Replaced(_))
            && self.clips(id)
    }

    /// Whether the user can scroll box `id` sideways, and up and down.
    pub fn user_scrolls(&self, id: BoxId) -> (bool, bool) {
        let b = &self.boxes[id];
        let Some(r) = b.scroll_range else { return (false, false) };
        let user = |o| matches!(o, Overflow::Scroll | Overflow::Auto);
        (user(b.style.overflow_x) && r.max.0 > r.min.0, user(b.style.overflow_y) && r.max.1 > r.min.1)
    }

    /// Whether the user can scroll the viewport sideways, and up and down: `overflow: hidden` on
    /// the root element or the body keeps it from that (CSS Overflow 3 §3.3).
    pub fn viewport_scrolls(&self) -> (bool, bool) {
        let Some(b) = self.viewport_overflow.map(|i| &self.boxes[i]) else { return (true, true) };
        let user = |o| !matches!(o, Overflow::Hidden | Overflow::Clip);
        (user(b.style.overflow_x), user(b.style.overflow_y))
    }

    /// The boxes that clip box `id`, the outermost first: those among its containing block and
    /// the containing blocks of that, not all that it is in (CSS Overflow 3 §3).
    pub fn clipped_by(&self, id: BoxId) -> Vec<BoxId> {
        let mut out: Vec<BoxId> = std::iter::successors(self.container(id), |&i| self.container(i))
            .filter(|&c| self.clips(c))
            .collect();
        out.reverse();
        out
    }

    /// What box `id` clips its contents to: its padding box, but nothing along an axis that is
    /// `visible` next to one that is `clip`.
    pub(crate) fn clip_rect(&self, id: BoxId) -> bb_paint::Rect {
        const FAR: f32 = 1e6;
        let b = &self.boxes[id];
        let (mut x, mut y, mut w, mut h) = b.padding_rect();
        if b.style.overflow_x == Overflow::Visible {
            (x, w) = (x - FAR, w + 2.0 * FAR);
        }
        if b.style.overflow_y == Overflow::Visible {
            (y, h) = (y - FAR, h + 2.0 * FAR);
        }
        bb_paint::Rect::new(x, y, w, h)
    }

    /// The part of box `id` that its contents show in, in the page.
    pub fn scrollport(&self, id: BoxId) -> bb_paint::Rect {
        let (x, y, w, h) = self.boxes[id].padding_rect();
        self.place(id).rect(&bb_paint::Rect::new(x, y, w, h))
    }

    /// Find the scroll containers and how far they go. All boxes are laid out.
    pub(crate) fn find_scrollers(&mut self) {
        self.scrollers = (0..self.boxes.len())
            .filter(|&i| self.boxes[i].laid_out && self.is_scroll_container(i))
            .collect();
        for i in 0..self.scrollers.len() {
            let id = self.scrollers[i];
            let (x, y, w, h) = self.boxes[id].padding_rect();
            let e = self.overflow(id);
            let beyond = |d: f32| if d > SLACK { d } else { 0.0 };
            let (to_left, to_top) = self.scrolls_back(id);
            let along = |back: bool, before: f32, after: f32| match back {
                true => (-beyond(before), 0.0),
                false => (0.0, beyond(after)),
            };
            let s = &self.boxes[id].style;
            let only = |o, range| if scrolls(o) { range } else { (0.0, 0.0) };
            let (left, right) = only(s.overflow_x, along(to_left, x - e.left, e.right - (x + w)));
            let (top, bottom) = only(s.overflow_y, along(to_top, y - e.top, e.bottom - (y + h)));
            self.boxes[id].scroll_range = Some(ScrollRange { min: (left, top), max: (right, bottom) });
        }
    }

    /// Whether what is in box `id` overflows it to the left, and to the top, for what is there to
    /// be scrolled to: where its contents go on, or the lines of a flex container (CSSOM View §2
    /// "overflow directions").
    pub fn scrolls_back(&self, id: BoxId) -> (bool, bool) {
        let b = &self.boxes[id];
        let s = &b.style;
        let rtl = s.direction_rtl;
        if !matches!(b.kind, BoxKind::Flex) {
            return (rtl, false);
        }
        let wraps_back = s.flex_wrap == FlexWrap::WrapReverse;
        match s.flex_direction {
            FlexDirection::Row => (rtl, wraps_back),
            FlexDirection::RowReverse => (!rtl, wraps_back),
            FlexDirection::Column => (rtl != wraps_back, false),
            FlexDirection::ColumnReverse => (rtl != wraps_back, true),
        }
    }

    /// Scroll the elements to where `doc` says they are, as far as that goes. Returns whether
    /// anything moves.
    pub fn sync_scroll(&mut self, doc: &Document) -> bool {
        if self.scrolls_seen.replace(doc.element_scrolls()) == Some(doc.element_scrolls()) {
            return false;
        }
        let mut moved = false;
        for i in 0..self.scrollers.len() {
            let b = &mut self.boxes[self.scrollers[i]];
            let (Some(n), Some(range)) = (b.node, b.scroll_range) else { continue };
            let (x, y) = doc.element_scroll(n);
            let to = range.clamp((x as f32, y as f32));
            moved |= std::mem::replace(&mut b.scroll, to) != to;
        }
        if moved {
            self.place_sticky();
        }
        moved
    }

    /// The scroll containers that move box `id` when they are scrolled, the innermost first.
    pub fn scrollers_around(&self, id: BoxId) -> impl Iterator<Item = BoxId> + '_ {
        std::iter::successors(self.container(id), |&i| self.container(i))
            .filter(|&i| self.boxes[i].scroll_range.is_some())
    }

    /// Whether box `id` moves with the contents of box `outer`, and none of the boxes between
    /// them that it moves with is `hidden`.
    fn moves_with(&self, id: BoxId, outer: BoxId, hidden: Option<BoxId>) -> Option<bool> {
        let mut at = self.container(id).or((outer == self.root).then_some(outer));
        while let Some(c) = at {
            if c == outer {
                return Some(true);
            }
            if Some(c) == hidden {
                return Some(false);
            }
            at = self.boxes[c].parent;
        }
        None
    }

    /// The edges of what is in box `id` (its "scrollable overflow area", CSS Overflow 3 §2.2),
    /// as far as nothing in it clips that. Its padding is around what is in its flow.
    pub(crate) fn overflow(&self, id: BoxId) -> Extent {
        let mut e = Extent { left: f32::MAX, right: f32::MIN, top: f32::MAX, bottom: f32::MIN };
        let reach = |e: &mut Extent, r: bb_paint::Rect| {
            e.left = e.left.min(r.x);
            e.right = e.right.max(r.right());
            e.top = e.top.min(r.y);
            e.bottom = e.bottom.max(r.bottom());
        };
        // (Its box, where it is in `id`, and the box between them that clips it.)
        let mut stack: Vec<(BoxId, Place, Option<BoxId>)> = vec![(id, Place::default(), None)];
        while let Some((i, place, hidden)) = stack.pop() {
            let b = &self.boxes[i];
            let place = self.unscrolled_contents(i, &place);
            if hidden.is_none() {
                let plain = place.plane().is_none();
                for line in &b.lines {
                    if plain {
                        e.top = e.top.min(line.y + place.off.1);
                        e.bottom = e.bottom.max(line.y + line.h + place.off.1);
                    }
                    for it in &line.items {
                        if let LineItem::Text { x, width, .. } = it {
                            if plain {
                                e.left = e.left.min(x + place.off.0);
                                e.right = e.right.max(x + width + place.off.0);
                            } else {
                                reach(&mut e, place.rect(&bb_paint::Rect::new(*x, line.y, *width, line.h)));
                            }
                        }
                    }
                }
            }
            for &c in &b.children {
                let c_box = &self.boxes[c];
                // (What is fixed to the viewport isn't scrolled to.)
                if c_box.fixed {
                    continue;
                }
                let mut hidden = hidden;
                if self.is_absolute(c) {
                    match self.moves_with(c, id, hidden) {
                        Some(true) => hidden = None,
                        Some(false) => {}
                        None => continue,
                    }
                }
                // (Being sticky doesn't change what there is to scroll to.)
                let mut around = place.clone();
                if c_box.is_sticky() {
                    around.off.0 -= c_box.rel_offset.0;
                    around.off.1 -= c_box.rel_offset.1;
                }
                let at = self.step(c, &around);
                if hidden.is_none()
                    && c_box.laid_out
                    && !matches!(c_box.kind, BoxKind::Inline | BoxKind::Text(_) | BoxKind::LineBreak)
                {
                    reach(&mut e, at.rect(&c_box.border_rect()));
                }
                if hidden.is_none() && self.clips(c) {
                    hidden = Some(c);
                }
                // (Only an absolutely positioned box can be outside of what clips its parent.)
                if hidden.is_none() || self.has_absolute {
                    stack.push((c, at, hidden));
                }
            }
        }
        self.add_padding(id, &mut e);
        e
    }

    /// The padding of box `id` around its in-flow contents, with their margins.
    fn add_padding(&self, id: BoxId, e: &mut Extent) {
        let b = &self.boxes[id];
        let (mut left, mut right) = (f32::MAX, f32::MIN);
        let (mut top, mut bottom) = (f32::MAX, f32::MIN);
        for line in &b.lines {
            top = top.min(line.y);
            bottom = bottom.max(line.y + line.h);
            for it in &line.items {
                let (x0, x1) = match it {
                    LineItem::Text { x, width, .. } => (*x, x + width),
                    LineItem::Span { x0, x1, .. } => (*x0, *x1),
                    LineItem::Atomic { id } => {
                        let a = &self.boxes[*id];
                        (a.x - a.margin[3], a.x + a.w + a.margin[1])
                    }
                };
                (left, right) = (left.min(x0), right.max(x1));
            }
        }
        // Margins of what is in it can be collapsed with its own, outside of it, unless something is
        // between them (CSS 2 §8.3.1).
        let root = self.is_bfc_root(id);
        let holds = |side: usize| root || b.padding[side] > 0.0 || b.border[side] > 0.0;
        for &c in &b.children {
            let k = &self.boxes[c];
            if k.laid_out && !k.is_out_of_flow() && !k.is_inline_level() {
                left = left.min(k.x - k.margin[3]);
                right = right.max(k.x + k.w + k.margin[1]);
                let above = if holds(0) { k.margin[0] } else { 0.0 };
                let below = if holds(2) { k.margin[2] } else { 0.0 };
                top = top.min(k.y - above);
                bottom = bottom.max(k.y + k.h + below);
            }
        }
        if bottom > f32::MIN {
            e.bottom = e.bottom.max(bottom + b.padding[2]);
            e.top = e.top.min(top - b.padding[0]);
        }
        if right > f32::MIN {
            e.right = e.right.max(right + b.padding[1]);
            e.left = e.left.min(left - b.padding[3]);
        }
    }
}
