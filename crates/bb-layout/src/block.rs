//! Block formatting (CSS 2 §9.4.1, §10.3, §10.6, §8.3.1 margin collapsing),
//! floats (§9.5) and positioned boxes (§10.3.7 / §10.6.4).

use crate::tree::{BoxId, BoxKind, ButtonBox, LayoutTree, Replaced};
use bb_style::{
    Align, Alignment, BoxSizing, Clear, ComputedStyle, Display, Float, Position, TextAlign, LP, LPA,
};

/// A placed float (margin box, absolute coordinates).
#[derive(Debug, Clone, Copy)]
pub struct FloatBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub left: bool,
}

/// Block formatting context state: the floats placed so far.
#[derive(Debug, Default)]
pub struct Bfc {
    pub floats: Vec<FloatBox>,
}

impl Bfc {
    /// Available [left, right] edges for content spanning `y0..y1` within [x0, x1].
    pub fn band(&self, y0: f32, y1: f32, x0: f32, x1: f32) -> (f32, f32) {
        let (mut l, mut r) = (x0, x1);
        for f in &self.floats {
            if f.y < y1.max(y0 + 0.01) && f.y + f.h > y0 && f.h > 0.0 {
                if f.left {
                    l = l.max(f.x + f.w);
                } else {
                    r = r.min(f.x);
                }
            }
        }
        (l, r.max(l))
    }

    /// The y below which `clear` is satisfied.
    pub fn clear_y(&self, clear: Clear) -> f32 {
        let mut y = f32::MIN;
        for f in &self.floats {
            let applies = match clear {
                Clear::Left => f.left,
                Clear::Right => !f.left,
                Clear::Both => true,
                Clear::None => false,
            };
            if applies {
                y = y.max(f.y + f.h);
            }
        }
        y
    }

    pub fn bottom(&self) -> f32 {
        self.floats.iter().map(|f| f.y + f.h).fold(f32::MIN, f32::max)
    }

    /// Place a float of margin-box size `w × h` at or below `y` (CSS 2 §9.5.1 rules).
    pub fn place(&mut self, w: f32, h: f32, left: bool, y: f32, x0: f32, x1: f32) -> (f32, f32) {
        // Rule 5: not above any float before it.
        let mut y = self.floats.iter().fold(y, |y, f| y.max(f.y));
        for _ in 0..200 {
            let (l, r) = self.band(y, y + h.max(0.01), x0, x1);
            if r - l + 0.01 >= w || (l <= x0 + 0.01 && r >= x1 - 0.01) {
                let x = if left { l } else { r - w };
                self.floats.push(FloatBox { x, y, w, h, left });
                return (x, y);
            }
            // Move down to the next float bottom.
            let next = self
                .floats
                .iter()
                .filter(|f| f.y + f.h > y + 0.01 && f.y < y + h.max(0.01))
                .map(|f| f.y + f.h)
                .fold(f32::MAX, f32::min);
            if next == f32::MAX {
                break;
            }
            y = next;
        }
        let x = if left { x0 } else { x1 - w };
        self.floats.push(FloatBox { x, y, w, h, left });
        (x, y)
    }
}

/// A pair of collapsible margins (largest positive, most negative).
#[derive(Debug, Clone, Copy, Default)]
pub struct Margins {
    pos: f32,
    neg: f32,
}

impl Margins {
    pub fn of(m: f32) -> Margins {
        let mut x = Margins::default();
        x.add(m);
        x
    }
    pub fn add(&mut self, m: f32) {
        if m >= 0.0 {
            self.pos = self.pos.max(m);
        } else {
            self.neg = self.neg.min(m);
        }
    }
    pub fn merge(&mut self, o: Margins) {
        self.pos = self.pos.max(o.pos);
        self.neg = self.neg.min(o.neg);
    }
    pub fn value(&self) -> f32 {
        self.pos + self.neg
    }
}

pub struct Layout<'a> {
    pub tree: &'a mut LayoutTree,
    /// Absolutely positioned boxes awaiting layout: (box, containing block box).
    pub abs_queue: Vec<BoxId>,
    /// Those that have been laid out.
    abs_done: rustc_hash::FxHashSet<BoxId>,
    /// How grid items have been laid out last: with which width and stretched height, in an area of
    /// which size.
    pub laid: rustc_hash::FxHashMap<BoxId, [u32; 4]>,
    /// How flex items have been laid out last.
    pub flexed: rustc_hash::FxHashMap<BoxId, crate::flex::Laid>,
    /// What they have come to so far.
    pub contents: rustc_hash::FxHashMap<(BoxId, crate::flex::Key), crate::flex::Measured>,
    /// How high containers with an aspect ratio are for what is in them, where that is more: by the
    /// width and height inside, and the height around it if that matters.
    pub grown: rustc_hash::FxHashMap<(BoxId, [Option<u32>; 3]), f32>,
    /// The box that is laid out as if its height were `auto`.
    pub unsized_box: Option<BoxId>,
    /// The heights that they had without stretching, by the width and that area.
    pub heights: rustc_hash::FxHashMap<(BoxId, [u32; 3]), f32>,
}

pub fn lp(v: &LP, base: f32) -> f32 {
    v.resolve(base)
}

pub fn lpa(v: &LPA, base: f32) -> Option<f32> {
    v.resolve(base)
}

