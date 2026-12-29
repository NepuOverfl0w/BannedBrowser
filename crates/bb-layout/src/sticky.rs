//! Sticky positioning (CSS Positioned Layout 3 §3.4): boxes that stay in view while what they are in
//! is scrolled, as far as their containing block goes.
//!
//! Layout leaves them where they are in the flow. How far they are moved from there hangs on the
//! scroll positions only, so it is worked out again whenever one of these changes, and is applied
//! like a relative offset.

use bb_paint::Rect;
use bb_style::Position;

use crate::scroll::scrolls;
use crate::tree::*;

/// A sticky box, as layout left it.
#[derive(Debug)]
pub(crate) struct Sticky {
    id: BoxId,
    /// Its border box; for an inline box, what is around all of its fragments.
    rect: Rect,
    /// Top, right, bottom, left.
    margin: [f32; 4],
    /// The box whose contents it stays in, or None for the page's.
    around: Option<BoxId>,
    /// The scroll containers that it keeps in view of, sideways and up and down; None for the
    /// viewport.
    scrollers: [Option<BoxId>; 2],
    /// It is in something fixed, which doesn't scroll with the document.
    fixed: bool,
}

/// The sticky boxes of a page.
#[derive(Debug, Default)]
pub(crate) struct StickyBoxes {
    list: Vec<Sticky>,
    /// The size of the page,
    page: (f32, f32),
    /// and how far it is scrolled.
    scroll: (f32, f32),
}

/// What is along one axis, where the numbers grow from the start to the end.
struct Along {
    /// The box from its start to its end,
    at: (f32, f32),
    /// how far it has to stay away from the ends of what it is in,
    margin: (f32, f32),
    /// what it is in,
    around: (f32, f32),
    /// the scrollport,
    port: (f32, f32),
    /// and the insets from there, if they aren't `auto`.
    inset: (Option<f32>, Option<f32>),
    /// The containing block goes from its end to its start (right to left).
    backwards: bool,
}

impl Along {
    /// How far the box is moved.
    fn shift(&self) -> f32 {
        let (start, end) = self.inset;
        if start.is_none() && end.is_none() {
            return 0.0;
        }
        // The sticky view rectangle, which is as large as the box at least: the inset at the end gives
        // way.
        let mut view = (self.port.0 + start.unwrap_or(0.0), self.port.1 - end.unwrap_or(0.0));
        let size = self.at.1 - self.at.0;
        if view.1 - view.0 < size {
            if self.backwards {
                view.0 = view.1 - size;
            } else {
                view.1 = view.0 + size;
            }
        }
        // (Margins beyond the containing block don't count, nor does being beyond it.)
        let before = (self.at.0 - self.around.0 - self.margin.0).max(0.0);
        let after = (self.around.1 - self.at.1 - self.margin.1).max(0.0);
        if start.is_some() && self.at.0 < view.0 {
            (view.0 - self.at.0).min(after)
        } else if end.is_some() && self.at.1 > view.1 {
            -(self.at.1 - view.1).min(before)
        } else {
            0.0
        }
    }
}

/// The insets of box `b` at the start and the end of an axis along which the scrollport has `size`.
fn insets_along(b: &LBox, axis: usize, size: f32) -> (Option<f32>, Option<f32>) {
    let s = &b.style;
    let (start, end) = if axis == 0 { (&s.left, &s.right) } else { (&s.top, &s.bottom) };
    (start.resolve(size), end.resolve(size))
}

