//! Intrinsic sizes: min-/max-content widths (CSS Sizing 3) and replaced
//! element sizing (CSS 2 §10.3.2, §10.6.2).

use crate::block::{lpa, Layout};
use crate::tree::{BoxId, BoxKind, Control, Replaced};
use bb_style::BoxSizing;

/// (min-content, max-content) border-box widths of `id`.
pub fn intrinsic_widths(l: &mut Layout, id: BoxId) -> (f32, f32) {
    if let Some(c) = l.tree.boxes[id].intrinsic {
        return c;
    }
    l.resolve_box_model(id, 0.0);
    let extra = l.horiz_extra(id);
    let kind = l.tree.boxes[id].kind.clone();
    let style = l.tree.boxes[id].style.clone();
    // (Percentages of a height that is known count.)
    let around = l.tree.boxes[id].parent.filter(|_| crate::block::percent_high(&style));
    let around = around.and_then(|p| l.definite_height(p, 0));
    let (mut min, mut max) = match &kind {
        BoxKind::Replaced(_) => {
            let (w, _) = replaced_size(l, id, None, (0.0, around));
            // CSS Sizing 3 §5.2.2 "Compressible Replaced Elements".
            let shrinks =
                style.width.has_percent() || style.max_width.as_ref().is_some_and(|m| m.has_percent());
            let least = match l.width_limits(id, 0.0).0 {
                _ if !shrinks || style.min_fit.is_some() => w,
                Some(least) if !style.min_width.has_percent() => least,
                _ => extra,
            };
            (least.min(w) - extra, w - extra)
        }
        BoxKind::Table => crate::table::table_intrinsic(l, id),
        BoxKind::Text(_) | BoxKind::LineBreak => (0.0, 0.0),
        BoxKind::Flex => {
            let kids = l.tree.boxes[id].children.clone();
            let row = matches!(
                style.flex_direction,
                bb_style::FlexDirection::Row | bb_style::FlexDirection::RowReverse
            );
            let mut mn: f32 = 0.0;
            let mut mx: f32 = 0.0;
            let gap = style.column_gap.resolve(0.0).unwrap_or(0.0);
            for (i, c) in kids.iter().enumerate() {
                if l.tree.boxes[*c].is_out_of_flow() {
                    continue;
                }
                let (a, b) = intrinsic_widths(l, *c);
                let m = l.tree.boxes[*c].margin[1] + l.tree.boxes[*c].margin[3];
                if row {
                    mn = mn.max(a + m);
                    mx += b + m + if i > 0 { gap } else { 0.0 };
                } else {
                    mn = mn.max(a + m);
                    mx = mx.max(b + m);
                }
            }
            (mn, mx)
        }
        BoxKind::Grid => crate::grid::grid_intrinsic(l, id),
        _ => {
            if l.has_inline_content(id) {
                crate::inline::inline_intrinsic(l, id)
            } else {
                let kids = l.tree.boxes[id].children.clone();
                let mut mn: f32 = 0.0;
                let mut mx: f32 = 0.0;
                let mut float_line: f32 = 0.0;
                for c in kids {
                    let b = &l.tree.boxes[c];
                    if matches!(b.style.position, bb_style::Position::Absolute | bb_style::Position::Fixed) {
                        continue;
                    }
                    let is_float = b.style.float != bb_style::Float::None;
                    let (a, bmax) = intrinsic_widths(l, c);
                    let s = l.tree.boxes[c].style.clone();
                    let ml = lpa(&s.margin[3], 0.0).unwrap_or(0.0);
                    let mr = lpa(&s.margin[1], 0.0).unwrap_or(0.0);
                    mn = mn.max(a + ml + mr);
                    if is_float {
                        float_line += bmax + ml + mr;
                        mx = mx.max(float_line);
                    } else {
                        float_line = 0.0;
                        mx = mx.max(bmax + ml + mr);
                    }
                }
                (mn, mx)
            }
        }
    };
    l.tree.boxes[id].fitting_extra = extra;
    l.tree.boxes[id].content_min = min + extra;
    // CSS Sizing 4 §5.2, §5.4: a height that is known says how wide it is, or at least the limits of
    // the height do. (A `width` that is a percentage is as good as `auto` here.)
    if (style.width.is_auto() || style.width.has_percent()) && !matches!(kind, BoxKind::Replaced(_)) {
        if let Some(ratio) = l.ratio(id) {
            let w = l.specified_border_height(id, around).map(|h| {
                let w = ratio.width(l.clamp_height(id, h, around), l.extra(id));
                let least = if l.has_automatic_minimum(id, 0) { min + extra } else { 0.0 };
                w.max(least)
            });
            max = max.max(min);
            (min, max) = match w {
                Some(w) => (w, w),
                None => (l.transferred(id, min + extra, around), l.transferred(id, max + extra, around)),
            };
            (min, max) = (min - extra, max - extra);
        }
    }
    l.tree.boxes[id].fitting = (min + extra, max.max(min) + extra);
    if matches!(kind, BoxKind::Replaced(_)) {
        // (Its own sizes are in there already.)
        let r = l.tree.boxes[id].fitting;
        l.tree.boxes[id].intrinsic = Some(r);
        return r;
    }
    let fitting = (min, max.max(min));
    match style.fit_width {
        Some(bb_style::Fit::MinContent) => max = min,
        Some(bb_style::Fit::MaxContent) => min = max,
        _ => {}
    }
    let inner = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - extra).max(0.0) } else { v };
    // Specified widths override content sizes (percentages behave as auto here).
    if !style.width.has_percent() {
        if let Some(w) = lpa(&style.width, 0.0) {
            let bw = inner(w);
            if matches!(kind, BoxKind::TableCell { .. }) {
                // Cells: the specified width acts as a minimum preferred width.
                max = max.max(bw).max(min);
                min = min.max(0.0);
            } else {
                min = if matches!(kind, BoxKind::Table) { min.max(bw) } else { bw };
                max = bw.max(if matches!(kind, BoxKind::Table) { min } else { 0.0 });
            }
        }
    }
    if let Some(mxw) = &style.max_width {
        if !mxw.has_percent() {
            let v = inner(mxw.resolve(0.0));
            max = max.min(v);
            min = min.min(v);
        }
    }
    if !style.min_width.has_percent() {
        if let Some(v) = lpa(&style.min_width, 0.0).map(inner) {
            min = min.max(v);
            max = max.max(v);
        }
    }
    if let Some(f) = style.max_fit {
        let most = if f == bb_style::Fit::MinContent { fitting.0 } else { fitting.1 };
        (min, max) = (min.min(most), max.min(most));
    }
    if let Some(f) = style.min_fit {
        let least = if f == bb_style::Fit::MaxContent { fitting.1 } else { fitting.0 };
        (min, max) = (min.max(least), max.max(least));
    }
    let max = max.max(min);
    let r = (min + extra, max + extra);
    l.tree.boxes[id].intrinsic = Some(r);
    r
}