impl LayoutTree {
    /// Whether `id` establishes a new block formatting context (CSS 2 §9.4.1).
    pub fn is_bfc_root(&self, id: BoxId) -> bool {
        let b = &self.boxes[id];
        let s = &b.style;
        b.parent.is_none()
            || b.button.is_some()
            || s.float != Float::None
            || matches!(s.position, Position::Absolute | Position::Fixed)
            || (crate::scroll::scrolls(s.overflow_x) || crate::scroll::scrolls(s.overflow_y))
                && self.viewport_overflow != Some(id)
            || matches!(
                s.display,
                Display::FlowRoot
                    | Display::InlineBlock
                    | Display::TableCell
                    | Display::TableCaption
                    | Display::Flex
                    | Display::InlineFlex
                    | Display::Grid
                    | Display::InlineGrid
            )
            || matches!(
                b.kind,
                BoxKind::InlineBlock
                    | BoxKind::TableCell { .. }
                    | BoxKind::TableCaption
                    | BoxKind::Table
                    | BoxKind::Flex
                    | BoxKind::Grid
                    | BoxKind::Replaced(_)
            )
            // Flex and grid items (CSS Flexbox 1 §4, CSS Grid 2 §6.1).
            || b.parent.is_some_and(|p| matches!(self.boxes[p].kind, BoxKind::Flex | BoxKind::Grid))
            || self.boxes[b.parent.unwrap_or(0)].parent.is_none() // the root element
    }
}

