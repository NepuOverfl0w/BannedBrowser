//! What the inset properties (`top`, `right`, `bottom`, `left`) of positioned boxes are relative to,
//! and their used values (CSS Positioned Layout 3 §2, §3; CSSOM §9).

use crate::tree::{BoxId, BoxKind, LBox, LayoutTree, LineItem};
use bb_paint::Rect;
use bb_style::{computed::LPA, Position};

/// A rectangle: x, y, width and height.
type Area = (f32, f32, f32, f32);

/// The used values of inset properties: top, right, bottom, left (None for `auto`).
pub type Insets = [Option<f32>; 4];

/// What `inset` is, unless it is `auto` or a percentage of something unknown.
pub(crate) fn resolve(inset: &LPA, size: Option<f32>) -> Option<f32> {
    match size {
        None if inset.has_percent() => None,
        _ => inset.resolve(size.unwrap_or(0.0)),
    }
}

impl LayoutTree {
    /// The containing block of a box in flow (CSS 2 §10.1), or None if it is the initial one; a
    /// table's for all parts of it.
    pub(crate) fn block_around(&self, id: BoxId) -> Option<BoxId> {
        let in_table = matches!(
            self.boxes[id].kind,
            BoxKind::TableRowGroup | BoxKind::TableRow | BoxKind::TableCell { .. } | BoxKind::TableCaption
        );
        let contains = |&p: &BoxId| match self.boxes[p].kind {
            BoxKind::Inline => false,
            BoxKind::Table => true,
            _ => !in_table && !self.boxes[p].anonymous,
        };
        std::iter::successors(self.boxes[id].parent, |&p| self.boxes[p].parent)
            .find(contains)
            .filter(|&p| p != self.root)
    }

    /// The nearest box around inline box `id` that has lines or blocks: what lays it out.
    fn inline_context(&self, id: BoxId) -> Option<BoxId> {
        let inline = |&p: &BoxId| matches!(self.boxes[p].kind, BoxKind::Inline);
        std::iter::successors(self.boxes[id].parent, |&p| self.boxes[p].parent).find(|p| !inline(p))
    }

    /// The area that inline box `id` is the containing block for: from where the padding of its first
    /// fragment starts to where that of its last one ends (CSS Positioned Layout 3 §2.1).
    fn inline_area(&self, id: BoxId) -> Option<Area> {
        let b = &self.boxes[id];
        let lines = &self.boxes[self.inline_context(id)?].lines;
        let mut parts: Vec<Rect> = Vec::new();
        for it in lines.iter().flat_map(|l| &l.items) {
            match it {
                &LineItem::Span { id: s, x0, x1, top, bottom, first, last } if s == id => {
                    let (l, r) =
                        (if first { b.border[3] } else { 0.0 }, if last { b.border[1] } else { 0.0 });
                    let (top, bottom) = (top + b.border[0], bottom - b.border[2]);
                    parts.push(Rect::new(x0 + l, top, x1 - x0 - l - r, bottom - top));
                }
                _ => {}
            }
        }
        // (The blocks in it are between its lines.)
        let mut stack = b.children.clone();
        while let Some(k) = stack.pop() {
            let c = &self.boxes[k];
            if matches!(c.kind, BoxKind::Inline) {
                stack.extend(&c.children);
            } else if !c.is_inline_level() && !c.is_out_of_flow() && c.laid_out {
                parts.push(c.border_rect());
            }
        }
        let start = parts.iter().copied().reduce(|a, b| if b.y < a.y { b } else { a })?;
        let end = parts.iter().copied().reduce(|a, b| if b.y + b.h >= a.y + a.h { b } else { a })?;
        let (left, right) = match b.style.direction_rtl {
            true => (end.x, start.x + start.w),
            false => (start.x, end.x + end.w),
        };
        Some((left, start.y, (right - left).max(0.0), (end.y + end.h - start.y).max(0.0)))
    }

    /// The containing block of absolutely positioned box `id`, whose `container` is known (CSS
    /// Positioned Layout 3 §2.1): the padding box of that, or the initial containing block.
    pub(crate) fn area_around(&self, id: BoxId) -> Area {
        let Some(c) = self.boxes[id].container else { return (0.0, 0.0, self.viewport.0, self.viewport.1) };
        let b = &self.boxes[c];
        if matches!(b.kind, BoxKind::Inline) {
            return self.inline_area(c).unwrap_or_else(|| {
                // (Nothing is on its lines.)
                let (x, y) = self.boxes[id].static_pos;
                (x, y, 0.0, 0.0)
            });
        }
        match &b.grid {
            // CSS Grid Layout 2 §9.1.
            Some(g) => {
                g.area(&self.boxes[id].style, b.style.direction_rtl, b.padding_rect(), b.content_rect())
            }
            None => b.padding_rect(),
        }
    }

