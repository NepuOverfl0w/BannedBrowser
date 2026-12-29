//! Display list construction in CSS 2 Appendix E painting order (simplified:
//! backgrounds of blocks, floats, inline content, then positioned descendants
//! sorted by z-index; opacity creates a layer).

use crate::inline::first_baseline;
use crate::place::Place;
use crate::tree::{BoxId, BoxKind, Control, EditView, LayoutTree, LineItem, Replaced};
use bb_css::Rgba;
use bb_paint::display::linear_gradient_for;
use bb_paint::{
    BorderSide, BorderStyle as PBS, Color, DisplayList, GlyphRun, ImageData, Item, Paint, Path, Radii, Rect,
    Stop,
};
use bb_style::{
    BgRepeat, BgSize, BorderStyle, ComputedStyle, Float, Image, ListStyleType, Position, Visibility,
};
use bb_text::FontScope;

pub fn color(c: Rgba) -> Color {
    Color::rgba(c.r, c.g, c.b, c.a)
}

fn pbs(s: BorderStyle) -> Option<PBS> {
    Some(match s {
        BorderStyle::None | BorderStyle::Hidden => return None,
        BorderStyle::Solid => PBS::Solid,
        BorderStyle::Dashed => PBS::Dashed,
        BorderStyle::Dotted => PBS::Dotted,
        BorderStyle::Double => PBS::Double,
        BorderStyle::Groove => PBS::Groove,
        BorderStyle::Ridge => PBS::Ridge,
        BorderStyle::Inset => PBS::Inset,
        BorderStyle::Outset => PBS::Outset,
    })
}

fn image_data(img: &bb_image::Image) -> ImageData {
    ImageData { width: img.width, height: img.height, pixels: img.frames[0].pixels.clone() }
}

struct Painter<'a> {
    tree: &'a LayoutTree,
    dl: DisplayList,
    /// Box whose background was propagated to the canvas (not painted again).
    propagated: Option<BoxId>,
    /// Boxes that need scroll indicators once the stacking context is painted.
    scrollers: Vec<BoxId>,
    /// What the 3D rendering context that is being painted consists of so far.
    solid: Option<Vec<Piece>>,
}

/// Part of a 3D rendering context: what is on the plane of box `id`.
struct Piece {
    id: BoxId,
    items: Vec<Item>,
}

const TOP: (f32, f32) = (0.0, 0.0);

/// Paint something over all that is in `dl`, in the contents of box `id` (or on the box itself, if
/// `on_box`): it is clipped like that, and stays in place if it does. `items` gives what, for how far
/// that is moved.
pub fn paint_with(
    tree: &LayoutTree,
    dl: &mut DisplayList,
    id: BoxId,
    on_box: bool,
    items: impl FnOnce((f32, f32)) -> Vec<Item>,
) {
    let fixed = tree.is_fixed(id);
    let mut p = Painter::new(tree, std::mem::take(dl));
    if fixed {
        p.dl.push(Item::PushFixed);
    }
    let mut clips = tree.clipped_by(id);
    clips.extend((!on_box && tree.clips(id)).then_some(id));
    p.push_clips(&clips);
    let mut place = tree.place_scrolled(id, TOP);
    if !on_box {
        place = tree.contents(id, &place);
    }
    p.on(&place, |p| p.dl.items.extend(items(place.off)));
    p.pop_clips(clips.len());
    if fixed {
        p.dl.push(Item::PopFixed);
    }
    *dl = p.dl;
}

pub fn build_display_list(tree: &LayoutTree) -> DisplayList {
    let mut p = Painter::new(tree, DisplayList::default());
    p.dl.background = color(tree.canvas_background);
    let root = tree.root;
    let rb = &tree.boxes[root];
    p.dl.width = rb.w.max(tree.viewport.0);
    p.dl.height = rb.content_bottom.max(rb.h).max(tree.viewport.1);
    // Canvas background images (CSS Backgrounds 3 §2.11.2): root element, else body.
    if let Some(&html) = rb.children.first() {
        let hs = &tree.boxes[html].style;
        let src = if hs.background_color.a == 0 && hs.background.is_empty() {
            tree.boxes[html].children.iter().copied().find(|&c| {
                tree.boxes[c].node.is_some()
                    && !tree.boxes[c].anonymous
                    && matches!(tree.boxes[c].kind, BoxKind::Block)
            })
        } else {
            Some(html)
        };
        if let Some(src) = src {
            p.propagated = Some(src);
            let area = Rect::new(0.0, 0.0, p.dl.width, p.dl.height);
            p.paint_bg_images(src, area, area, Radii::default());
        }
    }
    p.stacking_context(root);
    p.dl
}

fn radii_for(s: &ComputedStyle, w: f32, h: f32) -> Radii {
    if s.native_radius > 0 {
        return Radii::uniform(s.native_radius.into());
    }
    let r = |i: usize, base: f32| s.border_radius[i].resolve(base).max(0.0);
    Radii { tl: (r(0, w), r(0, h)), tr: (r(1, w), r(1, h)), br: (r(2, w), r(2, h)), bl: (r(3, w), r(3, h)) }
}