impl<'a> Layout<'a> {
    pub fn new(tree: &'a mut LayoutTree) -> Layout<'a> {
        Layout {
            tree,
            abs_queue: Vec::new(),
            abs_done: Default::default(),
            laid: Default::default(),
            flexed: Default::default(),
            contents: Default::default(),
            grown: Default::default(),
            unsized_box: None,
            heights: Default::default(),
        }
    }

    pub fn style(&self, id: BoxId) -> &ComputedStyle {
        &self.tree.boxes[id].style
    }

    /// Resolve padding and border widths (margins are resolved separately).
    pub fn resolve_box_model(&mut self, id: BoxId, cb_w: f32) {
        let s = self.tree.boxes[id].style.clone();
        let b = &mut self.tree.boxes[id];
        for i in 0..4 {
            b.padding[i] = lp(&s.padding[i], cb_w).max(0.0);
            b.border[i] = s.border_px(i);
            b.margin[i] = lpa(&s.margin[i], cb_w).unwrap_or(0.0);
        }
        // Table cells / rows: margins don't apply.
        if matches!(b.kind, BoxKind::TableCell { .. } | BoxKind::TableRow | BoxKind::TableRowGroup) {
            b.margin = [0.0; 4];
        }
    }

    pub fn horiz_extra(&self, id: BoxId) -> f32 {
        let b = &self.tree.boxes[id];
        b.padding[1] + b.padding[3] + b.border[1] + b.border[3]
    }

    pub fn vert_extra(&self, id: BoxId) -> f32 {
        let b = &self.tree.boxes[id];
        b.padding[0] + b.padding[2] + b.border[0] + b.border[2]
    }

    /// Specified width as border-box width, if definite.
    pub fn specified_border_width(&self, id: BoxId, cb_w: f32) -> Option<f32> {
        let s = self.style(id);
        if s.fit_width == Some(bb_style::Fit::Stretch) {
            // CSS Sizing 4 §6.1: its margin box fills the containing block.
            let m = &self.tree.boxes[id].margin;
            return Some((cb_w - m[1] - m[3]).max(self.horiz_extra(id)));
        }
        let w = lpa(&s.width, cb_w)?;
        Some(match s.box_sizing {
            BoxSizing::BorderBox => w.max(self.horiz_extra(id)),
            BoxSizing::ContentBox => w + self.horiz_extra(id),
        })
    }

    pub fn clamp_width(&mut self, id: BoxId, w: f32, cb_w: f32) -> f32 {
        let s = self.tree.boxes[id].style.clone();
        let fitting = |l: &mut Self, f: bb_style::Fit| {
            l.preferred_widths(id);
            let b = &l.tree.boxes[id];
            let more = l.horiz_extra(id) - b.fitting_extra;
            let (min, max) = (b.fitting.0 + more, b.fitting.1 + more);
            match f {
                bb_style::Fit::MinContent => min,
                bb_style::Fit::MaxContent => max,
                bb_style::Fit::FitContent | bb_style::Fit::Stretch => {
                    max.min(cb_w - b.margin[1] - b.margin[3]).max(min)
                }
            }
        };
        let extra = if s.box_sizing == BoxSizing::ContentBox { self.horiz_extra(id) } else { 0.0 };
        let mut w = w;
        if let Some(mx) = &s.max_width {
            w = w.min(lp(mx, cb_w) + extra);
        }
        if let Some(f) = s.max_fit {
            w = w.min(fitting(self, f));
        }
        if let Some(mn) = lpa(&s.min_width, cb_w) {
            w = w.max(mn + extra);
        }
        if let Some(f) = s.min_fit {
            w = w.max(fitting(self, f));
        }
        w.max(self.horiz_extra(id))
    }

    pub fn clamp_height(&self, id: BoxId, h: f32, cb_h: Option<f32>) -> f32 {
        let s = self.style(id);
        if matches!(self.tree.boxes[id].kind, BoxKind::TableCell { .. }) {
            // (CSS 2 §10.7 leaves open what they do in a table. Nothing, in browsers.)
            return h.max(self.vert_extra(id));
        }
        let extra = if s.box_sizing == BoxSizing::ContentBox { self.vert_extra(id) } else { 0.0 };
        let mut h = h;
        if let Some(mx) = &s.max_height {
            if !mx.has_percent() || cb_h.is_some() {
                h = h.min(lp(mx, cb_h.unwrap_or(0.0)) + extra);
            }
        }
        if !s.min_height.has_percent() || cb_h.is_some() {
            if let Some(mn) = lpa(&s.min_height, cb_h.unwrap_or(0.0)) {
                h = h.max(mn + extra);
            }
        }
        h.max(self.vert_extra(id))
    }

    /// Specified height as border-box height, if definite.
    pub fn specified_border_height(&self, id: BoxId, cb_h: Option<f32>) -> Option<f32> {
        if self.unsized_box == Some(id) {
            return None;
        }
        let s = self.style(id);
        if let Some(h) = self.tree.boxes[id].given_h {
            return Some(h);
        }
        if s.height.has_percent() && cb_h.is_none() {
            return None;
        }
        let h = lpa(&s.height, cb_h.unwrap_or(0.0))?;
        Some(match s.box_sizing {
            BoxSizing::BorderBox => h.max(self.vert_extra(id)),
            BoxSizing::ContentBox => h + self.vert_extra(id),
        })
    }

    /// How high the content box of `id` is, if that doesn't take layout. (Not all that is around it
    /// needs to have its padding resolved.)
    pub fn definite_height(&self, id: BoxId, depth: usize) -> Option<f32> {
        let b = &self.tree.boxes[id];
        let around = match b.parent {
            Some(p) if percent_high(&b.style) && depth < 50 => self.definite_height(p, depth + 1),
            None => Some(self.tree.viewport.1),
            _ => None,
        };
        let h = self.specified_border_height(id, around).filter(|_| b.parent.is_some());
        let h = h.map(|h| (self.clamp_height(id, h, around) - self.vert_extra(id)).max(0.0));
        h.or(around.filter(|_| b.parent.is_none()))
    }

    pub fn is_bfc_root(&self, id: BoxId) -> bool {
        self.tree.is_bfc_root(id)
    }

    /// Does this block container hold inline-level content?
    pub fn has_inline_content(&self, id: BoxId) -> bool {
        let b = &self.tree.boxes[id];
        !b.children.is_empty()
            && b.children
                .iter()
                .all(|&c| self.tree.boxes[c].is_inline_level() || self.tree.boxes[c].is_out_of_flow())
            && b.children.iter().any(|&c| self.tree.boxes[c].is_inline_level())
    }

    fn adjoins_top(&self, id: BoxId) -> bool {
        let b = &self.tree.boxes[id];
        matches!(b.kind, BoxKind::Block)
            && !self.is_bfc_root(id)
            && b.border[0] == 0.0
            && b.padding[0] == 0.0
            && !self.has_inline_content(id)
    }

    fn adjoins_bottom(&self, id: BoxId) -> bool {
        let b = &self.tree.boxes[id];
        matches!(b.kind, BoxKind::Block)
            && !self.is_bfc_root(id)
            && b.border[2] == 0.0
            && b.padding[2] == 0.0
            && b.style.height.is_auto()
            // (CSS Sizing 4 §5.2.1: its ratio says how high it is.)
            && self.ratio(id).is_none()
            && !self.has_inline_content(id)
    }

    fn first_in_flow_block(&self, id: BoxId) -> Option<BoxId> {
        self.tree.boxes[id].children.iter().copied().find(|&c| !self.tree.boxes[c].is_out_of_flow())
    }

    /// Top margin of `id` combined with first-child margins it collapses with.
    fn collapsible_top(&mut self, id: BoxId, cb_w: f32) -> Margins {
        self.resolve_box_model(id, cb_w);
        let mut m = Margins::of(self.tree.boxes[id].margin[0]);
        if self.adjoins_top(id) {
            if let Some(f) = self.first_in_flow_block(id) {
                if !self.tree.boxes[f].is_inline_level() && self.style(f).clear == Clear::None {
                    let inner_w = (cb_w - self.horiz_extra(id)).max(0.0);
                    m.merge(self.collapsible_top(f, inner_w));
                }
            }
        }
        m
    }

    /// CSS 2 §10.3.3: used width and horizontal margins of a block-level box in normal flow.
    fn block_width(&mut self, id: BoxId, cb_w: f32, cb_h: Option<f32>) -> (f32, f32, f32) {
        let s = self.tree.boxes[id].style.clone();
        let extra = self.horiz_extra(id);
        let ml_auto = s.margin[3].is_auto();
        let mr_auto = s.margin[1].is_auto();
        let ml = lpa(&s.margin[3], cb_w).unwrap_or(0.0);
        let mr = lpa(&s.margin[1], cb_w).unwrap_or(0.0);
        let is_table = matches!(self.tree.boxes[id].kind, BoxKind::Table);
        // (CSS Writing Modes 4 §7.3: so do flex containers with vertical text in others.)
        let vertical = |s: &ComputedStyle| s.writing_mode != bb_style::WritingMode::HorizontalTb;
        let around = self.tree.boxes[id].parent.map(|p| vertical(&self.tree.boxes[p].style));
        let orthogonal =
            matches!(self.tree.boxes[id].kind, BoxKind::Flex) && vertical(&s) && around == Some(false);
        let shrinks = is_table || s.fit_width.is_some() || self.tree.boxes[id].button.is_some() || orthogonal;
        let mut w = match self.specified_border_width(id, cb_w) {
            Some(w) => self.clamp_width(id, w, cb_w),
            None if matches!(self.tree.boxes[id].kind, BoxKind::Replaced(_)) => {
                crate::intrinsic::replaced_size(self, id, None, (cb_w, cb_h)).0
            }
            None if shrinks => {
                // Tables, buttons and `fit-content` shrink-to-fit.
                self.auto_width(id, (cb_w, cb_h), |l| l.shrink_to_fit(id, (cb_w - ml - mr).max(0.0)))
            }
            None => self.auto_width(id, (cb_w, cb_h), |_| (cb_w - ml - mr).max(extra)),
        };
        if is_table {
            // A table is never narrower than its minimum content width.
            let (min, _) = self.preferred_widths(id);
            w = w.max(min);
        }
        let remaining = cb_w - w;
        // The margin at the end of the line (as the containing block has it) takes what is left
        // over, or missing.
        let rtl = self.tree.boxes[id].parent.is_some_and(|p| self.tree.boxes[p].style.direction_rtl);
        let (ml, mr) = match (ml_auto, mr_auto) {
            (true, true) if remaining >= 0.0 => (remaining / 2.0, remaining / 2.0),
            (true, true) if rtl => (remaining, 0.0),
            (true, true) => (0.0, 0.0),
            (true, false) if !rtl => ((remaining - mr).max(0.0), mr),
            (false, true) if rtl => (ml, (remaining - ml).max(0.0)),
            _ if rtl => (remaining - mr, mr),
            _ => (ml, remaining - ml),
        };
        (w, ml, mr)
    }

    /// Lay out the in-flow block-level box `id` with its border box at
    /// (`x`, `y`) inside a containing block of width `cb_w`. Returns the
    /// bottom margin to collapse with the following content.
    #[allow(clippy::too_many_arguments)]
    pub fn layout_block(
        &mut self,
        id: BoxId,
        cb_x: f32,
        cb_w: f32,
        cb_h: Option<f32>,
        y: f32,
        bfc: &mut Bfc,
        first_top_merged: bool,
    ) -> Margins {
        let (w, ml, _mr) = self.block_width(id, cb_w, cb_h);
        let parent_align = self.tree.boxes[id].parent.map(|p| self.style(p).text_align);
        let mut x = cb_x + ml;
        // HTML legacy alignment: <center> / align=center center block children
        // whose margins are not specified (approximated: margins resolve to 0).
        if let Some(TextAlign::LegacyCenter | TextAlign::LegacyRight) = parent_align {
            let s = self.style(id);
            let zero_margins = !s.margin[3].is_auto()
                && !s.margin[1].is_auto()
                && lpa(&s.margin[3], cb_w) == Some(0.0)
                && lpa(&s.margin[1], cb_w) == Some(0.0);
            if zero_margins && w < cb_w {
                x = if parent_align == Some(TextAlign::LegacyCenter) {
                    cb_x + (cb_w - w) / 2.0
                } else {
                    cb_x + cb_w - w
                };
            }
        }
        {
            let b = &mut self.tree.boxes[id];
            b.x = x;
            b.y = y;
            b.w = w;
        }
        self.layout_contents(id, cb_h, bfc, first_top_merged)
    }

    /// Lay out the contents of a positioned box (x, y, w already set). Returns bottom margins out.
    pub fn layout_contents(
        &mut self,
        id: BoxId,
        cb_h: Option<f32>,
        bfc: &mut Bfc,
        first_top_merged: bool,
    ) -> Margins {
        let kind = self.tree.boxes[id].kind.clone();
        // (It may have been laid out before, to learn how big it would be.)
        self.tree.boxes[id].content_bottom = self.tree.boxes[id].y;
        let spec_h = self.specified_border_height(id, cb_h);
        let (cx, cy, cw, _) = self.tree.boxes[id].content_rect_with_w();
        // CSS Sizing 4 §5.2: it is as definite as the width.
        let ratio_h = self.ratio_height(id).filter(|_| spec_h.is_none());
        let content_h_for_children =
            spec_h.or(ratio_h).map(|h| (self.clamp_height(id, h, cb_h) - self.vert_extra(id)).max(0.0));
        // (An anonymous box isn't the containing block of what is in it.)
        let inner_h = if self.tree.boxes[id].anonymous { cb_h } else { content_h_for_children };
        self.tree.boxes[id].inner_h = inner_h;
        let own_bfc = self.is_bfc_root(id);
        let mut local = Bfc::default();
        let bfc_ref: &mut Bfc = if own_bfc { &mut local } else { bfc };
        let mut bottom_out = Margins::default();
        let content_h = 'contents: {
            match kind {
                BoxKind::Table => {
                    let h = crate::table::layout_table(self, id, spec_h.or(ratio_h), cb_h);
                    let b = &mut self.tree.boxes[id];
                    (b.h, b.natural_h) = (h, h);
                    self.tree.boxes[id].laid_out = true;
                    return Margins::of(self.tree.boxes[id].margin[2]);
                }
                BoxKind::Replaced(_) => {
                    let cb_w = self.tree.boxes[id]
                        .parent
                        .map(|p| self.tree.boxes[p].content_rect_with_w().2)
                        .unwrap_or(0.0);
                    let used = self.tree.boxes[id].w;
                    let (_, h) = crate::intrinsic::replaced_size(self, id, Some(used), (cb_w, cb_h));
                    h - self.vert_extra(id)
                }
                BoxKind::Flex | BoxKind::Grid => {
                    let grid = matches!(kind, BoxKind::Grid);
                    let lay = |l: &mut Self, ch: Option<f32>| match grid {
                        false => crate::flex::layout_flex(l, id, (cx, cy, cw), ch, cb_h),
                        true => crate::grid::layout_grid(l, id, (cx, cy, cw), ch, cb_h),
                    };
                    // (Known already? Twice at each level would be very often in nested ones.)
                    let around = cb_h.filter(|_| percent_high(self.style(id)));
                    let key = (id, [Some(cw), content_h_for_children, around].map(|v| v.map(f32::to_bits)));
                    if let Some(h) = self
                        .grown
                        .get(&key)
                        .copied()
                        .filter(|_| ratio_h.is_some() && crate::flex::remembers())
                    {
                        self.tree.boxes[id].inner_h = Some(h);
                        let all = lay(self, Some(h));
                        break 'contents if grid { all } else { h };
                    }
                    let h = lay(self, content_h_for_children);
                    // (Where the contents make it higher than its ratio does, that is what they are in.)
                    let limited =
                        |l: &Self, h: f32| l.clamp_height(id, h + l.vert_extra(id), cb_h) - l.vert_extra(id);
                    let mut own = limited(self, h);
                    match content_h_for_children {
                        Some(ch)
                            if ratio_h.is_some() && self.has_automatic_minimum(id, 1) && own > ch + 0.01 =>
                        {
                            if !grid {
                                // (Not where they are only that high because it is that high.)
                                self.tree.boxes[id].inner_h = None;
                                let h = lay(self, None);
                                own = own.min(limited(self, h)).max(ch);
                            }
                            self.tree.boxes[id].inner_h = Some(own);
                            self.grown.insert(key, own);
                            let all = lay(self, Some(own));
                            if grid {
                                all
                            } else {
                                own
                            }
                        }
                        _ => h,
                    }
                }
                _ => {
                    if self.has_inline_content(id) {
                        crate::inline::layout_inline(self, id, (cx, cy, cw), inner_h, bfc_ref)
                    } else {
                        let (h, out) = self.layout_block_children(
                            id,
                            cx,
                            cy,
                            cw,
                            content_h_for_children,
                            bfc_ref,
                            first_top_merged,
                        );
                        if self.adjoins_bottom(id) {
                            bottom_out = out;
                            h
                        } else {
                            h + out.value()
                        }
                    }
                }
            }
        };
        let mut content_h = content_h;
        if own_bfc {
            // CSS 2 §10.6.7: BFC roots grow to contain their floats.
            let fb = bfc_ref.bottom();
            if fb > cy + content_h {
                content_h = fb - cy;
            }
        }
        let border_h = match spec_h {
            Some(h) => h,
            None => {
                let own = content_h + self.vert_extra(id);
                // §5.3: its contents make it higher, but don't make it less high.
                match ratio_h {
                    Some(h) if self.has_automatic_minimum(id, 1) => h.max(own),
                    Some(h) => h,
                    None => own,
                }
            }
        };
        let h = self.clamp_height(id, border_h, cb_h);
        if self.tree.boxes[id].button == Some(ButtonBox::Centered) {
            self.shift_contents(id, ((h - content_h - self.vert_extra(id)) / 2.0).max(0.0));
        }
        let natural_h = content_h + self.vert_extra(id);
        let b = &mut self.tree.boxes[id];
        (b.h, b.natural_h) = (h, natural_h);
        b.laid_out = true;
        b.content_bottom = b.content_bottom.max(b.y + h);
        let mut out = Margins::of(b.margin[2]);
        out.merge(bottom_out);
        out
    }