    /// The size of the containing block of relatively positioned box `id`. Its height is only known
    /// if it doesn't depend on what is in it.
    pub(crate) fn size_around(&self, id: BoxId) -> (f32, Option<f32>) {
        if let Some((w, h)) = self.boxes[id].area {
            return (w, Some(h));
        }
        match self.block_around(id) {
            Some(c) => (self.boxes[c].content_rect_with_w().2, self.boxes[c].inner_h),
            None => (self.viewport.0, Some(self.viewport.1)),
        }
    }

    /// The used values of the inset properties of box `id`, if it is positioned and laid out.
    pub(crate) fn used_insets(&self, id: BoxId) -> Option<Insets> {
        let b = &self.boxes[id];
        let s = &b.style;
        match s.position {
            Position::Static => None,
            Position::Sticky => self.sticky_insets(id),
            Position::Relative => {
                let (w, h) = self.size_around(id);
                let along = |start, end, size| match (resolve(start, size), resolve(end, size)) {
                    (Some(s), Some(e)) => (s, e),
                    (Some(s), None) => (s, -s),
                    (None, Some(e)) => (-e, e),
                    (None, None) => (0.0, 0.0),
                };
                let (left, right) = along(&s.left, &s.right, Some(w));
                let (top, bottom) = along(&s.top, &s.bottom, h);
                Some([top, right, bottom, left].map(Some))
            }
            Position::Absolute | Position::Fixed => {
                if !b.laid_out || !self.is_absolute(id) {
                    return None;
                }
                Some(self.distances(b, self.area_around(id)).map(Some))
            }
        }
    }