impl<'a> Painter<'a> {
    fn new(tree: &'a LayoutTree, dl: DisplayList) -> Painter<'a> {
        Painter { tree, dl, propagated: None, scrollers: Vec::new(), solid: None }
    }

    fn creates_stacking(&self, id: BoxId) -> bool {
        self.tree.is_stacking(id)
    }

    /// Paint what is in the space of `place`.
    fn on(&mut self, place: &Place, paint: impl FnOnce(&mut Self)) {
        let plane = place.plane().copied();
        self.dl.items.extend(plane.map(Item::PushTransform));
        paint(self);
        self.dl.items.extend(plane.map(|_| Item::PopTransform));
    }

    fn stacking_context(&mut self, id: BoxId) {
        let b = &self.tree.boxes[id];
        if b.style.opacity <= 0.0 {
            return;
        }
        // The list has what is fixed where it is on an unscrolled page.
        let place = self.tree.place_scrolled(id, TOP);
        let hidden = self.tree.hides_back(id, &place);
        let gives_depth = self.tree.preserves_3d(id);
        if hidden && !gives_depth {
            return;
        }
        if b.fixed {
            self.dl.push(Item::PushFixed);
        }
        let joins = self.solid.is_some() && self.tree.joins_3d(id);
        match (gives_depth, joins) {
            // What is in it is painted with the rest of the context.
            (true, true) => self.stacking_context_on(id, &place, hidden),
            (true, false) => {
                let around = self.solid.replace(Vec::new());
                self.stacking_context_on(id, &place, hidden);
                let pieces = std::mem::replace(&mut self.solid, around).unwrap_or_default();
                self.paint_in_depth(pieces);
            }
            (false, _) => {
                let around = self.solid.take();
                let start = self.dl.items.len();
                self.stacking_context_on(id, &place, hidden);
                self.solid = around;
                if joins {
                    self.cut_piece(id, start);
                }
            }
        }
        if b.fixed {
            self.dl.push(Item::PopFixed);
        }
    }

    /// Make what has been painted since `start` a piece of the 3D rendering context.
    fn cut_piece(&mut self, id: BoxId, start: usize) {
        let items = self.dl.items.split_off(start);
        if let Some(pieces) = self.solid.as_mut().filter(|_| !items.is_empty()) {
            pieces.push(Piece { id, items });
        }
    }

    /// Paint the parts of a 3D rendering context, the farthest first (CSS Transforms 2 §4.1).
    fn paint_in_depth(&mut self, mut pieces: Vec<Piece>) {
        // (With very many of them it isn't worth it.)
        const MANY: usize = 400;
        let areas: Vec<(Rect, Place)> = pieces
            .iter()
            .map(|p| (self.tree.boxes[p.id].border_rect(), self.tree.place_scrolled(p.id, TOP)))
            .collect();
        let n = if pieces.len() > MANY { 0 } else { pieces.len() };
        // How many are behind each one, and which each one is behind.
        let mut waits = vec![0usize; pieces.len()];
        let mut before: Vec<Vec<usize>> = vec![Vec::new(); pieces.len()];
        for b in 0..n {
            for a in 0..b {
                let Some(behind) = self.tree.is_behind(&areas[a], &areas[b]) else { continue };
                let (first, then) = if behind { (a, b) } else { (b, a) };
                before[first].push(then);
                waits[then] += 1;
            }
        }
        let mut left: Vec<usize> = (0..pieces.len()).collect();
        while !left.is_empty() {
            // (The first is as good as any if each is behind another one.)
            let at = left.iter().position(|&i| waits[i] == 0).unwrap_or(0);
            let i = left.remove(at);
            for &k in &before[i] {
                waits[k] = waits[k].saturating_sub(1);
            }
            self.dl.items.append(&mut pieces[i].items);
        }
    }

    /// Paint box `id`, which is at `place`, and what is in it; but not the box itself if it is
    /// `hidden`.
    fn stacking_context_on(&mut self, id: BoxId, place: &Place, hidden: bool) {
        let b = &self.tree.boxes[id];
        let opacity = b.style.opacity;
        let bars = self.scrollers.len();
        if opacity < 1.0 {
            self.dl.push(Item::PushOpacity(opacity));
        }
        let clips = self.tree.clipped_by(id);
        let solid = self.solid.is_some();
        // (Not all that is in it is clipped by what clips this box, so each sees to its own clips.)
        let own = |p: &mut Self, paint: &dyn Fn(&mut Self)| {
            if hidden {
                return;
            }
            let start = p.dl.items.len();
            p.push_clips(&clips);
            p.on(place, |p| paint(p));
            p.pop_clips(clips.len());
            if solid {
                p.cut_piece(id, start);
            }
        };
        let mut positioned = Vec::new();
        self.collect_positioned(id, &mut positioned);
        positioned.sort_by_key(|&c| self.tree.boxes[c].style.z_index.unwrap_or(0));
        let above = positioned.partition_point(|&c| self.tree.boxes[c].style.z_index.unwrap_or(0) < 0);
        let own_box = !matches!(b.kind, BoxKind::Inline);
        let bg = |p: &mut Self| {
            if own_box {
                p.bg_border(id, place.off);
            }
        };
        let contents = |p: &mut Self| p.paint_contents(id, place.off);
        if above > 0 {
            own(self, &bg);
            for &c in &positioned[..above] {
                self.stacking_context_in(id, c);
            }
            own(self, &contents);
        } else {
            own(self, &|p| {
                bg(p);
                contents(p);
            });
        }
        for &c in &positioned[above..] {
            self.stacking_context_in(id, c);
        }
        let start = self.dl.items.len();
        for s in self.scrollers.split_off(bars) {
            self.scroll_indicators(s);
        }
        if solid {
            self.cut_piece(id, start);
        }
        if opacity < 1.0 {
            self.dl.push(Item::PopOpacity);
        }
    }

    /// Paint box `c`, which belongs to the stacking context of box `id`.
    fn stacking_context_in(&mut self, id: BoxId, c: BoxId) {
        if self.solid.is_none() || self.tree.joins_3d(c) {
            return self.stacking_context(c);
        }
        // What isn't directly in a box that preserves depth is on the plane of that.
        let start = self.dl.items.len();
        let around = self.solid.take();
        self.stacking_context(c);
        self.solid = around;
        self.cut_piece(id, start);
    }

    /// A float, an inline-level box or an item: painted at once like a stacking context, but what is
    /// positioned in it belongs to the one around it (CSS 2 Appendix E).
    fn paint_atomically(&mut self, id: BoxId, off: (f32, f32)) {
        self.bg_border(id, off);
        self.paint_contents(id, off);
    }

    /// What is in box `id` and in its flow, clipped to it if it clips.
    fn paint_contents(&mut self, id: BoxId, off: (f32, f32)) {
        let clip = self.push_overflow_clip(id, off);
        let off = self.enter(id, off);
        self.walk_blocks(id, off);
        self.walk_floats(id, off);
        self.paint_own_inline(id, off);
        self.walk_inline(id, off);
        if clip {
            self.dl.push(Item::PopClip);
        }
    }

    fn push_clips(&mut self, clips: &[BoxId]) {
        for &c in clips {
            let place = self.tree.place_scrolled(c, TOP);
            self.on(&place, |p| {
                p.push_overflow_clip(c, place.off);
            });
        }
    }

    fn pop_clips(&mut self, n: usize) {
        for _ in 0..n {
            self.dl.push(Item::PopClip);
        }
    }

    /// How far the contents of box `id` are, if the box is by `off`. A box that the user can scroll
    /// shows how far it is, above all that is in its stacking context.
    fn enter(&mut self, id: BoxId, off: (f32, f32)) -> (f32, f32) {
        if self.tree.user_scrolls(id) != (false, false) {
            self.scrollers.push(id);
        }
        self.tree.scrolled(id, off)
    }

    /// Thin scrollbars over the edges of box `id`, like those of frames.
    fn scroll_indicators(&mut self, id: BoxId) {
        const WIDE: f32 = 4.0;
        const GAP: f32 = 2.0;
        let b = &self.tree.boxes[id];
        let Some(range) = b.scroll_range else { return };
        if b.style.visibility != Visibility::Visible {
            return;
        }
        let (sideways, down) = self.tree.user_scrolls(id);
        let place = self.tree.place_scrolled(id, TOP);
        let (x, y, w, h) = b.padding_rect();
        let (x, y) = (x + place.off.0, y + place.off.1);
        // Where the thumb begins and how long it is, for `len` of a scrolling area that is
        // `beyond` longer.
        let thumb = |len: f32, beyond: f32, at: f32| {
            let size = (len * len / (len + beyond)).max(16.0).min(len);
            ((len - size) * (at / beyond).clamp(0.0, 1.0), size)
        };
        let clips = self.tree.clipped_by(id);
        self.push_clips(&clips);
        let mut bars = Vec::new();
        if down {
            let (at, len) = thumb(h, range.max.1 - range.min.1, b.scroll.1 - range.min.1);
            bars.push(Rect::new(x + w - WIDE - GAP, y + at, WIDE, len));
        }
        if sideways {
            let (at, len) = thumb(w, range.max.0 - range.min.0, b.scroll.0 - range.min.0);
            bars.push(Rect::new(x + at, y + h - WIDE - GAP, len, WIDE));
        }
        self.on(&place, |p| {
            for rect in bars.into_iter().filter(|_| w > WIDE + GAP && h > WIDE + GAP) {
                let paint = Paint::Solid(Color::rgba(0, 0, 0, 0x60));
                p.dl.push(Item::RoundedRect { rect, radii: Radii::uniform(WIDE / 2.0), paint });
            }
        });
        self.pop_clips(clips.len());
    }

    fn collect_positioned(&self, id: BoxId, out: &mut Vec<BoxId>) {
        for &c in &self.tree.boxes[id].children {
            if self.creates_stacking(c) {
                out.push(c);
                continue;
            }
            self.collect_positioned(c, out);
        }
    }

    fn push_overflow_clip(&mut self, id: BoxId, off: (f32, f32)) -> bool {
        if !self.tree.clips(id) {
            return false;
        }
        let b = &self.tree.boxes[id];
        let Rect { x, y, w, h } = self.tree.clip_rect(id);
        let radii = radii_for(&b.style, b.w, b.h).shrink(b.border[0], b.border[1], b.border[2], b.border[3]);
        // (CSS Overflow 3 §3.1.2: with one axis visible, there are no round corners.)
        let square = [b.style.overflow_x, b.style.overflow_y].contains(&bb_style::Overflow::Visible);
        self.dl.push(Item::PushClip {
            rect: Rect::new(x + off.0, y + off.1, w, h),
            radii: if square || radii.is_zero() { None } else { Some(radii) },
        });
        true
    }

    fn skip_in_flow_walk(&self, c: BoxId) -> bool {
        let b = &self.tree.boxes[c];
        self.creates_stacking(c)
            || b.style.float != Float::None
            || b.is_atomic_inline()
            || self.tree.is_item(c)
    }

    fn walk_blocks(&mut self, id: BoxId, off: (f32, f32)) {
        let kids = self.tree.boxes[id].children.clone();
        for c in kids {
            if self.skip_in_flow_walk(c) {
                continue;
            }
            let b = &self.tree.boxes[c];
            let o = (off.0 + b.rel_offset.0, off.1 + b.rel_offset.1);
            if !matches!(b.kind, BoxKind::Inline | BoxKind::Text(_) | BoxKind::LineBreak) {
                self.bg_border(c, o);
            }
            let clip = self.push_overflow_clip(c, o);
            self.walk_blocks(c, self.tree.scrolled(c, o));
            if clip {
                self.dl.push(Item::PopClip);
            }
        }
    }

    fn walk_floats(&mut self, id: BoxId, off: (f32, f32)) {
        let kids = self.tree.boxes[id].children.clone();
        for c in kids {
            let b = &self.tree.boxes[c];
            if self.creates_stacking(c) || b.is_atomic_inline() || self.tree.is_item(c) {
                continue;
            }
            let o = (off.0 + b.rel_offset.0, off.1 + b.rel_offset.1);
            if b.style.float != Float::None {
                self.paint_atomically(c, o);
                continue;
            }
            let clip = self.push_overflow_clip(c, o);
            self.walk_floats(c, self.tree.scrolled(c, o));
            if clip {
                self.dl.push(Item::PopClip);
            }
        }
    }

    fn walk_inline(&mut self, id: BoxId, off: (f32, f32)) {
        let kids = self.tree.boxes[id].children.clone();
        for c in kids {
            let b = &self.tree.boxes[c];
            let o = (off.0 + b.rel_offset.0, off.1 + b.rel_offset.1);
            if self.tree.is_item(c) && !self.creates_stacking(c) {
                self.paint_atomically(c, o);
                continue;
            }
            if self.skip_in_flow_walk(c) {
                continue;
            }
            let clip = self.push_overflow_clip(c, o);
            let o = self.enter(c, o);
            self.paint_own_inline(c, o);
            self.walk_inline(c, o);
            if clip {
                self.dl.push(Item::PopClip);
            }
        }
    }

    /// Paint a box's own inline-level content: lines, markers, replaced content.
    fn paint_own_inline(&mut self, id: BoxId, off: (f32, f32)) {
        let b = &self.tree.boxes[id];
        if b.style.visibility == Visibility::Visible {
            if let BoxKind::Replaced(r) = &b.kind {
                self.paint_replaced(id, r, off);
            }
            if b.marker.is_some() {
                self.paint_marker(id, off);
            }
        }
        let lines = &self.tree.boxes[id].lines;
        if lines.is_empty() {
            return;
        }
        let lines = lines.clone();
        for line in &lines {
            for item in &line.items {
                match item {
                    LineItem::Span { id: sid, x0, x1, top, bottom, first, last } => {
                        let sb = &self.tree.boxes[*sid];
                        let s = &sb.style;
                        if s.visibility != Visibility::Visible {
                            continue;
                        }
                        let by = self.tree.inline_offset(*sid);
                        let ro = (off.0 + by.0, off.1 + by.1);
                        let (l, r) = (
                            if *first { sb.border[3] + sb.padding[3] } else { 0.0 },
                            if *last { sb.border[1] + sb.padding[1] } else { 0.0 },
                        );
                        let rect = Rect::new(x0 + ro.0, top + ro.1, (x1 - x0).max(0.0), bottom - top);
                        let _ = (l, r);
                        if s.background_color.a > 0 {
                            self.dl.push(Item::Rect { rect, color: color(s.background_color) });
                        }
                        let side = |i: usize| -> Option<BorderSide> {
                            if (i == 3 && !first) || (i == 1 && !last) {
                                return None;
                            }
                            pbs(s.border_style[i]).map(|st| BorderSide {
                                width: sb.border[i],
                                color: color(s.border_color[i]),
                                style: st,
                            })
                        };
                        let sides = [side(0), side(1), side(2), side(3)];
                        if sides.iter().any(|s| s.is_some()) {
                            self.dl.push(Item::Border { rect, radii: Radii::default(), sides });
                        }
                    }
                    LineItem::Text { x, baseline, width, glyphs, style, owner, .. } => {
                        if style.visibility != Visibility::Visible || glyphs.glyphs.is_empty() {
                            continue;
                        }
                        let by = self.tree.inline_offset(*owner);
                        let ro = (off.0 + by.0, off.1 + by.1);
                        let mut gx = x + ro.0;
                        let by = baseline + ro.1;
                        let mut gl = Vec::with_capacity(glyphs.glyphs.len());
                        for g in &glyphs.glyphs {
                            gl.push((g.font, g.id, gx + g.x_offset, by + g.y_offset));
                            gx += g.x_advance;
                        }
                        let c = color(style.color);
                        self.dl.push(Item::Text(GlyphRun {
                            glyphs: gl,
                            size: style.font_size,
                            color: c,
                            bold: glyphs.synthetic_bold,
                            italic: glyphs.synthetic_italic,
                        }));
                        self.decorations(*owner, x + ro.0, by, *width, style);
                    }
                    LineItem::Atomic { id: aid } => {
                        let ab = &self.tree.boxes[*aid];
                        if !self.creates_stacking(*aid) && ab.style.float == Float::None {
                            let by = ab.parent.map_or((0.0, 0.0), |p| self.tree.inline_offset(p));
                            self.paint_atomically(*aid, (off.0 + by.0, off.1 + by.1));
                        }
                    }
                }
            }
        }
    }

    /// Text decorations propagated from the owner and its ancestors (CSS Text Decoration 3 §2).
    fn decorations(&mut self, owner: BoxId, x: f32, baseline: f32, width: f32, text_style: &ComputedStyle) {
        let mut cur = Some(owner);
        let mut decos: Vec<(u8, Rgba)> = Vec::new();
        let mut guard = 0;
        while let Some(c) = cur {
            guard += 1;
            if guard > 256 {
                break;
            }
            let b = &self.tree.boxes[c];
            let s = &b.style;
            let col = s.text_decoration_color.unwrap_or(s.color);
            if s.text_decoration_line.underline {
                decos.push((0, col));
            }
            if s.text_decoration_line.overline {
                decos.push((1, col));
            }
            if s.text_decoration_line.line_through {
                decos.push((2, col));
            }
            if b.is_atomic_inline()
                || b.style.float != Float::None
                || matches!(b.style.position, Position::Absolute | Position::Fixed)
                || matches!(b.kind, BoxKind::TableCell { .. })
            {
                break;
            }
            cur = b.parent;
        }
        if decos.is_empty() || width <= 0.0 {
            return;
        }
        let fl = crate::inline::font_list(self.tree.fonts.as_deref(), text_style);
        let m = bb_text::FontSystem::lock().metrics(fl.primary());
        let size = text_style.font_size;
        let thick = (m.underline_thickness * size).max(1.0);
        for (kind, col) in decos {
            let y = match kind {
                0 => baseline + (m.underline_offset * size).max(1.0) + thick / 2.0,
                1 => baseline - m.ascent * size + thick / 2.0,
                _ => baseline - m.strikeout_offset * size,
            };
            self.dl.push(Item::Line {
                x0: x,
                y0: y,
                x1: x + width,
                y1: y,
                width: thick,
                color: color(col),
                dashed: false,
            });
        }
    }

    fn paint_marker(&mut self, id: BoxId, off: (f32, f32)) {
        let b = &self.tree.boxes[id];
        let Some(m) = b.marker.clone() else { return };
        let (cx, cy, _, _) = b.content_rect();
        let s = &m.style;
        let (asc, _, _, _) = crate::inline::metrics(self.tree.fonts.as_deref(), s);
        let baseline = first_baseline(self.tree, id).unwrap_or(cy + asc);
        let fs = s.font_size;
        if let Some(img) = &m.image {
            let w = img.width as f32;
            let h = img.height as f32;
            let dst = Rect::new(cx - w - fs * 0.5 + off.0, baseline - h + off.1, w, h);
            self.dl.push(Item::Image { image: image_data(img), dst, clip: dst, opacity: 1.0, smooth: true });
            return;
        }
        let col = color(s.color);
        if let Some(bullet) = m.bullet {
            let d = (fs * 0.35).max(3.0);
            let r = d / 2.0;
            let mx = cx - fs * 0.55 - r + off.0;
            let my = baseline - fs * 0.3 + off.1;
            match bullet {
                ListStyleType::Disc => {
                    self.dl.push(Item::Path { path: Path::ellipse(mx, my, r, r), paint: Paint::Solid(col) })
                }
                ListStyleType::Circle => {
                    let mut p = Path::ellipse(mx, my, r, r);
                    p.add_rounded_rect(
                        Rect::new(mx - r + 1.0, my - r + 1.0, d - 2.0, d - 2.0),
                        Radii::uniform(r - 1.0),
                        true,
                    );
                    self.dl.push(Item::Path { path: p, paint: Paint::Solid(col) });
                }
                _ => self.dl.push(Item::Rect { rect: Rect::new(mx - r, my - r, d, d), color: col }),
            }
            return;
        }
        if m.text.is_empty() {
            return;
        }
        let shaped = crate::inline::shape(self.tree.fonts.as_deref(), &m.text, s);
        let mut x = cx - shaped.width + off.0;
        let mut gl = Vec::new();
        for g in &shaped.glyphs {
            gl.push((g.font, g.id, x + g.x_offset, baseline + off.1 + g.y_offset));
            x += g.x_advance;
        }
        self.dl.push(Item::Text(GlyphRun {
            glyphs: gl,
            size: fs,
            color: col,
            bold: shaped.synthetic_bold,
            italic: shaped.synthetic_italic,
        }));
    }

    fn bg_border(&mut self, id: BoxId, off: (f32, f32)) {
        let b = &self.tree.boxes[id];
        let s = &b.style;
        if s.visibility != Visibility::Visible || b.parent.is_none() {
            return;
        }
        if b.w <= 0.0 && b.h <= 0.0 {
            return;
        }
        let rect = Rect::new(b.x + off.0, b.y + off.1, b.w, b.h);
        let radii = radii_for(s, b.w, b.h);
        // Outer box shadows.
        for sh in s.box_shadow.iter().rev().filter(|sh| !sh.inset) {
            let r = Rect::new(
                rect.x + sh.x - sh.spread,
                rect.y + sh.y - sh.spread,
                rect.w + 2.0 * sh.spread,
                rect.h + 2.0 * sh.spread,
            );
            self.dl.push(Item::Shadow {
                rect: r,
                radii,
                blur: sh.blur,
                color: color(sh.color),
                box_rect: rect,
                box_radii: radii,
            });
        }
        if self.propagated != Some(id) {
            if s.background_color.a > 0 {
                self.dl.push(Item::RoundedRect {
                    rect,
                    radii,
                    paint: Paint::Solid(color(s.background_color)),
                });
            }
            let (px, py, pw, ph) = b.padding_rect();
            let origin = Rect::new(px + off.0, py + off.1, pw, ph);
            self.paint_bg_images(id, rect, origin, radii);
        }
        // Borders.
        let side = |i: usize| -> Option<BorderSide> {
            if b.border[i] <= 0.0 {
                return None;
            }
            pbs(s.border_style[i]).map(|st| BorderSide {
                width: b.border[i],
                color: color(s.border_color[i]),
                style: st,
            })
        };
        let sides = [side(0), side(1), side(2), side(3)];
        if sides.iter().any(|x| x.is_some()) {
            self.dl.push(Item::Border { rect, radii, sides });
        }
        // Outline (drawn outside the border box).
        if s.outline_style.is_visible() && s.outline_width > 0.0 {
            let w = s.outline_width;
            let oc = color(s.outline_color.unwrap_or(s.color));
            let side =
                Some(BorderSide { width: w, color: oc, style: pbs(s.outline_style).unwrap_or(PBS::Solid) });
            self.dl.push(Item::Border {
                rect: Rect::new(rect.x - w, rect.y - w, rect.w + 2.0 * w, rect.h + 2.0 * w),
                radii: Radii::default(),
                sides: [side; 4],
            });
        }
    }

    /// Background image layers (bottom layer painted first).
    fn paint_bg_images(&mut self, id: BoxId, area: Rect, origin: Rect, radii: Radii) {
        let b = &self.tree.boxes[id];
        let s = b.style.clone();
        if s.background.is_empty() {
            return;
        }
        let clip_needed = !radii.is_zero();
        if clip_needed {
            self.dl.push(Item::PushClip { rect: area, radii: Some(radii) });
        }
        for (i, layer) in s.background.iter().enumerate().rev() {
            match &layer.image {
                Some(Image::Url(_)) => {
                    let Some(Some(img)) = b.bg_images.get(i) else { continue };
                    let (iw, ih) = (img.width as f32, img.height as f32);
                    let (tw, th) = match &layer.size {
                        BgSize::Cover => {
                            let k = (origin.w / iw).max(origin.h / ih);
                            (iw * k, ih * k)
                        }
                        BgSize::Contain => {
                            let k = (origin.w / iw).min(origin.h / ih);
                            (iw * k, ih * k)
                        }
                        BgSize::Auto(w, h) => {
                            let w = w.resolve(origin.w);
                            let h = h.resolve(origin.h);
                            match (w, h) {
                                (Some(w), Some(h)) => (w, h),
                                (Some(w), None) => (w, w * ih / iw.max(1.0)),
                                (None, Some(h)) => (h * iw / ih.max(1.0), h),
                                (None, None) => (iw, ih),
                            }
                        }
                    };
                    if tw <= 0.0 || th <= 0.0 {
                        continue;
                    }
                    let px = origin.x + layer.pos_x.resolve(origin.w - tw);
                    let py = origin.y + layer.pos_y.resolve(origin.h - th);
                    let rx = layer.repeat_x != BgRepeat::NoRepeat;
                    let ry = layer.repeat_y != BgRepeat::NoRepeat;
                    self.dl.push(Item::TiledImage {
                        image: image_data(img),
                        area,
                        tile: Rect::new(px, py, tw, th),
                        repeat_x: rx,
                        repeat_y: ry,
                    });
                }
                Some(Image::LinearGradient { angle, stops, repeating }) => {
                    let paint = linear_gradient_for(
                        area,
                        *angle,
                        resolve_stops(stops, area_len(area, *angle)),
                        *repeating,
                    );
                    self.dl.push(Item::Gradient { rect: area, radii, paint });
                }
                Some(Image::RadialGradient { stops, repeating }) => {
                    let (rx, ry) =
                        (area.w / 2.0 * std::f32::consts::SQRT_2, area.h / 2.0 * std::f32::consts::SQRT_2);
                    let paint = Paint::Radial {
                        cx: area.x + area.w / 2.0,
                        cy: area.y + area.h / 2.0,
                        rx,
                        ry,
                        stops: resolve_stops(stops, rx.max(ry)),
                        repeating: *repeating,
                    };
                    self.dl.push(Item::Gradient { rect: area, radii, paint });
                }
                None => {}
            }
        }
        if clip_needed {
            self.dl.push(Item::PopClip);
        }
    }

    fn paint_replaced(&mut self, id: BoxId, r: &Replaced, off: (f32, f32)) {
        let b = &self.tree.boxes[id];
        let (x, y, w, h) = b.content_rect();
        let content = Rect::new(x + off.0, y + off.1, w, h);
        let s = b.style.clone();
        match r {
            Replaced::Image { image: Some(img), .. } => {
                let dst = object_fit(content, img.width as f32, img.height as f32, s.object_fit);
                self.dl.push(Item::Image {
                    image: image_data(img),
                    dst,
                    clip: content,
                    opacity: 1.0,
                    smooth: true,
                });
            }
            Replaced::Image { image: None, alt, broken, .. } => {
                if *broken {
                    if let Some(a) = alt.as_deref().filter(|a| !a.trim().is_empty()) {
                        if w > 0.0 && h > 0.0 {
                            self.dl.push(Item::PushClip { rect: content, radii: None });
                            self.text_at(a, &s, content.x + 2.0, content.y, s.color);
                            self.dl.push(Item::PopClip);
                        }
                    } else if w >= 16.0 && h >= 16.0 {
                        let side = Some(BorderSide {
                            width: 1.0,
                            color: Color::rgb(0xa0, 0xa0, 0xa0),
                            style: PBS::Inset,
                        });
                        self.dl.push(Item::Border {
                            rect: content,
                            radii: Radii::default(),
                            sides: [side; 4],
                        });
                    }
                } else if w > 0.0 && h > 0.0 {
                    // Loading placeholder: a faint frame.
                    self.dl.push(Item::Rect { rect: content, color: Color::rgba(128, 128, 128, 24) });
                }
            }
            Replaced::Control(c) => self.paint_control(c, content, &s),
            Replaced::Svg { .. } => {}
            Replaced::Frame { .. } => {
                if let Some(node) = b.node {
                    self.dl.push(Item::SubDocument { rect: content, id: node.0 });
                }
            }
            Replaced::Placeholder { label, .. } => {
                self.dl.push(Item::Rect { rect: content, color: Color::rgba(128, 128, 128, 30) });
                if !label.is_empty() {
                    self.dl.push(Item::PushClip { rect: content, radii: None });
                    self.text_at(label, &s, content.x + 6.0, content.y + 4.0, Rgba::rgb(110, 110, 110));
                    self.dl.push(Item::PopClip);
                }
            }
        }
    }

    fn text_at(&mut self, text: &str, s: &ComputedStyle, x: f32, top: f32, col: Rgba) {
        let shaped = crate::inline::shape(self.tree.fonts.as_deref(), text, s);
        let (a, _) = crate::inline::inline_extents(self.tree.fonts.as_deref(), s);
        let mut gx = x;
        let mut gl = Vec::new();
        for g in &shaped.glyphs {
            gl.push((g.font, g.id, gx + g.x_offset, top + a + g.y_offset));
            gx += g.x_advance;
        }
        self.dl.push(Item::Text(GlyphRun {
            glyphs: gl,
            size: s.font_size,
            color: color(col),
            bold: shaped.synthetic_bold,
            italic: shaped.synthetic_italic,
        }));
    }

    fn paint_control(&mut self, c: &Control, r: Rect, s: &ComputedStyle) {
        let (a, d) = crate::inline::inline_extents(self.tree.fonts.as_deref(), s);
        let line_top = r.y + ((r.h - (a + d)) / 2.0).max(0.0);
        match c {
            Control::TextField { value, placeholder, password, edit, .. } => {
                let col = if *placeholder { Rgba::rgb(0x75, 0x75, 0x75) } else { s.color };
                let g = FieldGeometry::single(
                    self.tree.fonts.as_deref(),
                    value,
                    *placeholder,
                    *password,
                    edit.as_ref(),
                    r,
                    s,
                );
                self.dl.push(Item::PushClip { rect: r, radii: None });
                if let Some(e) = edit.as_ref().filter(|_| !*placeholder) {
                    if let Some((sa, sb)) = e.selection {
                        let (x0, x1) = (g.x_of(0, sa), g.x_of(0, sb));
                        self.dl.push(Item::Rect {
                            rect: Rect::new(x0, line_top, x1 - x0, a + d),
                            color: SELECTION,
                        });
                    }
                }
                self.text_at(&g.shown_line(0), s, r.x - g.scroll_x, line_top, col);
                if let Some(e) = edit.as_ref().filter(|e| e.caret_visible) {
                    let cx = if *placeholder { r.x } else { g.x_of(0, e.caret) };
                    self.dl.push(Item::Rect {
                        rect: Rect::new(cx, line_top, 1.0, a + d),
                        color: color(s.color),
                    });
                }
                self.dl.push(Item::PopClip);
            }
            Control::TextArea { value, placeholder, edit, .. } => {
                let col = if *placeholder { Rgba::rgb(0x75, 0x75, 0x75) } else { s.color };
                let g = FieldGeometry::multi(
                    self.tree.fonts.as_deref(),
                    value,
                    *placeholder,
                    edit.as_ref(),
                    r,
                    s,
                );
                self.dl.push(Item::PushClip { rect: r, radii: None });
                for (i, (start, line)) in g.lines().enumerate() {
                    let top = r.y + i as f32 * g.line_h - g.scroll_y;
                    if top + g.line_h < r.y || top > r.bottom() {
                        continue;
                    }
                    if let Some((sa, sb)) = edit.as_ref().filter(|_| !*placeholder).and_then(|e| e.selection)
                    {
                        let (la, lb) = (sa.max(start), sb.min(start + line.len()));
                        // A selected line break shows as a little extra highlight.
                        let nl = sb > start + line.len() && sa <= start + line.len();
                        if la < lb || nl {
                            let x0 = g.x_of(i, la.min(start + line.len()));
                            let x1 = g.x_of(i, lb.max(la)) + if nl { 4.0 } else { 0.0 };
                            self.dl.push(Item::Rect {
                                rect: Rect::new(x0, top, x1 - x0, g.line_h),
                                color: SELECTION,
                            });
                        }
                    }
                    self.text_at(line, s, r.x - g.scroll_x, top, col);
                }
                if let Some(e) = edit.as_ref().filter(|e| e.caret_visible) {
                    let (li, cx) = if *placeholder { (0, r.x) } else { g.caret_xy(e.caret) };
                    let top = r.y + li as f32 * g.line_h - g.scroll_y;
                    self.dl
                        .push(Item::Rect { rect: Rect::new(cx, top, 1.0, g.line_h), color: color(s.color) });
                }
                self.dl.push(Item::PopClip);
            }
            Control::Checkbox { checked, radio } => {
                if *checked {
                    let accent = Color::rgb(0x7c, 0x5c, 0xff);
                    if *radio {
                        let rr = r.w.min(r.h) / 4.0;
                        self.dl.push(Item::Path {
                            path: Path::ellipse(r.x + r.w / 2.0, r.y + r.h / 2.0, rr, rr),
                            paint: Paint::Solid(accent),
                        });
                    } else {
                        self.dl.push(Item::RoundedRect {
                            rect: r,
                            radii: Radii::uniform(2.0),
                            paint: Paint::Solid(accent),
                        });
                        let mut p = Path::new();
                        p.move_to(r.x + r.w * 0.22, r.y + r.h * 0.52)
                            .line_to(r.x + r.w * 0.42, r.y + r.h * 0.72)
                            .line_to(r.x + r.w * 0.78, r.y + r.h * 0.3);
                        self.dl.push(Item::Path {
                            path: p.stroke((r.w / 7.0).max(1.5)),
                            paint: Paint::Solid(Color::WHITE),
                        });
                    }
                }
            }
            Control::Select { label, .. } => {
                self.dl.push(Item::PushClip { rect: r, radii: None });
                self.text_at(label, s, r.x, line_top, s.color);
                self.dl.push(Item::PopClip);
                let ax = r.right() - 10.0;
                let ay = r.y + r.h / 2.0;
                let mut p = Path::new();
                p.move_to(ax - 4.0, ay - 2.0).line_to(ax, ay + 2.0).line_to(ax + 4.0, ay - 2.0);
                self.dl.push(Item::Path { path: p.stroke(1.5), paint: Paint::Solid(color(s.color)) });
            }
        }
    }
}

/// `i` clamped to `s` and moved back to a character boundary (offsets come from an editor whose
/// text can differ from what is drawn; slicing must never panic).
fn boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Selection highlight in page form controls.
const SELECTION: Color = Color::rgba(0x7c, 0x5c, 0xff, 0x55);

/// Where the text of a text control is drawn: line geometry and the scroll that keeps the
/// caret visible. Painting and click-to-caret hit testing share it, so a click lands where the
/// text was drawn.
pub struct FieldGeometry<'a> {
    fonts: Option<&'a FontScope>,
    value: &'a str,
    password: bool,
    style: &'a ComputedStyle,
    origin_x: f32,
    pub line_h: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
}