    /// Move what is in `id` down.
    pub fn shift_contents(&mut self, id: BoxId, dy: f32) {
        if dy == 0.0 {
            return;
        }
        for k in self.tree.boxes[id].children.clone() {
            crate::translate(self.tree, k, 0.0, dy);
        }
        let b = &mut self.tree.boxes[id];
        for line in b.lines.iter_mut() {
            crate::translate_line(line, 0.0, dy);
        }
        for b in [&mut b.baseline, &mut b.last_baseline].into_iter().flatten() {
            *b += dy;
        }
    }

    /// Box `id`, whose height is `auto`, is laid out: it gets to be `h` high. That is `definite` if it
    /// doesn't depend on what is in what it is in.
    pub fn stretch_height(&mut self, id: BoxId, h: f32, definite: bool) {
        let inner = (h - self.vert_extra(id)).max(0.0);
        let b = &mut self.tree.boxes[id];
        b.inner_h = definite.then_some(inner);
        let above = |h: f32| ((h - b.natural_h) / 2.0).max(0.0);
        let more = above(h) - above(b.h);
        b.h = h;
        if b.button == Some(ButtonBox::Centered) {
            self.shift_contents(id, more);
        }
    }

    /// Lay out block-level children of `id`. Returns (content height, pending bottom margins).
    #[allow(clippy::too_many_arguments)]
    pub fn layout_block_children(
        &mut self,
        id: BoxId,
        cx: f32,
        cy: f32,
        cw: f32,
        ch: Option<f32>,
        bfc: &mut Bfc,
        first_top_merged: bool,
    ) -> (f32, Margins) {
        let kids = self.tree.boxes[id].children.clone();
        let mut cursor = cy;
        let mut pending = Margins::default();
        let mut first = true;
        let mut max_bottom = cy;
        for c in kids {
            let cs = self.tree.boxes[c].style.clone();
            if matches!(cs.position, Position::Absolute | Position::Fixed) {
                let rtl = self.tree.boxes[id].style.direction_rtl;
                let b = &mut self.tree.boxes[c];
                b.static_pos = (if rtl { cx + cw } else { cx }, cursor + pending.value());
                b.static_right = rtl;
                self.abs_queue.push(c);
                continue;
            }
            if cs.float != Float::None {
                let y = cursor + pending.value();
                self.layout_float(c, cx, cw, ch, y, bfc);
                continue;
            }
            if self.tree.boxes[c].is_inline_level() {
                // Should have been wrapped in an anonymous block; lay out defensively.
                continue;
            }
            let top = self.collapsible_top(c, cw);
            if !(first && first_top_merged) {
                pending.merge(top);
            }
            let mut y = cursor + pending.value();
            if cs.clear != Clear::None {
                let cl = bfc.clear_y(cs.clear);
                if cl > y {
                    y = cl;
                    pending = Margins::default();
                }
            }
            let merged = self.adjoins_top(c);
            // BFC roots must not overlap floats: shrink into the available band.
            let (bx, bw) = if self.is_bfc_root(c) && !bfc.floats.is_empty() {
                let est_h = 1.0;
                let (l, r) = bfc.band(y, y + est_h, cx, cx + cw);
                (l, r - l)
            } else {
                (cx, cw)
            };
            let out = self.layout_block(c, bx, bw, ch, y, bfc, merged);
            let b = &self.tree.boxes[c];
            let collapses_through = b.h <= 0.0
                && self.vert_extra(c) == 0.0
                && b.lines.iter().all(|l| l.items.is_empty())
                && b.style.height.is_auto()
                && self.ratio(c).is_none()
                && !matches!(b.kind, BoxKind::Table | BoxKind::Replaced(_))
                && b.button.is_none();
            if collapses_through {
                pending.merge(out);
            } else {
                cursor = y + b.h;
                pending = out;
            }
            max_bottom = max_bottom.max(self.tree.boxes[c].content_bottom);
            first = false;
        }
        let b = &mut self.tree.boxes[id];
        b.content_bottom = b.content_bottom.max(max_bottom);
        (cursor - cy, pending)
    }

