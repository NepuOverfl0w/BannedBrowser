//! What a preferred aspect ratio does to the sizes of a box (CSS Sizing 4 §5).

use crate::block::{lpa, Layout};
use crate::scroll::scrolls;
use crate::tree::{BoxId, BoxKind, Control, Replaced};
use bb_style::{BoxSizing, ComputedStyle};

/// The preferred aspect ratio of a box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ratio {
    /// The width for a height of 1.
    of: f32,
    /// It is that of the content box, whatever `box-sizing` says.
    content: bool,
}

/// The natural aspect ratio of a replaced element.
pub fn natural_ratio(r: &Replaced) -> Option<f32> {
    let of = |w: f32, h: f32| Some(w / h).filter(|r| r.is_finite() && *r > 0.0);
    match r {
        Replaced::Image { image: Some(img), .. } => of(img.width as f32, img.height as f32),
        Replaced::Image { attr_size: (Some(w), Some(h)), .. } => of(*w, *h),
        Replaced::Control(Control::Checkbox { .. }) => Some(1.0),
        Replaced::Svg { size: (Some(w), Some(h)), .. } => of(*w, *h),
        Replaced::Svg { ratio, .. } => *ratio,
        _ => None,
    }
}

impl Ratio {
    /// That of something with this style, and a natural one if it is replaced (§5.1).
    pub fn new(s: &ComputedStyle, natural: Option<f32>) -> Option<Ratio> {
        let own = s.aspect_ratio;
        if let Some(of) = natural.filter(|_| own.auto || own.quotient().is_none()) {
            return Some(Ratio { of, content: true });
        }
        let content = own.auto || s.box_sizing == BoxSizing::ContentBox;
        let of = own.quotient()? as f32;
        (of.is_finite() && of > 0.0).then_some(Ratio { of, content })
    }

    /// The width of a border box that is `h` high, with that much padding and border along each axis.
    pub fn width(&self, h: f32, (x, y): (f32, f32)) -> f32 {
        match self.content {
            true => (h - y).max(0.0) * self.of + x,
            false => (h * self.of).max(x),
        }
        .min(MOST)
    }

    /// The height of one that is `w` wide.
    pub fn height(&self, w: f32, (x, y): (f32, f32)) -> f32 {
        match self.content {
            true => (w - x).max(0.0) / self.of + y,
            false => (w / self.of).max(y),
        }
        .min(MOST)
    }
}

/// (Ratios can be anything: sizes stay what the rest of layout can count with.)
const MOST: f32 = 33_554_432.0;