impl<'a> FieldGeometry<'a> {
    fn new(
        fonts: Option<&'a FontScope>,
        value: &'a str,
        password: bool,
        r: Rect,
        s: &'a ComputedStyle,
    ) -> Self {
        let (a, d) = crate::inline::inline_extents(fonts, s);
        FieldGeometry {
            fonts,
            value,
            password,
            style: s,
            origin_x: r.x,
            line_h: a + d,
            scroll_x: 0.0,
            scroll_y: 0.0,
        }
    }

    /// A single-line field (`<input>`).
    pub fn single(
        fonts: Option<&'a FontScope>,
        value: &'a str,
        placeholder: bool,
        password: bool,
        edit: Option<&EditView>,
        r: Rect,
        s: &'a ComputedStyle,
    ) -> Self {
        let mut g = Self::new(fonts, value, password && !placeholder, r, s);
        if let Some(e) = edit.filter(|_| !placeholder) {
            let cx = g.width_of(value, e.caret);
            g.scroll_x = (cx - r.w + 2.0).max(0.0);
        }
        g
    }

    /// A multi-line field (`<textarea>`; lines are not wrapped).
    pub fn multi(
        fonts: Option<&'a FontScope>,
        value: &'a str,
        placeholder: bool,
        edit: Option<&EditView>,
        r: Rect,
        s: &'a ComputedStyle,
    ) -> Self {
        let mut g = Self::new(fonts, value, false, r, s);
        if let Some(e) = edit.filter(|_| !placeholder) {
            let (li, start) = g.line_of(e.caret);
            let line = g.line(li, start);
            let cx = g.width_of(line, e.caret - start);
            g.scroll_x = (cx - r.w + 2.0).max(0.0);
            g.scroll_y = ((li + 1) as f32 * g.line_h - r.h).max(0.0);
        }
        g
    }