    /// The min-content and max-content widths of `id`, with the padding and border that it has now.
    pub fn preferred_widths(&mut self, id: BoxId) -> (f32, f32) {
        let b = &self.tree.boxes[id];
        let model = (b.padding, b.border, b.margin);
        let (min, max) = crate::intrinsic::intrinsic_widths(self, id);
        let b = &mut self.tree.boxes[id];
        (b.padding, b.border, b.margin) = model;
        let more = self.horiz_extra(id) - self.tree.boxes[id].fitting_extra;
        (min + more, max + more)
    }

    /// Shrink-to-fit width (CSS 2 §10.3.5).
    pub fn shrink_to_fit(&mut self, id: BoxId, avail: f32) -> f32 {
        let (min, max) = self.preferred_widths(id);
        match self.style(id).fit_width {
            Some(bb_style::Fit::MinContent) => min,
            Some(bb_style::Fit::MaxContent) => max,
            _ => max.min(avail).max(min),
        }
    }

    /// Lay out and place a float child. `y` is the current line/flow position.
    pub fn layout_float(&mut self, id: BoxId, cx: f32, cw: f32, ch: Option<f32>, y: f32, bfc: &mut Bfc) {
        self.resolve_box_model(id, cw);
        let (ml, mr, mt, mb) = {
            let b = &self.tree.boxes[id];
            (b.margin[3], b.margin[1], b.margin[0], b.margin[2])
        };
        let w = match self.specified_border_width(id, cw) {
            Some(w) => self.clamp_width(id, w, cw),
            None => {
                if matches!(self.tree.boxes[id].kind, BoxKind::Replaced(_)) {
                    crate::intrinsic::replaced_size(self, id, None, (cw, ch)).0
                } else {
                    self.auto_width(id, (cw, ch), |l| l.shrink_to_fit(id, (cw - ml - mr).max(0.0)))
                }
            }
        };
        let cs = self.tree.boxes[id].style.clone();
        let mut y0 = y;
        if cs.clear != Clear::None {
            y0 = y0.max(bfc.clear_y(cs.clear));
        }
        // Lay out at a provisional position to learn the height, then move.
        {
            let b = &mut self.tree.boxes[id];
            b.x = cx + ml;
            b.y = y0 + mt;
            b.w = w;
        }
        let mut inner = Bfc::default();
        self.layout_contents(id, ch, &mut inner, false);
        let h = self.tree.boxes[id].h;
        let (fx, fy) = bfc.place(w + ml + mr, h + mt + mb, cs.float == Float::Left, y0, cx, cx + cw);
        let (dx, dy) = (fx + ml - self.tree.boxes[id].x, fy + mt - self.tree.boxes[id].y);
        crate::translate(self.tree, id, dx, dy);
    }