impl LayoutTree {
    /// Find the sticky boxes and what they keep in view of. All boxes are laid out, and the scroll
    /// containers are known.
    pub(crate) fn find_sticky(&mut self) {
        self.sticky = StickyBoxes::default();
        if !self.boxes.iter().any(|b| b.is_sticky()) {
            return;
        }
        self.sticky.page = crate::document_size(self);
        // (Each is moved along with those around it, so these come first.)
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            if self.boxes[id].is_sticky() {
                let found = self.sticky_box(id);
                self.sticky.list.extend(found);
            }
            stack.extend(self.boxes[id].children.iter().rev());
        }
        self.place_sticky();
    }

    fn sticky_box(&self, id: BoxId) -> Option<Sticky> {
        let b = &self.boxes[id];
        let inline = matches!(b.kind, BoxKind::Inline);
        let rect = if inline { self.fragments(id)? } else { b.border_rect() };
        if !inline && !b.laid_out {
            return None;
        }
        // (Vertical margins do nothing for inline boxes.)
        let margin = if inline { [0.0, b.margin[1], 0.0, b.margin[3]] } else { b.margin };
        // The containing block (CSS 2 §10.1); a table's for all parts of it. (Items of a grid can go
        // through all of it in browsers, although their grid area should be that.)
        let in_table = matches!(
            b.kind,
            BoxKind::TableRowGroup | BoxKind::TableRow | BoxKind::TableCell { .. } | BoxKind::TableCaption
        );
        let contains = |&p: &BoxId| match self.boxes[p].kind {
            BoxKind::Inline => false,
            BoxKind::Table => true,
            _ => !in_table && !self.boxes[p].anonymous,
        };
        let around = std::iter::successors(b.parent, |&p| self.boxes[p].parent)
            .find(contains)
            .filter(|&p| p != self.root);
        Some(Sticky {
            id,
            rect,
            margin,
            around,
            scrollers: [0, 1].map(|axis| self.scroller_along(id, axis)),
            fixed: self.is_fixed(id),
        })
    }

    /// What is around the parts of inline box `id` on its lines.
    fn fragments(&self, id: BoxId) -> Option<Rect> {
        let holds = |&p: &BoxId| !self.boxes[p].lines.is_empty();
        let p = std::iter::successors(self.boxes[id].parent, |&p| self.boxes[p].parent).find(holds)?;
        let items = self.boxes[p].lines.iter().flat_map(|l| &l.items);
        let own = items.filter_map(|it| match it {
            LineItem::Span { id: s, x0, x1, top, bottom, .. } if *s == id => {
                Some(Rect::new(*x0, *top, x1 - x0, bottom - top))
            }
            _ => None,
        });
        own.reduce(|a, b| a.union(&b))
    }

    /// The nearest scroll container that scrolls box `id` along an axis (0: sideways).
    fn scroller_along(&self, id: BoxId, axis: usize) -> Option<BoxId> {
        // (One with `clip` along the axis isn't one there: CSS Overflow 3 §3.1.)
        let does = |&c: &BoxId| {
            let s = &self.boxes[c].style;
            scrolls(if axis == 0 { s.overflow_x } else { s.overflow_y }) && self.is_scroll_container(c)
        };
        std::iter::successors(self.container(id), |&c| self.container(c)).find(does)
    }

    /// Whether a sticky box keeps in view of the viewport, so that scrolling the document moves it
    /// on the page.
    pub fn sticks_to_viewport(&self) -> bool {
        self.sticky.list.iter().any(|s| !s.fixed && s.scrollers.contains(&None))
    }

    /// The document is scrolled by `scroll`: put the sticky boxes where they are then. Returns
    /// whether any of them moves on the page.
    pub fn stick(&mut self, scroll: (f32, f32)) -> bool {
        std::mem::replace(&mut self.sticky.scroll, scroll) != scroll && self.place_sticky()
    }

    /// The same for the scroll positions that there are.
    pub(crate) fn place_sticky(&mut self) -> bool {
        let list = std::mem::take(&mut self.sticky.list);
        let mut moved = false;
        for s in &list {
            let to = (self.stick_along(s, 0), self.stick_along(s, 1));
            moved |= std::mem::replace(&mut self.boxes[s.id].rel_offset, to) != to;
        }
        self.sticky.list = list;
        moved
    }

    /// How far the contents of box `at` are from where they were laid out, in those of `scroller`
    /// around it, along an axis.
    fn moved_in(&self, mut at: Option<BoxId>, scroller: Option<BoxId>, axis: usize) -> f32 {
        let mut by = 0.0;
        while let Some(c) = at.filter(|_| at != scroller) {
            let b = &self.boxes[c];
            by += if axis == 0 { b.rel_offset.0 - b.scroll.0 } else { b.rel_offset.1 - b.scroll.1 };
            at = self.container(c);
        }
        by
    }

    fn stick_along(&self, s: &Sticky, axis: usize) -> f32 {
        let span = |r: Rect| if axis == 0 { (r.x, r.right()) } else { (r.y, r.bottom()) };
        let along = |p: (f32, f32)| if axis == 0 { p.0 } else { p.1 };
        let rect_of = |(x, y, w, h)| Rect::new(x, y, w, h);
        let by = |(a, b): (f32, f32), d: f32| (a + d, b + d);
        let scroller = s.scrollers[axis];

        // The scrollport, without the scroll container's padding (as browsers do), and all that can
        // be scrolled to in it.
        let (port, all) = match scroller {
            Some(c) => {
                let c = &self.boxes[c];
                let inner = span(rect_of(c.content_rect()));
                let range = c.scroll_range.unwrap_or_default();
                let all = (inner.0 + along(range.min), inner.1 + along(range.max));
                (by(inner, along(c.scroll)), all)
            }
            None => {
                let size = along(self.viewport);
                let scroll = if s.fixed { 0.0 } else { along(self.sticky.scroll) };
                ((scroll, scroll + size), (0.0, along(self.sticky.page)))
            }
        };
        let around = match s.around {
            Some(c) if scroller != Some(c) => {
                let content = span(rect_of(self.boxes[c].content_rect()));
                by(content, self.moved_in(Some(c), scroller, axis))
            }
            _ => all,
        };
        let [top, right, bottom, left] = s.margin;
        let rtl = |c: BoxId| self.boxes[c].style.direction_rtl;
        Along {
            at: by(span(s.rect), self.moved_in(self.container(s.id), scroller, axis)),
            margin: if axis == 0 { (left, right) } else { (top, bottom) },
            around,
            port,
            inset: insets_along(&self.boxes[s.id], axis, port.1 - port.0),
            backwards: axis == 0 && s.around.is_some_and(rtl),
        }
        .shift()
    }

    /// The used values of the inset properties of sticky box `id`: top, right, bottom,
    /// left.
    pub(crate) fn sticky_insets(&self, id: BoxId) -> Option<[Option<f32>; 4]> {
        let s = self.sticky.list.iter().find(|s| s.id == id)?;
        let [(left, right), (top, bottom)] = [0, 1].map(|axis| {
            let port = match s.scrollers[axis].map(|c| self.boxes[c].content_rect()) {
                Some((_, _, w, h)) => (w, h),
                None => self.viewport,
            };
            insets_along(&self.boxes[id], axis, if axis == 0 { port.0 } else { port.1 })
        });
        Some([top, right, bottom, left])
    }

    /// How far sticky positioning moves box `id` in the page, with those that it moves along with.
    pub fn stuck(&self, id: BoxId) -> (f32, f32) {
        if self.sticky.list.is_empty() {
            return (0.0, 0.0);
        }
        std::iter::successors(Some(id), |&c| self.container(c))
            .filter(|&c| self.boxes[c].is_sticky())
            .map(|c| self.boxes[c].rel_offset)
            .fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1))
    }
}