    fn width_of(&self, text: &str, byte: usize) -> f32 {
        let prefix = &text[..boundary(text, byte)];
        let shown = if self.password { "•".repeat(prefix.chars().count()) } else { prefix.to_string() };
        crate::inline::shape(self.fonts, &shown, self.style).width
    }

    /// (line index, start byte) of the line holding byte `i`.
    fn line_of(&self, i: usize) -> (usize, usize) {
        let i = boundary(self.value, i);
        let start = self.value[..i].rfind('\n').map_or(0, |p| p + 1);
        (self.value[..start].matches('\n').count(), start)
    }

    fn line(&self, _index: usize, start: usize) -> &'a str {
        let end = self.value[start..].find('\n').map_or(self.value.len(), |p| start + p);
        &self.value[start..end]
    }

    /// Lines with their start offsets.
    pub fn lines(&self) -> impl Iterator<Item = (usize, &'a str)> + 'a {
        let v = self.value;
        let mut start = 0;
        v.split('\n').map(move |l| {
            let s = start;
            start += l.len() + 1;
            (s, l)
        })
    }

    /// The text of line `i` as drawn (bullets for passwords).
    pub fn shown_line(&self, i: usize) -> String {
        let line = self.lines().nth(i).map_or("", |(_, l)| l);
        if self.password {
            "•".repeat(line.chars().count())
        } else {
            line.to_string()
        }
    }

    /// Page x of byte `i` (an offset into the whole value) on line `line_index`.
    pub fn x_of(&self, line_index: usize, i: usize) -> f32 {
        let start = self.lines().nth(line_index).map_or(0, |(s, _)| s);
        let line = self.line(line_index, start);
        self.origin_x - self.scroll_x + self.width_of(line, boundary(self.value, i).saturating_sub(start))
    }

    /// (line index, page x) of the caret at byte `i`.
    pub fn caret_xy(&self, i: usize) -> (usize, f32) {
        let (li, _) = self.line_of(i);
        (li, self.x_of(li, i))
    }

    /// The byte offset nearest to page x on line `line_index` (clamped to the lines).
    pub fn offset_at(&self, line_index: usize, x: f32) -> usize {
        let count = self.lines().count();
        let li = line_index.min(count.saturating_sub(1));
        let (start, line) = self.lines().nth(li).unwrap_or((0, ""));
        let mut best = (start, f32::MAX);
        for (j, _) in line.char_indices().chain(std::iter::once((line.len(), ' '))) {
            let d = (self.x_of(li, start + j) - x).abs();
            if d < best.1 {
                best = (start + j, d);
            }
        }
        best.0
    }
}