    /// CSS 2 §10.3.7 / §10.6.4: absolutely positioned boxes.
    pub fn layout_absolute(&mut self, id: BoxId) {
        let s = self.tree.boxes[id].style.clone();
        // The containing block (CSS Positioned Layout §2.1): the padding box of the nearest ancestor
        // that is positioned or transformed (only the latter for a fixed box), else the initial
        // containing block, which is the viewport for a fixed box.
        let mut cb = self.tree.boxes[id].parent;
        while let Some(b) = cb.map(|p| &self.tree.boxes[p]) {
            if b.is_transformed() || b.style.position != Position::Static && s.position != Position::Fixed {
                break;
            }
            cb = b.parent;
        }
        self.tree.boxes[id].container = cb;
        self.tree.has_absolute = true;
        if cb.is_none() && s.position == Position::Fixed {
            self.tree.boxes[id].fixed = true;
            self.tree.has_fixed = true;
        }
        let (cbx, cby, cbw, cbh) = self.tree.area_around(id);
        self.resolve_box_model(id, cbw);
        if cb.is_some_and(|c| self.tree.boxes[c].grid.is_some() && self.tree.boxes[id].parent == Some(c)) {
            let b = &mut self.tree.boxes[id];
            (b.static_pos, b.static_size) = ((cbx, cby), Some((cbw, cbh)));
        }
        if let Some(p) =
            self.tree.boxes[id].parent.filter(|&p| matches!(self.tree.boxes[p].kind, BoxKind::Flex))
        {
            let (x, y, w, h) = self.tree.boxes[p].content_rect();
            let b = &mut self.tree.boxes[id];
            (b.static_pos, b.static_size) = ((x, y), Some((w, h)));
        }
        let (sx, sy) = self.tree.boxes[id].static_pos;
        let left = lpa(&s.left, cbw);
        let right = lpa(&s.right, cbw);
        let top = lpa(&s.top, cbh);
        let bottom = lpa(&s.bottom, cbh);
        let (ml, mr, mt, mb) = {
            let b = &self.tree.boxes[id];
            (b.margin[3], b.margin[1], b.margin[0], b.margin[2])
        };
        let replaced = matches!(self.tree.boxes[id].kind, BoxKind::Replaced(_));
        // (HTML §15.5.14: a button is like a replaced element here.)
        let button = self.tree.boxes[id].button.is_some();
        let table = matches!(self.tree.boxes[id].kind, BoxKind::Table);
        // CSS Positioned Layout 3 §4.2, §4.3: what is aligned between its insets doesn't fill what is
        // between them. (`auto` is `normal` there.)
        let aligned = |a: Alignment| !matches!(a.at, Align::Auto | Align::Normal | Align::Stretch);
        let rtl = (cb.is_some_and(|c| self.tree.boxes[c].style.direction_rtl), s.direction_rtl);
        let fit = (
            table || button || s.fit_width.is_some() || aligned(s.justify_self),
            replaced || button || table || s.fit_height.is_some() || aligned(s.align_self),
        );
        // CSS Sizing 4 §5.2: with a ratio, it isn't stretched along both axes.
        let stretches =
            (left.is_some() && right.is_some() && !fit.0, top.is_some() && bottom.is_some() && !fit.1);
        let wide = !s.width.is_auto() || stretches.0;
        let stretch_h = (top.zip(bottom))
            .filter(|_| stretches.1 && s.height.is_auto() && !(wide && self.ratio(id).is_some()))
            .map(|(t, b)| (cbh - t - b - mt - mb).max(0.0));
        // (What is in it can be a percentage of that.)
        self.tree.boxes[id].given_h = stretch_h;
        // (`stretch` is as wide as there is room between the insets.)
        let within = Some(bb_style::Fit::Stretch) == s.fit_width;
        let base = if within { cbw - left.unwrap_or(0.0) - right.unwrap_or(0.0) } else { cbw };
        let w = match self.specified_border_width(id, base) {
            Some(w) => self.clamp_width(id, w, cbw),
            None if replaced => crate::intrinsic::replaced_size(self, id, None, (cbw, Some(cbh))).0,
            None => {
                let room = (cbw - left.unwrap_or(0.0) - right.unwrap_or(0.0) - ml - mr).max(0.0);
                self.auto_width(id, (cbw, Some(cbh)), |l| match stretches.0 {
                    true => room,
                    false => l.shrink_to_fit(id, room),
                })
            }
        };
        let x = match (left, right) {
            (Some(l), Some(r)) => {
                let free = cbw - l - r - ml - mr - w;
                let auto = s.margin[3].is_auto() || s.margin[1].is_auto();
                let at = if aligned(s.justify_self) && !auto {
                    let at = crate::grid::offset(free, s.justify_self, rtl);
                    if rtl.0 {
                        free - at
                    } else {
                        at
                    }
                } else if rtl.0 && (free < 0.0 || !auto) {
                    // (`left` is what gives way there.)
                    free
                } else {
                    auto_margin(&s.margin[3], &s.margin[1], free)
                };
                cbx + l + ml + at
            }
            (Some(l), _) => cbx + l + ml,
            (None, Some(r)) => cbx + cbw - r - mr - w,
            (None, None) if self.tree.boxes[id].static_right => sx - mr - w,
            (None, None) => sx + ml + self.static_offset(id, 0, w + ml + mr),
        };
        {
            let b = &mut self.tree.boxes[id];
            b.x = x;
            b.y = top.map(|t| cby + t + mt).unwrap_or(sy + mt);
            b.w = w;
        }
        self.layout_contents(id, Some(cbh), &mut Bfc::default(), false);
        let h = self.tree.boxes[id].h;
        let dy = match (top, bottom) {
            (None, Some(bt)) => cby + cbh - bt - mb - h - self.tree.boxes[id].y,
            (Some(t), Some(bt)) => {
                let free = cbh - t - bt - mt - mb - h;
                if aligned(s.align_self) && !s.margin[0].is_auto() && !s.margin[2].is_auto() {
                    crate::grid::offset(free, s.align_self, (false, false))
                } else {
                    auto_margin(&s.margin[0], &s.margin[2], free)
                }
            }
            (None, None) => self.static_offset(id, 1, h + mt + mb),
            _ => 0.0,
        };
        if dy != 0.0 {
            crate::translate(self.tree, id, 0.0, dy);
        }
        self.drain_abs();
    }