impl Layout<'_> {
    /// The preferred aspect ratio of box `id`, if it has one.
    pub fn ratio(&self, id: BoxId) -> Option<Ratio> {
        let b = &self.tree.boxes[id];
        let natural = match &b.kind {
            // (An image that isn't there is only its alternative text, in an inline box.)
            BoxKind::Replaced(Replaced::Image { image: None, broken: true, attr_size, .. })
                if (attr_size.0.is_none() || attr_size.1.is_none())
                    && b.style.display == bb_style::Display::Inline =>
            {
                return None
            }
            BoxKind::Replaced(r) => natural_ratio(r),
            // (It doesn't apply to inline boxes and those in tables.)
            BoxKind::Inline
            | BoxKind::Text(_)
            | BoxKind::LineBreak
            | BoxKind::TableCell { .. }
            | BoxKind::TableRow
            | BoxKind::TableRowGroup
            | BoxKind::TableColumn { .. }
            | BoxKind::TableColumnGroup => return None,
            _ if b.anonymous => return None,
            _ => None,
        };
        Ratio::new(&b.style, natural)
    }

    /// The padding and border of `id` along each axis.
    pub fn extra(&self, id: BoxId) -> (f32, f32) {
        (self.horiz_extra(id), self.vert_extra(id))
    }

    /// How high `id` is for its width: that of its border box, by its ratio.
    pub fn ratio_height(&self, id: BoxId) -> Option<f32> {
        Some(self.ratio(id)?.height(self.tree.boxes[id].w, self.extra(id)))
    }

    /// The least and most that the border box of `id` may be high, as far as that is definite.
    pub fn height_limits(&self, id: BoxId, cb_h: Option<f32>) -> (Option<f32>, Option<f32>) {
        let s = self.style(id);
        let extra = self.vert_extra(id);
        let outer = |v: f32| match s.box_sizing {
            BoxSizing::BorderBox => v.max(extra),
            BoxSizing::ContentBox => v + extra,
        };
        let known = |percent: bool| !percent || cb_h.is_some();
        let base = cb_h.unwrap_or(0.0);
        let least = lpa(&s.min_height, base).filter(|_| known(s.min_height.has_percent()));
        let most = s.max_height.as_ref().filter(|m| known(m.has_percent())).map(|m| m.resolve(base));
        (least.map(outer), most.map(outer))
    }

    /// The same for its width, where that doesn't depend on what is in it.
    pub fn width_limits(&self, id: BoxId, cb_w: f32) -> (Option<f32>, Option<f32>) {
        let s = self.style(id);
        let extra = self.horiz_extra(id);
        let outer = |v: f32| match s.box_sizing {
            BoxSizing::BorderBox => v.max(extra),
            BoxSizing::ContentBox => v + extra,
        };
        (lpa(&s.min_width, cb_w).map(outer), s.max_width.as_ref().map(|m| outer(m.resolve(cb_w))))
    }

    /// Whether the contents of `id` have a say in how small it can be along an axis: its minimum size
    /// is `auto`, and it doesn't scroll (§5.3).
    pub fn has_automatic_minimum(&self, id: BoxId, axis: usize) -> bool {
        let s = self.style(id);
        match axis {
            0 => s.min_width.is_auto() && s.min_fit.is_none() && !scrolls(s.overflow_x),
            _ => s.min_height.is_auto() && !scrolls(s.overflow_y),
        }
    }

    /// How wide `id` is if its width is `auto`, by its ratio and a height that is definite.
    pub fn ratio_width(&mut self, id: BoxId, cb_h: Option<f32>) -> Option<f32> {
        let ratio = self.ratio(id)?;
        let h = self.specified_border_height(id, cb_h)?;
        let w = ratio.width(self.clamp_height(id, h, cb_h), self.extra(id));
        let replaced = matches!(self.tree.boxes[id].kind, BoxKind::Replaced(_));
        if replaced || !self.has_automatic_minimum(id, 0) {
            return Some(w);
        }
        Some(w.max(self.content_width(id)))
    }

    /// The min-content width of `id` for what is in it, whatever its own sizes and ratio are.
    pub fn content_width(&mut self, id: BoxId) -> f32 {
        self.preferred_widths(id);
        let b = &self.tree.boxes[id];
        b.content_min + self.horiz_extra(id) - b.fitting_extra
    }

    /// §5.4 "Min/Max Size Transfers": width `w`, which isn't definite, with the limits of the height.
    pub fn transferred(&self, id: BoxId, w: f32, cb_h: Option<f32>) -> f32 {
        let Some(ratio) = self.ratio(id) else { return w };
        let (least, most) = self.height_limits(id, cb_h);
        let width = |h: f32| ratio.width(h, self.extra(id));
        let w = most.map_or(w, |h| w.min(width(h)));
        least.map_or(w, |h| w.max(width(h)))
    }

    /// The width of `id`, for `width: auto` and the like: by its ratio, or else `otherwise`.
    pub fn auto_width(
        &mut self,
        id: BoxId,
        cb: (f32, Option<f32>),
        otherwise: impl FnOnce(&mut Self) -> f32,
    ) -> f32 {
        let w = match self.ratio_width(id, cb.1) {
            Some(w) => w,
            None => {
                let w = otherwise(self);
                self.transferred(id, w, cb.1)
            }
        };
        self.clamp_width(id, w, cb.0)
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::laid_out;
    use crate::*;

    /// The size of #k, and where it is, in a page that is 800 px wide.
    fn rect(html: &str) -> (f32, f32, f32, f32) {
        let css = "<!doctype html><style>body,p{margin:0} p{width:10px;height:10px}</style>";
        let (doc, tree) = laid_out(&format!("{css}{html}"));
        let k = doc.get_element_by_id("k").unwrap();
        let r = element_box(&tree, &doc, k).unwrap().border;
        (r.x, r.y, r.w, r.h)
    }

    fn size(html: &str) -> (f32, f32) {
        let (_, _, w, h) = rect(html);
        (w, h)
    }

    /// What is between the tags of #k doesn't matter if there is nothing.
    fn empty(style: &str) -> (f32, f32) {
        size(&format!("<div id=k style='{style}'></div>"))
    }

    #[test]
    fn blocks() {
        assert_eq!(empty("aspect-ratio:4/1"), (800.0, 200.0));
        assert_eq!(empty("aspect-ratio:auto 4/1"), (800.0, 200.0));
        assert_eq!(empty("width:100px;aspect-ratio:2"), (100.0, 50.0));
        assert_eq!(empty("height:100px;aspect-ratio:2"), (200.0, 100.0));
        assert_eq!(empty("width:100px;height:30px;aspect-ratio:2"), (100.0, 30.0));
        // One that comes to nothing is none (CSS Sizing 4 §5.1).
        assert_eq!(empty("width:100px;aspect-ratio:0/1"), (100.0, 0.0));
        assert_eq!(empty("width:100px;aspect-ratio:1/0"), (100.0, 0.0));
        // It is that of the box that `box-sizing` says, but of the content box with `auto`.
        let padded = "width:100px;padding:10px 0 0 20px;";
        assert_eq!(empty(&format!("{padded}aspect-ratio:2")), (120.0, 60.0));
        assert_eq!(empty(&format!("{padded}box-sizing:border-box;aspect-ratio:2")), (100.0, 50.0));
        assert_eq!(empty(&format!("{padded}box-sizing:border-box;aspect-ratio:auto 2")), (100.0, 50.0));
    }

    #[test]
    fn contents_and_limits() {
        // §5.3: what is in it can make it higher, unless it scrolls or `min-height` says otherwise.
        let holds = |style: &str| {
            size(&format!(
                "<div id=k style='width:40px;aspect-ratio:2;{style}'><p style='height:90px'></p></div>"
            ))
        };
        assert_eq!(holds(""), (40.0, 90.0));
        assert_eq!(holds("min-height:0"), (40.0, 20.0));
        assert_eq!(holds("overflow:auto"), (40.0, 20.0));
        assert_eq!(holds("max-height:50px"), (40.0, 50.0));
        // §5.4: the limits of the height count for a width that isn't definite.
        assert_eq!(empty("float:left;aspect-ratio:2;min-height:50px"), (100.0, 50.0));
        assert_eq!(empty("max-height:50px;aspect-ratio:2"), (100.0, 50.0));
        assert_eq!(empty("height:100px;aspect-ratio:2;max-width:50px"), (50.0, 100.0));
        // The height is definite for what is in it (§5.2).
        let inner = "<div style='width:100px;aspect-ratio:2'><div id=k style='height:50%'></div></div>";
        assert_eq!(size(inner), (100.0, 25.0));
    }

    #[test]
    fn floats_and_positioned_boxes() {
        assert_eq!(empty("float:left;height:50px;aspect-ratio:3"), (150.0, 50.0));
        // (A percentage of padding stays what it is when the least width is asked for.)
        assert_eq!(empty("display:table;width:100px;padding:1%"), (116.0, 16.0));
        assert_eq!(empty("display:inline-block;height:50px;aspect-ratio:3"), (150.0, 50.0));
        let abs = |style: &str| {
            size(&format!(
                "<div style='position:relative;width:200px;height:100px'>\
                 <div id=k style='position:absolute;{style}'></div></div>"
            ))
        };
        assert_eq!(abs("left:0;right:0;aspect-ratio:4"), (200.0, 50.0));
        assert_eq!(abs("top:0;bottom:0;aspect-ratio:1/2"), (50.0, 100.0));
        assert_eq!(abs("inset:0;aspect-ratio:4"), (200.0, 50.0));
        assert_eq!(abs("width:50%;aspect-ratio:1"), (100.0, 100.0));
    }

    #[test]
    fn flex_and_grid_items() {
        let item = |around: &str, style: &str| {
            size(&format!("<div style='width:300px;{around}'><div id=k style='{style}'></div></div>"))
        };
        // A stretched height is definite, and so is what comes of flexing.
        assert_eq!(item("display:flex;height:100px", "aspect-ratio:2"), (200.0, 100.0));
        assert_eq!(item("display:flex", "flex:1;aspect-ratio:3"), (300.0, 100.0));
        assert_eq!(item("display:flex;align-items:start", "width:100px;aspect-ratio:2"), (100.0, 50.0));
        let column = "display:flex;flex-direction:column;";
        assert_eq!(item(column, "aspect-ratio:3"), (300.0, 100.0));
        let tall = format!("{column}height:120px;align-items:start");
        assert_eq!(item(&tall, "flex:1;aspect-ratio:2"), (240.0, 120.0));
        // `normal` alignment leaves the height to the ratio, `stretch` doesn't.
        assert_eq!(item("display:grid;height:200px", "aspect-ratio:3"), (300.0, 100.0));
        assert_eq!(item("display:grid;height:200px", "aspect-ratio:3;align-self:stretch"), (600.0, 200.0));
        assert_eq!(item("display:grid;height:200px", "aspect-ratio:3;place-self:stretch"), (300.0, 200.0));
    }

    /// CSS Flexbox 1 §9.7: what is at its minimum or maximum leaves the rest to the others; and §4.5.
    #[test]
    fn flexible_lengths() {
        let two = |first: &str, k: &str| {
            size(&format!(
                "<div style='display:flex;width:300px'><div style='{first}'></div><div id=k style='{k}'><p></p></div></div>"
            ))
            .0
        };
        assert_eq!(two("flex:1", "flex:1"), 150.0);
        assert_eq!(two("flex:1;max-width:50px", "flex:1"), 250.0);
        assert_eq!(two("flex:1;min-width:200px", "flex:1"), 100.0);
        assert_eq!(two("flex:0.25", "flex:0.25"), 75.0);
        assert_eq!(two("width:300px;flex-shrink:0", "width:100px"), 10.0);
        assert_eq!(two("width:300px;flex-shrink:0", "width:100px;min-width:0"), 0.0);
        assert_eq!(two("width:300px;flex-shrink:0", "width:5px"), 5.0);
        // The same downwards; percentages are of what comes of it.
        let column = |height: &str, k: &str| {
            size(&format!(
                "<div style='display:flex;flex-direction:column;height:{height}'><p style='flex:none'></p>\
                 <div style='{k}'><div id=k style='height:50%'><p></p></div></div></div>"
            ))
            .1
        };
        assert_eq!(column("110px", "flex:1"), 50.0);
        assert_eq!(column("110px", "flex:1;max-height:60px"), 30.0);
        assert_eq!(column("auto", "flex:1"), 10.0);
    }

    #[test]
    fn replaced_boxes() {
        assert_eq!(size("<canvas id=k width=50 height=100 style='width:20px'></canvas>"), (20.0, 40.0));
        let square = "width=50 height=100 style='width:20px;aspect-ratio:1'";
        assert_eq!(size(&format!("<canvas id=k {square}></canvas>")), (20.0, 20.0));
        // With `auto` its own comes first.
        let own = "width=50 height=100 style='width:20px;aspect-ratio:auto 1'";
        assert_eq!(size(&format!("<canvas id=k {own}></canvas>")), (20.0, 40.0));
        // Limits keep it, as long as they can (CSS 2 §10.4).
        let limit = |s: &str| size(&format!("<canvas id=k width=50 height=100 style='{s}'></canvas>"));
        assert_eq!(limit("max-height:50px"), (25.0, 50.0));
        assert_eq!(limit("min-width:100px"), (100.0, 200.0));
        assert_eq!(limit("min-width:100px;max-height:50px"), (100.0, 50.0));
        // Heights can be percentages of one that is definite.
        let within = |h: &str| {
            let k = "<canvas id=k width=50 height=100 style='height:50%'></canvas>";
            size(&format!("<div style='height:{h}'>{k}</div>"))
        };
        assert_eq!((within("100px"), within("auto")), ((25.0, 50.0), (50.0, 100.0)));
    }

    /// Any tree with any sizes: nothing panics, all sizes are finite, it doesn't take forever, and what
    /// layout remembers of its items changes nothing.
    #[test]
    fn random_trees() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let displays = ["block", "inline-block", "flex", "flex", "grid", "table", "table-cell", "inline"];
        let ratios = ["auto", "1", "2/1", "auto 1/3", "0/1", "1/0", "1e30/1e-30", "0.00001"];
        let lengths = ["auto", "auto", "0", "10px", "50%", "100%", "1e9px", "calc(20% + 5px)", "min-content"];
        let flows =
            ["row", "column", "column wrap", "row-reverse wrap", "column-reverse", "row wrap-reverse"];
        let aligns = ["normal", "stretch", "start", "end", "center", "baseline", "last baseline", "safe end"];
        let spreads = ["normal", "center", "flex-end", "space-between", "space-around", "space-evenly"];
        let margins = ["0", "0", "auto", "0 auto", "auto 0 0", "5px -3px", "2%"];
        let modes = ["horizontal-tb", "horizontal-tb", "horizontal-tb", "vertical-rl", "vertical-lr"];
        let flexes = ["none", "1", "1 1 auto", "0 1 50%", "1 0 content", "0.5"];
        let edges = ["0", "1px", "3%"];
        let tag = |next: &mut dyn FnMut(usize) -> usize| {
            let mut of = |list: &[&'static str]| list[next(list.len())];
            format!(
                "<div style='display:{};aspect-ratio:{};width:{};height:{};min-width:{};min-height:{};flex-flow:{};\
                 align-items:{};justify-items:{};flex:{};padding:{};position:{};float:{};overflow:{};box-sizing:{};\
                 align-content:{};justify-content:{};align-self:{};margin:{};max-height:{};writing-mode:{};\
                 direction:{};gap:{}'>",
                of(&displays), of(&ratios), of(&lengths), of(&lengths), of(&lengths), of(&lengths), of(&flows),
                of(&aligns), of(&aligns), of(&flexes), of(&edges), of(&["static", "static", "static", "absolute"]),
                of(&["none", "none", "left"]), of(&["visible", "visible", "auto"]),
                of(&["content-box", "border-box"]), of(&spreads), of(&spreads), of(&aligns), of(&margins),
                of(&["none", "none", "none", "50px", "50%"]), of(&modes), of(&["ltr", "ltr", "rtl"]),
                of(&["0", "0", "3px", "10%"]),
            )
        };
        let check = |html: &str| {
            let (_, tree) = laid_out(html);
            for b in &tree.boxes {
                assert!([b.x, b.y, b.w, b.h].iter().all(|v| v.is_finite()), "{html}");
            }
        };
        for _ in 0..400 {
            let (mut html, mut open) = (String::new(), 0);
            for _ in 0..12 {
                if open > 0 && next(3) == 0 {
                    html += "</div>";
                    open -= 1;
                }
                html += &tag(&mut next);
                html +=
                    ["x ", "<canvas width=20 height=10 style='height:50%'></canvas>", "<input>", ""][next(4)];
                open += 1;
            }
            check(&html);
            // (Not with sizes that floats can't add up.)
            let sane = html.replace("1e9px", "60px").replace("0.00001", "3").replace("1e30/1e-30", "1/2");
            let rects = |forgets: bool| {
                crate::flex::FORGETS.set(forgets);
                let (_, tree) = laid_out(&sane);
                crate::flex::FORGETS.set(false);
                // (Where inline boxes without a size of their own are says nothing.)
                let placed = |b: &crate::tree::LBox| {
                    if b.w > 0.0 || b.h > 0.0 {
                        [b.x, b.y, b.w, b.h]
                    } else {
                        [0.0; 4]
                    }
                };
                tree.boxes.iter().map(placed).collect::<Vec<_>>()
            };
            for (a, b) in rects(false).iter().zip(&rects(true)) {
                let near = a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.1);
                assert!(near, "{a:?} and {b:?} in {sane}");
            }
        }
        // Deep ones of one to three kinds, where work that is done twice at each level would never end.
        for _ in 0..60 {
            let kinds: Vec<String> = (0..1 + next(3)).map(|_| tag(&mut next)).collect();
            let html: String = (0..30).map(|i| kinds[i % kinds.len()].as_str()).collect();
            check(&format!("<!doctype html><body style='height:500px'>{html}x"));
        }
    }
}