/// The caret offset a click at page point (x, y) puts in the text control `node` (its value's
/// byte offset), using the geometry its box was painted with.
pub fn text_control_offset_at(tree: &LayoutTree, node: bb_dom::NodeId, x: f32, y: f32) -> Option<usize> {
    let &b = tree.node_box.get(&node)?;
    let lb = &tree.boxes[b];
    let BoxKind::Replaced(Replaced::Control(c)) = &lb.kind else { return None };
    let (cx, cy, cw, ch) = lb.content_rect();
    let (x, y) = tree.place(b).local(x, y)?;
    let content = Rect::new(cx, cy, cw, ch);
    match c {
        Control::TextField { value, placeholder, password, edit, .. } => {
            if *placeholder {
                return Some(0);
            }
            let g = FieldGeometry::single(
                tree.fonts.as_deref(),
                value,
                false,
                *password,
                edit.as_ref(),
                content,
                &lb.style,
            );
            Some(g.offset_at(0, x))
        }
        Control::TextArea { value, placeholder, edit, .. } => {
            if *placeholder {
                return Some(0);
            }
            let g =
                FieldGeometry::multi(tree.fonts.as_deref(), value, false, edit.as_ref(), content, &lb.style);
            let li = ((y - content.y + g.scroll_y) / g.line_h.max(1.0)).floor().max(0.0) as usize;
            Some(g.offset_at(li, x))
        }
        _ => None,
    }
}