    pub fn drain_abs(&mut self) {
        while let Some(a) = self.abs_queue.pop() {
            // (What is around it may have been laid out several times.)
            if self.abs_done.insert(a) {
                self.layout_absolute(a);
            }
        }
    }

    /// How far from its static position something in a grid or flex container is that is absolutely
    /// positioned: as if it were alone in it (CSS Grid Layout 2 §9.2, CSS Flexbox 1 §4.1).
    fn static_offset(&self, id: BoxId, axis: usize, size: f32) -> f32 {
        let b = &self.tree.boxes[id];
        let (Some(room), Some(p)) = (b.static_size, b.parent) else { return 0.0 };
        let around = &self.tree.boxes[p].style;
        if matches!(self.tree.boxes[p].kind, BoxKind::Flex) {
            let room = if axis == 0 { room.0 } else { room.1 };
            return crate::flex::static_offset(&b.style, around, axis, room - size);
        }
        let how = crate::grid::self_alignment(&b.style, around, axis);
        if axis == 1 {
            return crate::grid::offset(room.1 - size, how, (false, false));
        }
        let free = room.0 - size;
        let at = crate::grid::offset(free, how, (around.direction_rtl, b.style.direction_rtl));
        if around.direction_rtl {
            free - at
        } else {
            at
        }
    }