fn text_width(l: &Layout, text: &str, style: &bb_style::ComputedStyle) -> f32 {
    crate::inline::shape(l.tree.fonts.as_deref(), text, style).width
}

/// The natural width and height of a replaced element, and the least that its contents take up.
pub fn natural_size(l: &Layout, id: BoxId) -> (Option<f32>, Option<f32>) {
    let b = &l.tree.boxes[id];
    let (BoxKind::Replaced(r), style) = (&b.kind, &b.style) else { return (None, None) };
    match r {
        Replaced::Image { image: Some(img), .. } => (Some(img.width as f32), Some(img.height as f32)),
        Replaced::Image { image: None, attr_size, alt, broken } => {
            let (aw, ah) = *attr_size;
            if *broken && aw.is_none() && ah.is_none() {
                // Broken image without dimensions: render its alt text inline.
                return match alt.as_deref().filter(|a| !a.trim().is_empty()) {
                    Some(a) => {
                        let (asc, desc) = crate::inline::inline_extents(l.tree.fonts.as_deref(), style);
                        (Some(text_width(l, a, style) + 4.0), Some(asc + desc))
                    }
                    None => (Some(0.0), Some(0.0)),
                };
            }
            // Loading (or broken with size hints): a sized placeholder.
            (aw.or(Some(0.0)), ah.or(Some(0.0)))
        }
        Replaced::Control(c) => {
            let (asc, desc, normal, _) = crate::inline::metrics(l.tree.fonts.as_deref(), style);
            let line = style.line_height_px(normal).max(asc + desc);
            let zero = || text_width(l, "0", style);
            let (w, h) = match c {
                Control::TextField { size, .. } => (zero() * *size as f32, line),
                Control::TextArea { cols, rows, .. } => (zero() * *cols as f32, line * *rows as f32),
                Control::Checkbox { .. } => (13.0, 13.0),
                Control::Select { label, options } => {
                    let widest = options
                        .iter()
                        .map(|o| text_width(l, o, style))
                        .fold(text_width(l, label, style), f32::max);
                    (widest + 18.0, line)
                }
            };
            (Some(w), Some(h))
        }
        Replaced::Svg { size, .. } => *size,
        Replaced::Placeholder { default, .. } | Replaced::Frame { default } => {
            (Some(default.0), Some(default.1))
        }
    }
}