fn area_len(r: Rect, angle: f32) -> f32 {
    let a = angle.to_radians();
    (r.w * a.sin()).abs() + (r.h * a.cos()).abs()
}

/// Resolve gradient stop positions (CSS Images 3 §3.5.3: fixup).
fn resolve_stops(stops: &[bb_style::GradientStop], len: f32) -> Vec<Stop> {
    let n = stops.len();
    let mut pos: Vec<Option<f32>> =
        stops.iter().map(|s| s.pos.as_ref().map(|p| p.resolve(len) / len.max(1e-3))).collect();
    if pos.first().is_some_and(|p| p.is_none()) {
        pos[0] = Some(0.0);
    }
    if pos.last().is_some_and(|p| p.is_none()) {
        pos[n - 1] = Some(1.0);
    }
    let mut maxp: f32 = 0.0;
    for p in pos.iter_mut().flatten() {
        if *p < maxp {
            *p = maxp;
        }
        maxp = *p;
    }
    let mut i = 0;
    while i < n {
        if pos[i].is_none() {
            let start = i - 1;
            let mut end = i;
            while pos[end].is_none() {
                end += 1;
            }
            let (a, b) = (pos[start].unwrap_or(0.0), pos[end].unwrap_or(1.0));
            for (k, slot) in pos.iter_mut().enumerate().take(end).skip(i) {
                *slot = Some(a + (b - a) * (k - start) as f32 / (end - start) as f32);
            }
            i = end;
        }
        i += 1;
    }
    stops.iter().zip(pos).map(|(s, p)| Stop { offset: p.unwrap_or(0.0), color: color(s.color) }).collect()
}

fn object_fit(content: Rect, iw: f32, ih: f32, fit: bb_style::ObjectFit) -> Rect {
    use bb_style::ObjectFit as F;
    let scale = match fit {
        F::Fill => return content,
        F::Contain => (content.w / iw).min(content.h / ih),
        F::Cover => (content.w / iw).max(content.h / ih),
        F::None => 1.0,
        F::ScaleDown => (content.w / iw).min(content.h / ih).min(1.0),
    };
    let (w, h) = (iw * scale, ih * scale);
    Rect::new(content.x + (content.w - w) / 2.0, content.y + (content.h - h) / 2.0, w, h)
}