    /// The insets of an absolutely positioned box in `area`: what they were set to, and how far its
    /// margin box is from the edges for those that are `auto`.
    fn distances(&self, b: &LBox, (x, y, w, h): Area) -> [f32; 4] {
        let s = &b.style;
        // (What is fixed at its static position goes with what is around it.)
        let (bx, by) = (b.x + b.rel_offset.0, b.y + b.rel_offset.1);
        [
            s.top.resolve(h).unwrap_or(by - b.margin[0] - y),
            s.right.resolve(w).unwrap_or(x + w - (bx + b.w + b.margin[1])),
            s.bottom.resolve(h).unwrap_or(y + h - (by + b.h + b.margin[2])),
            s.left.resolve(w).unwrap_or(bx - b.margin[3] - x),
        ]
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::laid_out;
    use crate::{element_box, used_values};

    /// Where #k is in the page, and its insets (NaN for `auto`): top, right, bottom, left.
    fn k(html: &str) -> ((f32, f32, f32, f32), [f32; 4]) {
        let css = "body,p{margin:0} #c{position:relative;width:200px;height:100px;border:3px solid}\
             .a{position:absolute;width:20px;height:10px} .r{position:relative;width:20px;height:10px}";
        let (doc, tree) = laid_out(&format!("<!doctype html><style>{css}</style>{html}"));
        let n = doc.get_element_by_id("k").unwrap();
        let r = element_box(&tree, &doc, n).unwrap().border;
        let insets = used_values(&tree, n).insets.unwrap().map(|v| v.unwrap_or(f32::NAN));
        ((r.x, r.y, r.w, r.h), insets)
    }

    #[test]
    fn insets_of_absolutely_positioned_boxes() {
        let c = |style: &str| {
            k(&format!("<div id=c><p style='height:7px'></p><div id=k class=a style='{style}'>"))
        };
        assert_eq!(c("top:10%;left:25%"), ((53.0, 13.0, 20.0, 10.0), [10.0, 130.0, 80.0, 50.0]));
        assert_eq!(c("bottom:0;right:5px;margin:1px 2px").1, [88.0, 5.0, 0.0, 171.0]);
        // The static position; and what doesn't fit stays as it was set.
        assert_eq!(c("").1, [7.0, 180.0, 83.0, 0.0]);
        assert_eq!(c("inset:1px 2px 3px 4px").1, [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(c("inset:1px 2px 3px 4px;width:auto;height:auto").0, (7.0, 4.0, 194.0, 96.0));
        // The viewport.
        assert_eq!(c("position:fixed;right:10px;bottom:10px").1, [580.0, 10.0, 10.0, 770.0]);
    }

    #[test]
    fn static_positions_from_right_to_left() {
        let html =
            "<div id=c style='direction:rtl;padding:0 9px'><div id=k class=a style='margin-right:4px'>";
        assert_eq!(k(html), ((188.0, 3.0, 20.0, 10.0), [0.0, 9.0, 90.0, 185.0]));
        let html = "<div id=c style='direction:rtl'>\u{5d0}<i id=k class=a></i></div>";
        assert!(k(html).0 .0 < 183.0, "{:?}", k(html));
    }

    #[test]
    fn insets_of_relatively_positioned_boxes() {
        let c = |style: &str| k(&format!("<div id=c><div id=k class=r style='{style}'>"));
        assert_eq!(c("top:50%;left:25%"), ((53.0, 53.0, 20.0, 10.0), [50.0, -50.0, -50.0, 50.0]));
        assert_eq!(c("bottom:10%;right:1px"), ((2.0, -7.0, 20.0, 10.0), [-10.0, 1.0, 10.0, -1.0]));
        assert_eq!(c("inset:1px 2px 3px 4px").1, [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(c("").1, [0.0; 4]);
        // The containing block's direction says which side gives way (CSS 2 §9.4.3).
        let html = "<div id=c style='direction:rtl'><div id=k class=r style='left:5px;right:20px'>";
        assert_eq!(k(html).0 .0, 163.0);
        // It is the block around, whatever is between.
        let c = |inner: &str| k(&format!("<div id=c><span>{inner}")).1;
        assert_eq!(c("<div id=k class=r style='top:50%;left:75%'>"), [50.0, -150.0, -50.0, 150.0]);
        assert_eq!(c("<b id=k style='position:relative;top:50%;left:75%'>x"), [50.0, -150.0, -50.0, 150.0]);
    }

    /// CSS 2 §9.4.3, §10.5: percentages of a height that depends on the contents are `auto`.
    #[test]
    fn percentages_of_heights() {
        let top = |around: &str| {
            k(&around.replace("K", "<div id=k class=r style='top:50%;bottom:-3px'></div>")).1[0]
        };
        assert_eq!(top("<div>K</div>"), 3.0);
        assert_eq!(top("<div style='min-height:80px'>K</div>"), 3.0);
        assert_eq!(top("<div id=c><div style='height:50%'>K</div></div>"), 25.0);
        assert_eq!(top("<div id=c><div style='position:absolute;top:0;bottom:20px'>K</div></div>"), 40.0);
        assert_eq!(top("<div><div style='height:50%'>K</div></div>"), 3.0);
        for display in ["grid", "flex", "flex;flex-direction:column"] {
            let html =
                |h: &str| format!("<div style='display:{display};{h}'><div style='flex:1'>K</div></div>");
            assert_eq!(top(&html("height:60px")), 30.0, "{display}");
        }
        // (A stretched item has a definite height: CSS Flexbox 1 §9.4 step 11.)
        assert_eq!(top("<div style='display:flex'><div>K</div></div>"), 5.0);
        assert_eq!(top("<div style='display:flex;align-items:start'><div>K</div></div>"), 3.0);
    }

    /// What `height: 100%` is of doesn't depend on whether there is text next to it.
    #[test]
    fn floats_and_blocks_among_text() {
        for tag in ["<p id=k style='float:left;height:50%'>y", "<span><p id=k style='height:50%'>y"] {
            let html = format!("<div style='height:80px'>x{}", tag.replace("<p ", "<div "));
            let (doc, tree) = laid_out(&format!("<!doctype html>{html}"));
            let r = element_box(&tree, &doc, doc.get_element_by_id("k").unwrap()).unwrap().border;
            assert_eq!(r.h, 40.0, "{tag}");
        }
    }

    /// CSS Positioned Layout 3 §2.1: from the start of an inline box's first fragment to the end of
    /// its last one.
    #[test]
    fn inline_boxes_as_containing_blocks() {
        let html = |style: &str, inner: &str| {
            format!(
                "<div style='font:20px/30px monospace;width:300px'>xx <span id=s style='position:relative;{style}'>\
                 {inner}</span> yy</div>"
            )
        };
        let rects = |html: &str| {
            let (doc, tree) = laid_out(&format!("<!doctype html><style>body{{margin:0}}</style>{html}"));
            let s = doc.get_element_by_id("s").unwrap();
            let k = element_box(&tree, &doc, doc.get_element_by_id("k").unwrap()).unwrap().border;
            (crate::node_rects(&tree, &doc, s), k)
        };
        let fill = "<i id=k style='position:absolute;inset:0'></i>";
        let (s, k) = rects(&html("border:2px solid;padding:3px", &format!("one{fill} two")));
        let want = (s[0].x + 2.0, s[0].y + 2.0, s[0].w - 4.0, s[0].h - 4.0);
        assert_eq!((k.x, k.y, k.w, k.h), want);
        // Moved along with it.
        let (s, k) = rects(&html("left:9px;top:4px", &format!("one{fill} two")));
        assert_eq!((k.x, k.y, k.w, k.h), (s[0].x, s[0].y, s[0].w, s[0].h));
        // On two lines, and with a block in it.
        let (s, k) = rects(&html("", &format!("one<br>two three{fill}")));
        assert_eq!((k.x, k.y, k.x + k.w), (s[0].x, s[0].y, s[1].x + s[1].w));
        assert_eq!(k.y + k.h, s[1].y + s[1].h);
        let (s, k) = rects(&html("", &format!("one<div style='height:50px'></div>two three{fill}")));
        assert_eq!((k.y, k.y + k.h), (s[0].y, s.last().map_or(0.0, |r| r.y + r.h)));
        assert!(k.h > 80.0);
        // Without anything on its lines.
        rects(&html("", fill));
        rects("<span id=s style='position:relative'><i id=k style='position:absolute;inset:0'></i></span>");
    }
}