impl LBox {
    pub(crate) fn is_sticky(&self) -> bool {
        // (Text and anonymous boxes have the style of the element that they are in.)
        self.style.position == Position::Sticky
            && !self.anonymous
            && !matches!(self.kind, BoxKind::Text(_) | BoxKind::LineBreak)
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::laid_out;
    use crate::*;

    const CSS: &str = "<!doctype html><style>body,p{margin:0} #s{overflow:auto;width:100px;height:100px}\
         #k{position:sticky;height:20px}</style>";

    struct Laid(bb_dom::Document, LayoutTree);

    impl Laid {
        fn new(html: &str) -> Laid {
            let (doc, tree) = laid_out(&format!("{CSS}{html}"));
            Laid(doc, tree)
        }

        /// Scroll element `id`.
        fn scroll(&mut self, id: &str, x: f32, y: f32) -> &mut Laid {
            let i = self.1.node_box[&self.0.get_element_by_id(id).unwrap()];
            let b = &mut self.1.boxes[i];
            b.scroll = b.scroll_range.expect("a scroll container").clamp((x, y));
            self.1.place_sticky();
            self
        }

        /// Where element `id` is in the page.
        fn at(&self, id: &str) -> (f32, f32) {
            let r = element_box(&self.1, &self.0, self.0.get_element_by_id(id).unwrap()).unwrap().border;
            (r.x, r.y)
        }

        /// How far down #k is for each position of #s.
        fn tops<const N: usize>(&mut self, scrolled: [f32; N]) -> [f32; N] {
            scrolled.map(|y| self.scroll("s", 0.0, y).at("k").1)
        }

        fn lefts<const N: usize>(&mut self, scrolled: [f32; N]) -> [f32; N] {
            scrolled.map(|x| self.scroll("s", x, 0.0).at("k").0)
        }
    }

    /// #k 50 px down in a box that is 200 px high, 40 px down in #s.
    fn block(style: &str) -> Laid {
        Laid::new(&format!(
            "<div id=s><p style='height:40px'></p><div id=c style='height:200px;overflow:clip'>\
             <p style='height:50px'></p><div id=k style='{style}'></div></div><p style='height:400px'></p></div>"
        ))
    }

    #[test]
    fn boxes_stay_in_view_as_far_as_their_containing_block_goes() {
        let mut p = block("top:10px");
        assert_eq!(p.tops([0.0, 80.0, 81.0, 150.0, 210.0, 220.0]), [90.0, 10.0, 10.0, 10.0, 10.0, 0.0]);
        // From the end; it doesn't go up beyond the beginning of the containing block.
        let mut p = block("bottom:10px");
        assert_eq!(p.tops([0.0, 19.0, 20.0, 50.0]), [70.0, 70.0, 70.0, 40.0]);
        let mut p = block("bottom:50px");
        assert_eq!(p.tops([0.0, 10.0, 20.0]), [40.0, 30.0, 30.0]);
        // Without insets it is where it is, and scrolling sideways is another matter.
        assert_eq!(block("").tops([0.0, 100.0]), [90.0, -10.0]);
        assert_eq!(block("left:10px").tops([0.0, 100.0]), [90.0, -10.0]);
        // It moves nothing else, and adds nothing to scroll to.
        let mut p = block("top:10px");
        let range = |p: &Laid| p.1.boxes[p.1.scrollers[0]].scroll_range.unwrap().max;
        assert_eq!(range(&p), (0.0, 540.0));
        p.scroll("s", 0.0, 210.0);
        p.1.find_scrollers();
        assert_eq!((range(&p), p.at("c").1), ((0.0, 540.0), -170.0));
    }

    #[test]
    fn insets_are_from_the_padding_of_the_scroll_container() {
        let mut p = block("top:10%");
        p.scroll("s", 0.0, 100.0);
        assert_eq!(p.at("k").1, 10.0);
        let html = "<div id=s style='padding:20px;border:5px solid'><div id=k style='top:10%'></div>\
             <p style='height:500px'></p></div>";
        let mut p = Laid::new(html);
        assert_eq!(p.tops([0.0, 100.0]), [35.0, 35.0]);
        let k = p.0.get_element_by_id("k").unwrap();
        let used = used_boxes(&p.1, k).unwrap().insets;
        assert_eq!(used, Some([Some(10.0), None, None, None]));
        assert_eq!(used_boxes(&p.1, p.0.get_element_by_id("s").unwrap()).unwrap().insets, None);
    }

    #[test]
    fn the_end_gives_way_if_there_is_no_room() {
        // 80 px high between insets that leave 50 px.
        let mut p = block("top:30px;bottom:20px;height:80px");
        assert_eq!(p.tops([0.0, 60.0, 100.0]), [40.0, 30.0, 30.0]);
        let html = |dir: &str| {
            format!(
                "<div id=s><div style='width:600px;display:flex;justify-content:center;direction:{dir}'>\
                 <div id=k style='left:30px;right:20px;width:80px'></div></div></div>"
            )
        };
        assert_eq!(Laid::new(&html("ltr")).lefts([0.0, 200.0, 300.0]), [30.0, 30.0, 30.0]);
        assert_eq!(Laid::new(&html("rtl")).lefts([0.0, 200.0, 300.0]), [0.0, 0.0, 0.0]);
    }

    #[test]
    fn margins_stay_in_the_containing_block() {
        let mut p = block("top:0;margin-bottom:30px");
        assert_eq!(p.tops([150.0, 190.0, 200.0]), [0.0, 0.0, -10.0]);
        // What is beyond it already doesn't move back.
        let mut p = block("top:0;margin-top:300px");
        assert_eq!(p.tops([0.0, 400.0]), [390.0, -10.0]);
    }

    #[test]
    fn sticky_boxes_in_sticky_boxes_move_along() {
        let html =
            "<div id=s><div id=o style='position:sticky;top:10px;height:60px'><p style='height:15px'></p>\
             <div id=k style='top:35px'></div></div><p style='height:500px'></p></div>";
        let mut p = Laid::new(html);
        assert_eq!((p.tops([0.0, 5.0, 100.0]), p.at("o").1), ([35.0, 35.0, 35.0], 10.0));
        // In lines, too: the outer one's offset counts once.
        let html = "<div id=s style='line-height:20px'><p style='height:50px'></p>\
             <div><span id=o style='position:sticky;top:10px'>a <i id=k style='display:inline-block;top:10px'></i>\
             </span></div><p style='height:500px'></p></div>";
        let p = &mut Laid::new(html);
        let (o, k) = (p.at("o").1, p.at("k").1);
        // (There is no more than the line in its containing block.)
        p.scroll("s", 0.0, 30.0);
        assert_eq!((p.at("o").1, p.at("k").1), (o - 30.0, k - 30.0));
    }

    #[test]
    fn inline_boxes_stick_with_their_text() {
        let html = "<div id=s style='line-height:20px'><div style='height:300px'><br>\
             <span id=k style='top:30px'>text <b id=b>bold</b></span></div><p style='height:500px'></p></div>";
        let mut p = Laid::new(html);
        let (k, b) = (p.at("k").1, p.at("b").1);
        let hit = |p: &Laid, y: f32| {
            element_at(&p.1, &p.0, 5.0, y).and_then(|n| p.0.attr(n, "id").map(str::to_string))
        };
        assert_eq!(hit(&p, 30.0).as_deref(), Some("k"));
        p.scroll("s", 0.0, 200.0);
        assert_eq!(p.at("k").1, 30.0);
        assert!((p.at("b").1 - 30.0 - (b - k)).abs() < 0.01);
        assert_eq!((hit(&p, 40.0).as_deref(), hit(&p, 5.0).as_deref()), (Some("k"), None));
        let found = &find::find_text(&p.1, "bold")[0][0];
        // (The text itself is a bit higher than the box around it.)
        assert!((p.1.place(found.0).rect(&found.1).y - p.at("b").1).abs() < 2.0);
    }

    #[test]
    fn parts_of_a_table_stay_in_the_table() {
        for tag in ["thead", "tr", "th"] {
            let html = "<style>table{border-spacing:0} td,th{height:30px;padding:0}</style><div id=s>\
                 <p style='height:40px'></p><table><thead><tr><th>H</th></tr></thead><tbody><tr><td><tr><td>\
                 <tr><td></tbody></table><p style='height:400px'></p></div>";
            let own = format!("<{tag} id=k style='position:sticky;top:5px;height:30px'>");
            let mut p = Laid::new(&html.replacen(&format!("<{tag}>"), &own, 1));
            assert_eq!(p.tops([0.0, 60.0, 120.0, 130.0]), [40.0, 5.0, 5.0, 0.0], "{tag}");
        }
    }

    #[test]
    fn items_stay_in_their_container() {
        let items = "<p style='height:100px'></p><div id=k style='top:0'></div><p style='height:100px'></p>";
        for style in ["display:grid", "display:flex;flex-direction:column"] {
            let html =
                format!("<div id=s><div style='{style}'>{items}</div><p style='height:400px'></p></div>");
            let mut p = Laid::new(&html);
            assert_eq!(p.tops([50.0, 150.0, 200.0, 210.0]), [50.0, 0.0, 0.0, -10.0], "{style}");
        }
    }

    #[test]
    fn each_axis_has_its_own_scroll_container() {
        let html = "<div id=s style='overflow:clip auto'><div id=x style='overflow:auto clip;width:100px'>\
             <div id=k style='top:10px;left:20px;width:10px'></div><p style='width:400px;height:400px'></p></div></div>";
        let mut p = Laid::new(html);
        p.scroll("s", 50.0, 60.0).scroll("x", 50.0, 60.0);
        assert_eq!(p.at("k"), (20.0, 10.0));
        assert_eq!(p.at("x"), (0.0, -60.0));
    }

    #[test]
    fn the_viewport_is_a_scrollport_too() {
        let html =
            "<p style='height:100px'></p><div id=k style='top:10px'></div><p style='height:2000px'></p>";
        let mut p = Laid::new(html);
        assert!(p.1.sticks_to_viewport());
        let size = document_size(&p.1);
        assert!(!p.1.stick((0.0, 50.0)));
        assert_eq!(p.at("k").1, 100.0);
        assert!(p.1.stick((0.0, 500.0)));
        assert!(!p.1.stick((0.0, 500.0)));
        assert_eq!((p.at("k").1, p.1.stuck(p.1.root), document_size(&p.1)), (510.0, (0.0, 0.0), size));
        // It isn't when all that scrolls is around something fixed, or in the page.
        assert!(!block("top:0").1.sticks_to_viewport());
        let fixed = "<div style='position:fixed;height:900px'><div id=k style='top:10px'></div></div>";
        let mut p = Laid::new(&format!("{fixed}<p style='height:2000px'></p>"));
        assert!(!p.1.sticks_to_viewport() && !p.1.stick((0.0, 500.0)));
        assert_eq!(p.at("k").1, 10.0);
    }

    /// Any tree with any styles: nothing panics, and each sticky box is where it was or as far as an
    /// inset and its containing block say.
    #[test]
    fn random_trees() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let displays = [
            "block",
            "inline",
            "inline-block",
            "flex",
            "grid",
            "table",
            "table-row",
            "table-cell",
            "contents",
        ];
        let positions = ["sticky", "sticky", "static", "relative", "absolute", "fixed"];
        let overflows = ["visible", "auto", "hidden", "clip", "clip auto", "scroll clip"];
        let lengths = ["auto", "0", "10px", "-30px", "50%", "1e9px", "calc(20% - 5px)"];
        for _ in 0..300 {
            let (mut html, mut open) = (String::new(), 0);
            for _ in 0..12 {
                if open > 0 && next(3) == 0 {
                    html += "</div>";
                    open -= 1;
                }
                let mut of = |list: &[&str]| list[next(list.len() as u64) as usize].to_string();
                html += &format!(
                    "<div style='display:{};position:{};overflow:{};top:{};bottom:{};left:{};right:{};margin:{};direction:{}'>x ",
                    of(&displays), of(&positions), of(&overflows), of(&lengths), of(&lengths), of(&lengths),
                    of(&lengths), of(&lengths), of(&["ltr", "rtl"]),
                );
                html += &format!("<p style='width:{0}px;height:{0}px'></p>", next(300));
                open += 1;
            }
            let mut p = Laid::new(&html);
            let size = document_size(&p.1);
            for _ in 0..4 {
                for i in p.1.scrollers.clone() {
                    let to = (next(400) as f32 - 200.0, next(400) as f32 - 200.0);
                    let b = &mut p.1.boxes[i];
                    b.scroll = b.scroll_range.unwrap().clamp(to);
                }
                p.1.place_sticky();
                p.1.stick((next(500) as f32, next(500) as f32));
                for b in p.1.boxes.iter().filter(|b| b.is_sticky()) {
                    let (dx, dy) = b.rel_offset;
                    assert!(dx.is_finite() && dy.is_finite(), "{html}");
                    let s = &b.style;
                    assert!(dy <= 0.0 || !s.top.is_auto(), "{html}");
                    assert!(dy >= 0.0 || !s.bottom.is_auto(), "{html}");
                    assert!(dx <= 0.0 || !s.left.is_auto(), "{html}");
                    assert!(dx >= 0.0 || !s.right.is_auto(), "{html}");
                }
                assert_eq!(document_size(&p.1), size, "{html}");
                hit_test(&p.1, &p.0, next(800) as f32, next(600) as f32);
            }
        }
    }
}
