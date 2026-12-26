//! Scrolling: where boxes are once the document and the scroll containers they are in are
//! scrolled, what clips them, and how far each scroll container can go (CSS Overflow 3 §2, §3).
//!
//! Layout runs as if nothing were scrolled. The positions are applied like relative offsets
//! whenever something asks where a box is, so scrolling needs no relayout: the page's owner sets
//! [`LayoutTree::scroll`], and [`LayoutTree::sync_scroll`] takes the elements' from the document.

use bb_dom::Document;
use bb_style::{FlexDirection, FlexWrap, Overflow, Position};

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

impl LayoutTree {
    fn is_absolute(&self, id: BoxId) -> bool {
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

    /// How far box `id` is in the page from where it was laid out, if the contents of its parent
    /// are by `off`.
    pub fn offset_in(&self, id: BoxId, off: (f32, f32)) -> (f32, f32) {
        if self.is_absolute(id) {
            return self.offset(id);
        }
        let b = &self.boxes[id];
        (off.0 + b.rel_offset.0, off.1 + b.rel_offset.1)
    }

    /// How far the contents of box `id` are, if the box is by `off`.
    pub fn contents(&self, id: BoxId, off: (f32, f32)) -> (f32, f32) {
        let s = self.boxes[id].scroll;
        (off.0 - s.0, off.1 - s.1)
    }

    /// How far box `id` is in the page from where it was laid out.
    pub fn offset(&self, id: BoxId) -> (f32, f32) {
        self.offset_scrolled(id, self.scroll)
    }

    /// The same, if the document is scrolled by `scroll`.
    pub fn offset_scrolled(&self, id: BoxId, scroll: (f32, f32)) -> (f32, f32) {
        let (mut x, mut y) = (0.0, 0.0);
        let mut at = id;
        loop {
            let b = &self.boxes[at];
            (x, y) = (x + b.rel_offset.0, y + b.rel_offset.1);
            if b.fixed {
                return (x + scroll.0, y + scroll.1);
            }
            let Some(c) = self.container(at) else { return (x, y) };
            (x, y) = self.contents(c, (x, y));
            at = c;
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
        let scrolls = |o| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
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

    /// The part of box `id` that its contents show in, in the page.
    pub fn scrollport(&self, id: BoxId) -> bb_paint::Rect {
        let ((x, y, w, h), (dx, dy)) = (self.boxes[id].padding_rect(), self.offset(id));
        bb_paint::Rect::new(x + dx, y + dy, w, h)
    }

    /// What is seen of `rect`, which is a place in box `id`, if any of it is.
    pub fn visible_part(&self, id: BoxId, rect: bb_paint::Rect) -> Option<bb_paint::Rect> {
        let own = self.clips(id).then_some(id);
        let mut seen = rect;
        for c in own.into_iter().chain(self.clipped_by(id)) {
            let p = self.scrollport(c);
            let (x, y) = (seen.x.max(p.x), seen.y.max(p.y));
            let (right, bottom) = (seen.right().min(p.right()), seen.bottom().min(p.bottom()));
            if right <= x || bottom <= y {
                return None;
            }
            seen = bb_paint::Rect::new(x, y, right - x, bottom - y);
        }
        Some(seen)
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
            let (left, right) = along(to_left, x - e.left, e.right - (x + w));
            let (top, bottom) = along(to_top, y - e.top, e.bottom - (y + h));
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
        // (Its box, how far it is moved in `id`, and the box between them that clips it.)
        let mut stack: Vec<(BoxId, (f32, f32), Option<BoxId>)> = vec![(id, (0.0, 0.0), None)];
        while let Some((i, (dx, dy), hidden)) = stack.pop() {
            let b = &self.boxes[i];
            if hidden.is_none() {
                for line in &b.lines {
                    e.top = e.top.min(line.y + dy);
                    e.bottom = e.bottom.max(line.y + line.h + dy);
                    for it in &line.items {
                        if let LineItem::Text { x, width, .. } = it {
                            e.left = e.left.min(x + dx);
                            e.right = e.right.max(x + width + dx);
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
                let (dx, dy) = (dx + c_box.rel_offset.0, dy + c_box.rel_offset.1);
                if hidden.is_none()
                    && c_box.laid_out
                    && !matches!(c_box.kind, BoxKind::Inline | BoxKind::Text(_) | BoxKind::LineBreak)
                {
                    e.left = e.left.min(c_box.x + dx);
                    e.right = e.right.max(c_box.x + c_box.w + dx);
                    e.top = e.top.min(c_box.y + dy);
                    e.bottom = e.bottom.max(c_box.y + c_box.h + dy);
                }
                if hidden.is_none() && self.clips(c) {
                    hidden = Some(c);
                }
                // (Only an absolutely positioned box can be outside of what clips its parent.)
                if hidden.is_none() || self.has_absolute {
                    stack.push((c, (dx, dy), hidden));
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