/// Border-box size of a replaced element (CSS 2 §10.3.2, §10.4, §10.6.2; CSS Sizing 4 §5). `used_w`
/// is a border-box width already chosen by the caller (e.g. block layout), `cb` resolves
/// percentages.
pub fn replaced_size(
    l: &mut Layout,
    id: BoxId,
    used_w: Option<f32>,
    (cb_w, cb_h): (f32, Option<f32>),
) -> (f32, f32) {
    l.resolve_box_model(id, cb_w);
    let extra = l.extra(id);
    let style = l.tree.boxes[id].style.clone();
    let known = |percent: bool| !percent || cb_w > 0.0;
    let outer = |v: f32| match style.box_sizing {
        BoxSizing::BorderBox => v.max(extra.0),
        BoxSizing::ContentBox => v + extra.0,
    };
    let least_w = lpa(&style.min_width, cb_w).filter(|_| known(style.min_width.has_percent())).map(outer);
    let most_w = style.max_width.as_ref().filter(|m| known(m.has_percent())).map(|m| outer(m.resolve(cb_w)));
    let (least_h, most_h) = l.height_limits(id, cb_h);
    // (The least wins.)
    let within = |v: f32, least: Option<f32>, most: Option<f32>| {
        v.min(most.unwrap_or(f32::INFINITY)).max(least.unwrap_or(0.0))
    };
    let sw = if known(style.width.has_percent()) { l.specified_border_width(id, cb_w) } else { None };
    let sh = l.specified_border_height(id, cb_h).map(|h| within(h, least_h, most_h).max(extra.1));
    let ratio = l.ratio(id);
    let (iw, ih) = natural_size(l, id);
    let (iw, ih) = (iw.map(|w| w + extra.0), ih.map(|h| h + extra.1));
    // (Form controls aren't replaced elements for this: CSS Sizing 4 §5.3.)
    let control = matches!(l.tree.boxes[id].kind, BoxKind::Replaced(Replaced::Control(_)));
    let own = |l: &Layout, axis: usize| {
        let size = if axis == 0 { iw } else { ih };
        let counts = control && style.aspect_ratio.quotient().is_some() && l.has_automatic_minimum(id, axis);
        size.filter(|_| counts).unwrap_or(0.0)
    };
    // Its width by the height, or that it has naturally.
    let of = |h: f32| ratio.map(|r| r.width(h, extra));
    let auto = match sh {
        Some(h) => of(h).or(iw).unwrap_or(300.0 + extra.0),
        None => {
            // (One that has nothing but a ratio is as wide as there is room.)
            let m = &l.tree.boxes[id].margin;
            let room = ratio.map(|_| cb_w - m[1] - m[3]);
            // What the limits of the height come to counts too, as far as those of the width let it.
            let w = iw.or(ih.and_then(of)).or(room).unwrap_or(300.0 + extra.0);
            within(w, least_h.and_then(of), most_h.and_then(of))
        }
    };
    let least_w = style.min_fit.map(|_| auto).or(least_w);
    let most_w = style.max_fit.map(|_| auto).or(most_w);
    let w = used_w.unwrap_or_else(|| within(sw.unwrap_or_else(|| auto.max(own(l, 0))), least_w, most_w));
    let h = sh.unwrap_or_else(|| {
        let of = ratio.map(|r| r.height(w, extra));
        let h = of.or(ih).unwrap_or(150.0 + extra.1);
        within(h.max(own(l, 1)), least_h, most_h)
    });
    (w.max(extra.0), h.max(extra.1))
}