    /// Relative positioning offsets (CSS 2 §9.4.3), applied at paint time. All
    /// boxes have been laid out.
    pub fn compute_relative_offsets(&mut self) {
        let mut stack = vec![(self.tree.root, (0.0, 0.0))];
        while let Some((i, off)) = stack.pop() {
            self.compute_relative_offset(i);
            let b = &mut self.tree.boxes[i];
            let s = &b.style;
            // A box that is fixed at its static position is there with what moves the boxes around
            // it, although it doesn't otherwise follow them.
            if b.fixed && s.left.is_auto() && s.right.is_auto() {
                b.rel_offset.0 += off.0;
            }
            if b.fixed && s.top.is_auto() && s.bottom.is_auto() {
                b.rel_offset.1 += off.1;
            }
            let off = match self.tree.is_absolute(i) {
                true => self.tree.plain_offset(i, (0.0, 0.0)),
                false => {
                    let r = self.tree.boxes[i].rel_offset;
                    (off.0 + r.0, off.1 + r.1)
                }
            };
            stack.extend(self.tree.boxes[i].children.iter().map(|&c| (c, off)));
        }
    }

    fn compute_relative_offset(&mut self, i: BoxId) {
        let s = self.tree.boxes[i].style.clone();
        if s.position == Position::Relative {
            // Where both are set, the one at the end gives way, by the direction of the containing block.
            let around = self.tree.block_around(i).unwrap_or(self.tree.root);
            let rtl = self.tree.boxes[around].style.direction_rtl;
            let Some([Some(top), Some(right), _, Some(left)]) = self.tree.used_insets(i) else { return };
            let (l, r) = (!s.left.is_auto(), !s.right.is_auto());
            self.tree.boxes[i].rel_offset = (if r && (rtl || !l) { -right } else { left }, top);
        }
    }
}

/// Whether how high a box is depends on how high what it is in is.
pub fn percent_high(s: &ComputedStyle) -> bool {
    s.height.has_percent()
        || s.min_height.has_percent()
        || s.max_height.as_ref().is_some_and(|m| m.has_percent())
}

/// How much of the `free` space along an axis the margin at its start takes (CSS Positioned Layout
/// §4.4): auto margins share it, and are zero where there is none.
fn auto_margin(start: &LPA, end: &LPA, free: f32) -> f32 {
    match (start.is_auto(), end.is_auto()) {
        (true, true) => (free / 2.0).max(0.0),
        (true, false) => free.max(0.0),
        _ => 0.0,
    }
}

impl crate::tree::LBox {
    /// Content rect computed from x/y/w (height may not be final yet).
    pub fn content_rect_with_w(&self) -> (f32, f32, f32, f32) {
        let x = self.x + self.border[3] + self.padding[3];
        let y = self.y + self.border[0] + self.padding[0];
        let w = (self.w - self.border[1] - self.border[3] - self.padding[1] - self.padding[3]).max(0.0);
        (x, y, w, 0.0)
    }
}

/// Is this a replaced image whose image hasn't loaded and has no size?
pub fn is_unsized_placeholder(r: &Replaced) -> bool {
    matches!(r, Replaced::Image { image: None, attr_size: (None, None), .. })
}
