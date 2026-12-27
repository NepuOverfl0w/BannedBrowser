//! The display list: a flat, ordered list of drawing commands in CSS px,
//! produced by layout (stacking order already resolved) and replayed onto a
//! [`Canvas`] with a scroll offset and device scale.

use crate::canvas::{Canvas, Color, ImageData, Paint, Stop};
use crate::glyphs::{draw_glyphs, draw_glyphs_on, PlacedGlyph};
use crate::path::{Path, Point, Radii, Rect};
use crate::plane::Plane;
use crate::tilted::Tilted;
use bb_text::FontId;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyle {
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderSide {
    pub width: f32,
    pub color: Color,
    pub style: BorderStyle,
}

/// A run of glyphs sharing a size and color (positions in CSS px).
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphRun {
    pub glyphs: Vec<(FontId, u16, f32, f32)>,
    pub size: f32,
    pub color: Color,
    pub bold: bool,
    pub italic: bool,
}

#[derive(Debug, Clone)]
pub enum Item {
    Rect {
        rect: Rect,
        color: Color,
    },
    RoundedRect {
        rect: Rect,
        radii: Radii,
        paint: Paint,
    },
    /// Gradient over `rect` (paint coordinates in CSS px).
    Gradient {
        rect: Rect,
        radii: Radii,
        paint: Paint,
    },
    Border {
        rect: Rect,
        radii: Radii,
        sides: [Option<BorderSide>; 4],
    },
    Text(GlyphRun),
    Image {
        image: ImageData,
        dst: Rect,
        clip: Rect,
        opacity: f32,
        smooth: bool,
    },
    /// A tiled background image.
    TiledImage {
        image: ImageData,
        area: Rect,
        tile: Rect,
        repeat_x: bool,
        repeat_y: bool,
    },
    Line {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: Color,
        dashed: bool,
    },
    Shadow {
        rect: Rect,
        radii: Radii,
        blur: f32,
        color: Color,
        box_rect: Rect,
        box_radii: Radii,
    },
    Path {
        path: Path,
        paint: Paint,
    },
    PushClip {
        rect: Rect,
        radii: Option<Radii>,
    },
    PopClip,
    PushOpacity(f32),
    PopOpacity,
    /// What follows, up to the matching `PopFixed`, doesn't scroll with the document (CSS
    /// `position: fixed`): it is where it would be if that weren't scrolled.
    PushFixed,
    PopFixed,
    /// What follows, up to the matching `PopTransform`, is on a plane that is seen in the page like
    /// this (also inside of another such pair).
    PushTransform(Plane),
    PopTransform,
    /// A nested document (iframe / frame) drawn by the caller of
    /// [`render_with`]; `id` identifies the frame to its owner.
    SubDocument {
        rect: Rect,
        id: u32,
    },
}

#[derive(Debug, Clone, Default)]
pub struct DisplayList {
    pub items: Vec<Item>,
    /// Total content size in CSS px.
    pub width: f32,
    pub height: f32,
    pub background: Color,
}

impl DisplayList {
    pub fn push(&mut self, i: Item) {
        self.items.push(i);
    }
}

fn shade(c: Color, f: f32) -> Color {
    let s = |v: u8| ((v as f32) * f).round().clamp(0.0, 255.0) as u8;
    Color { r: s(c.r), g: s(c.g), b: s(c.b), a: c.a }
}

/// Replay `list` onto `canvas`: CSS px → device px with `scale`, after
/// translating by `(-scroll_x, -scroll_y)`. Sub-documents are skipped.
pub fn render<C: Canvas + ?Sized>(list: &DisplayList, canvas: &mut C, scroll: (f32, f32), scale: f32) {
    render_with(list, canvas, &Plane::upright(scale.into(), 0.0, 0.0), scroll, &mut |_, _| {});
}

/// Where a nested document should be drawn: the clip is already pushed.
#[derive(Debug, Clone, Copy)]
pub struct SubDocumentPlacement {
    pub id: u32,
    /// Where the nested document's viewport (CSS px) is seen on the canvas, to pass to its own
    /// `render_with`.
    pub view: Plane,
}

/// Like [`render`], with the viewport (CSS px) seen on the canvas as in `view`, and calling `sub` for
/// each [`Item::SubDocument`] in paint order.
pub fn render_with<C: Canvas + ?Sized>(
    list: &DisplayList,
    canvas: &mut C,
    view: &Plane,
    scroll: (f32, f32),
    sub: &mut dyn FnMut(&mut C, SubDocumentPlacement),
) {
    replay(&list.items, canvas, view, scroll, sub);
}

/// Draw `items`, which are placed in the viewport that is seen as in `view`.
pub fn draw<C: Canvas + ?Sized>(items: &[Item], canvas: &mut C, view: &Plane) {
    replay(items, canvas, view, (0.0, 0.0), &mut |_, _| {});
}

fn replay<C: Canvas + ?Sized>(
    items: &[Item],
    canvas: &mut C,
    view: &Plane,
    scroll: (f32, f32),
    sub: &mut dyn FnMut(&mut C, SubDocumentPlacement),
) {
    let scrolled = view.after(&Plane::translate(-f64::from(scroll.0), -f64::from(scroll.1)));
    // How many `PushFixed` it is in, and the planes.
    let mut fixed = 0usize;
    let mut planes: Vec<Plane> = Vec::new();
    let mut now = scrolled;
    for item in items {
        match item {
            Item::PushFixed => fixed += 1,
            Item::PopFixed => fixed = fixed.saturating_sub(1),
            Item::PushTransform(p) => planes.push(*p),
            Item::PopTransform => {
                planes.pop();
            }
            Item::SubDocument { rect, id } => {
                let seen = now.map_rect(rect).is_some_and(|r| r.intersects(&canvas.visible()));
                if !seen || now.inverse().is_none() {
                    continue;
                }
                match now.as_upright() {
                    Some(_) => {
                        let r = now.map_rect(rect).unwrap_or_default();
                        canvas.push_clip(snapped(r), None);
                    }
                    None => canvas.push_clip_path(&now.map_path(&Path::rect(*rect))),
                }
                let view = now.after(&Plane::translate(rect.x.into(), rect.y.into()));
                sub(canvas, SubDocumentPlacement { id: *id, view });
                canvas.pop_clip();
                continue;
            }
            Item::Text(run) if now.as_upright().is_none() => {
                if now.inverse().is_some() {
                    draw_glyphs_on(canvas, run, &now);
                }
                continue;
            }
            item => {
                match now.as_upright() {
                    Some((scale, x, y)) => {
                        let (sx, sy) = ((-x / scale) as f32, (-y / scale) as f32);
                        render_item(item, canvas, (sx, sy), scale as f32, true);
                    }
                    None => match Tilted::new(&mut *canvas, now) {
                        Some(mut on) => render_item(item, &mut on, (0.0, 0.0), 1.0, false),
                        // The plane is seen from its edge: nothing of it is.
                        None => match item {
                            Item::PushClip { .. } => canvas.push_clip(Rect::default(), None),
                            Item::PopClip => canvas.pop_clip(),
                            Item::PushOpacity(o) => canvas.push_layer(*o),
                            Item::PopOpacity => canvas.pop_layer(),
                            _ => {}
                        },
                    },
                }
                continue;
            }
        }
        let outer = if fixed > 0 { *view } else { scrolled };
        now = planes.last().map_or(outer, |p| outer.after(p));
    }
}

/// With its edges on whole pixels, for crisp boxes.
fn snapped(r: Rect) -> Rect {
    let (x0, y0) = (r.x.round(), r.y.round());
    Rect::new(x0, y0, (r.right().round() - x0).max(0.0), (r.bottom().round() - y0).max(0.0))
}

/// Draw one item with the page's point (sx, sy) in the canvas's corner; `crisp` puts edges on whole
/// pixels.
fn render_item<C: Canvas + ?Sized>(
    item: &Item,
    canvas: &mut C,
    (sx, sy): (f32, f32),
    scale: f32,
    crisp: bool,
) {
    let tr = |r: &Rect| Rect::new((r.x - sx) * scale, (r.y - sy) * scale, r.w * scale, r.h * scale);
    let rad = |r: &Radii| Radii {
        tl: (r.tl.0 * scale, r.tl.1 * scale),
        tr: (r.tr.0 * scale, r.tr.1 * scale),
        br: (r.br.0 * scale, r.br.1 * scale),
        bl: (r.bl.0 * scale, r.bl.1 * scale),
    };
    let tp = |p: &Paint| -> Paint {
        match p {
            Paint::Solid(c) => Paint::Solid(*c),
            Paint::Linear { x0, y0, x1, y1, stops, repeating } => Paint::Linear {
                x0: (x0 - sx) * scale,
                y0: (y0 - sy) * scale,
                x1: (x1 - sx) * scale,
                y1: (y1 - sy) * scale,
                stops: stops.clone(),
                repeating: *repeating,
            },
            Paint::Radial { cx, cy, rx, ry, stops, repeating } => Paint::Radial {
                cx: (cx - sx) * scale,
                cy: (cy - sy) * scale,
                rx: rx * scale,
                ry: ry * scale,
                stops: stops.clone(),
                repeating: *repeating,
            },
        }
    };
    let view = canvas.visible();
    let snap = |r: Rect| if crisp { snapped(r) } else { r };
    let whole = |v: f32| if crisp { v.round() } else { v };
    match item {
        Item::Rect { rect, color } => {
            let r = tr(rect);
            if r.intersects(&view) {
                canvas.fill_rect(snap(r), *color);
            }
        }
        Item::RoundedRect { rect, radii, paint } | Item::Gradient { rect, radii, paint } => {
            let r = tr(rect);
            if !r.intersects(&view) {
                return;
            }
            let r = snap(r);
            if radii.is_zero() {
                if let Paint::Solid(c) = paint {
                    canvas.fill_rect(r, *c);
                    return;
                }
                canvas.fill_path(&Path::rect(r), &tp(paint));
            } else {
                canvas.fill_path(&Path::rounded_rect(r, rad(radii)), &tp(paint));
            }
        }
        Item::Border { rect, radii, sides } => {
            let r = snap(tr(rect));
            if r.intersects(&view) {
                draw_border(canvas, r, rad(radii), sides, scale);
            }
        }
        Item::Text(run) => {
            let placed: Vec<PlacedGlyph> = run
                .glyphs
                .iter()
                .map(|(f, id, x, y)| PlacedGlyph {
                    font: *f,
                    id: *id,
                    x: (x - sx) * scale,
                    y: (y - sy) * scale,
                })
                .collect();
            if let (Some(first), Some(last)) = (placed.first(), placed.last()) {
                let h = run.size * scale * 2.0;
                if last.x + h < 0.0 || first.x - h > view.w * 4.0 || first.y + h < 0.0 || first.y - h > view.h
                {
                    return;
                }
            }
            draw_glyphs(canvas, &placed, run.size * scale, run.color, run.bold, run.italic);
        }
        Item::Image { image, dst, clip, opacity, smooth } => {
            let d = tr(dst);
            let c = tr(clip);
            if !d.intersects(&view) {
                return;
            }
            canvas.push_clip(snap(c), None);
            canvas.draw_image(image, d, *opacity, *smooth);
            canvas.pop_clip();
        }
        Item::TiledImage { image, area, tile, repeat_x, repeat_y } => {
            let a = snap(tr(area));
            if !a.intersects(&view) || tile.w <= 0.0 || tile.h <= 0.0 {
                return;
            }
            let t = tr(tile);
            canvas.push_clip(a, None);
            let vis = a.intersect(&view);
            let (x_start, x_end) = if *repeat_x {
                let n0 = ((vis.x - t.x) / t.w).floor();
                (t.x + n0 * t.w, vis.right())
            } else {
                (t.x, t.x + 0.5)
            };
            let (y_start, y_end) = if *repeat_y {
                let n0 = ((vis.y - t.y) / t.h).floor();
                (t.y + n0 * t.h, vis.bottom())
            } else {
                (t.y, t.y + 0.5)
            };
            let mut y = y_start;
            let mut guard = 0;
            while y < y_end && guard < 20_000 {
                let mut x = x_start;
                while x < x_end && guard < 20_000 {
                    canvas.draw_image(image, Rect::new(x, y, t.w, t.h), 1.0, true);
                    x += t.w;
                    guard += 1;
                }
                y += t.h;
            }
            canvas.pop_clip();
        }
        Item::Line { x0, y0, x1, y1, width, color, dashed } => {
            let w = (width * scale).max(1.0);
            let (ax, ay, bx, by) =
                ((x0 - sx) * scale, (y0 - sy) * scale, (x1 - sx) * scale, (y1 - sy) * scale);
            if (ay - by).abs() < 0.01 {
                // Horizontal line: snap to whole device pixels.
                let yy = whole(ay - w / 2.0);
                if *dashed {
                    let dash = (w * 3.0).max(3.0);
                    let mut x = ax;
                    while x < bx {
                        canvas.fill_rect(
                            Rect::new(whole(x), yy, whole(dash.min(bx - x)), whole(w).max(1.0)),
                            *color,
                        );
                        x += dash * 2.0;
                    }
                } else {
                    canvas.fill_rect(Rect::new(whole(ax), yy, whole(bx - ax), whole(w).max(1.0)), *color);
                }
            } else {
                let mut p = Path::new();
                p.move_to(ax, ay).line_to(bx, by);
                canvas.fill_path(&p.stroke(w), &Paint::Solid(*color));
            }
        }
        Item::Shadow { rect, radii, blur, color, box_rect, box_radii } => {
            let r = tr(rect);
            let br = tr(box_rect);
            let b = blur * scale;
            if r.translate(-b * 2.0, -b * 2.0).union(&r.translate(b * 2.0, b * 2.0)).intersects(&view) {
                canvas.box_shadow(r, rad(radii), b, *color, Some((br, rad(box_radii))));
            }
        }
        Item::Path { path, paint } => {
            canvas.fill_path(&path.transform(scale, scale, -sx * scale, -sy * scale), &tp(paint));
        }
        Item::PushClip { rect, radii } => canvas.push_clip(snap(tr(rect)), radii.map(|r| rad(&r))),
        Item::PopClip => canvas.pop_clip(),
        Item::PushOpacity(o) => canvas.push_layer(*o),
        Item::PopOpacity => canvas.pop_layer(),
        // (`replay` does these.)
        Item::PushFixed
        | Item::PopFixed
        | Item::PushTransform(_)
        | Item::PopTransform
        | Item::SubDocument { .. } => {}
    }
}

/// Draw the four border sides as filled trapezoids (CSS Backgrounds 3 §4).
fn draw_border<C: Canvas + ?Sized>(
    canvas: &mut C,
    r: Rect,
    radii: Radii,
    sides: &[Option<BorderSide>; 4],
    scale: f32,
) {
    let w: Vec<f32> = sides
        .iter()
        .map(|s| {
            s.map(|s| (s.width * scale).round().max(if s.width > 0.0 { 1.0 } else { 0.0 })).unwrap_or(0.0)
        })
        .collect();
    let (t, rgt, b, l) = (w[0], w[1], w[2], w[3]);
    if t + rgt + b + l <= 0.0 {
        return;
    }
    if !radii.is_zero() {
        // The outer rounded rectangle minus the inner one.
        let mut ring = Path::rounded_rect(r, radii);
        let inner = r.inset(t, rgt, b, l);
        ring.add_rounded_rect(inner, radii.clamp_to(&r).shrink(t, rgt, b, l), true);
        let mut colors = sides.iter().zip(&w).filter(|(_, w)| **w > 0.0).map(|(s, _)| s.map(|s| s.color));
        let first = colors.next().flatten();
        if let Some(color) = first.filter(|_| colors.all(|c| c == first)) {
            canvas.fill_path(&ring, &Paint::Solid(color));
            return;
        }
        // Each side goes to the lines from the outer corners through the inner ones (CSS Backgrounds
        // §4.4), up to where two of these meet.
        let far = |size: f32, a: f32, b: f32| if a + b > 0.0 { size / (a + b) } else { f32::MAX };
        let k = far(r.w, l, rgt).min(far(r.h, t, b));
        let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
        let (ix0, iy0, ix1, iy1) = (x0 + l * k, y0 + t * k, x1 - rgt * k, y1 - b * k);
        let parts = [
            [(x0, y0), (x1, y0), (ix1, iy0), (ix0, iy0)],
            [(x1, y0), (x1, y1), (ix1, iy1), (ix1, iy0)],
            [(x1, y1), (x0, y1), (ix0, iy1), (ix1, iy1)],
            [(x0, y1), (x0, y0), (ix0, iy0), (ix0, iy1)],
        ];
        for ((side, part), w) in sides.iter().zip(parts).zip(&w) {
            let Some(s) = side.filter(|s| *w > 0.0 && s.color.a > 0) else { continue };
            let mut clip = Path::new();
            clip.move_to(part[0].0, part[0].1);
            for (x, y) in &part[1..] {
                clip.line_to(*x, *y);
            }
            clip.close();
            canvas.push_clip_path(&clip);
            canvas.fill_path(&ring, &Paint::Solid(s.color));
            canvas.pop_clip();
        }
        return;
    }
    // Where neighbouring sides are alike there is no seam between them.
    if let [Some(a), rest @ ..] = sides {
        let alike = |s: &BorderSide| s.style == BorderStyle::Solid && s.color == a.color;
        if alike(a) && rest.iter().all(|s| s.as_ref().is_some_and(alike)) {
            let mut p = Path::rect(r);
            p.add_rounded_rect(r.inset(t, rgt, b, l), Radii::default(), true);
            canvas.fill_path(&p, &Paint::Solid(a.color));
            return;
        }
    }
    let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
    let (ix0, iy0, ix1, iy1) = (x0 + l, y0 + t, x1 - rgt, y1 - b);
    let pts = [
        // top
        [Point::new(x0, y0), Point::new(x1, y0), Point::new(ix1, iy0), Point::new(ix0, iy0)],
        // right
        [Point::new(x1, y0), Point::new(x1, y1), Point::new(ix1, iy1), Point::new(ix1, iy0)],
        // bottom
        [Point::new(x1, y1), Point::new(x0, y1), Point::new(ix0, iy1), Point::new(ix1, iy1)],
        // left
        [Point::new(x0, y1), Point::new(x0, y0), Point::new(ix0, iy0), Point::new(ix0, iy1)],
    ];
    for (i, side) in sides.iter().enumerate() {
        let Some(s) = side else { continue };
        if w[i] <= 0.0 || s.color.a == 0 {
            continue;
        }
        let lighter = shade(s.color, 1.0).lerp(Color::WHITE, 0.35);
        let darker = shade(s.color, 0.55);
        let (top_left_color, bottom_right_color) = match s.style {
            BorderStyle::Inset => (darker, lighter),
            BorderStyle::Outset => (lighter, darker),
            _ => (s.color, s.color),
        };
        let color = match s.style {
            BorderStyle::Inset | BorderStyle::Outset => {
                if i == 0 || i == 3 {
                    top_left_color
                } else {
                    bottom_right_color
                }
            }
            _ => s.color,
        };
        match s.style {
            BorderStyle::Dashed | BorderStyle::Dotted => {
                let horizontal = i == 0 || i == 2;
                let thick = w[i];
                let seg = if s.style == BorderStyle::Dotted { thick } else { (thick * 3.0).max(3.0) };
                let (start, len) = if horizontal { (x0, r.w) } else { (y0, r.h) };
                let mut pos = start;
                let mut on = true;
                while pos < start + len {
                    let l2 = seg.min(start + len - pos);
                    if on {
                        let rect = match i {
                            0 => Rect::new(pos, y0, l2, thick),
                            2 => Rect::new(pos, y1 - thick, l2, thick),
                            1 => Rect::new(x1 - thick, pos, thick, l2),
                            _ => Rect::new(x0, pos, thick, l2),
                        };
                        if s.style == BorderStyle::Dotted && thick >= 3.0 {
                            canvas.fill_path(
                                &Path::ellipse(
                                    rect.x + rect.w / 2.0,
                                    rect.y + rect.h / 2.0,
                                    thick / 2.0,
                                    thick / 2.0,
                                ),
                                &Paint::Solid(color),
                            );
                        } else {
                            canvas.fill_rect(rect, color);
                        }
                    }
                    on = !on;
                    pos += seg;
                }
            }
            BorderStyle::Double if w[i] >= 3.0 => {
                let third = (w[i] / 3.0).round().max(1.0);
                let outer = [
                    pts[i][0],
                    pts[i][1],
                    lerp_pt(pts[i][1], pts[i][2], third / w[i]),
                    lerp_pt(pts[i][0], pts[i][3], third / w[i]),
                ];
                let inner = [
                    lerp_pt(pts[i][3], pts[i][0], third / w[i]),
                    lerp_pt(pts[i][2], pts[i][1], third / w[i]),
                    pts[i][2],
                    pts[i][3],
                ];
                canvas.fill_path(&Path::polygon(&outer), &Paint::Solid(color));
                canvas.fill_path(&Path::polygon(&inner), &Paint::Solid(color));
            }
            BorderStyle::Groove | BorderStyle::Ridge => {
                let half = 0.5;
                // Groove: top/left outer half dark; ridge is the inverse.
                let top_left = i == 0 || i == 3;
                let groove = s.style == BorderStyle::Groove;
                let (a, bcol) = if top_left == groove { (darker, lighter) } else { (lighter, darker) };
                let outer = [
                    pts[i][0],
                    pts[i][1],
                    lerp_pt(pts[i][1], pts[i][2], half),
                    lerp_pt(pts[i][0], pts[i][3], half),
                ];
                let inner = [
                    lerp_pt(pts[i][0], pts[i][3], half),
                    lerp_pt(pts[i][1], pts[i][2], half),
                    pts[i][2],
                    pts[i][3],
                ];
                canvas.fill_path(&Path::polygon(&outer), &Paint::Solid(a));
                canvas.fill_path(&Path::polygon(&inner), &Paint::Solid(bcol));
            }
            _ => {
                // Axis-aligned sides with square joins can use fast rects.
                let simple = (i == 0 || i == 2) && l == 0.0 && rgt == 0.0
                    || (i == 1 || i == 3) && t == 0.0 && b == 0.0;
                if simple {
                    let rect = match i {
                        0 => Rect::new(x0, y0, r.w, t),
                        2 => Rect::new(x0, y1 - b, r.w, b),
                        1 => Rect::new(x1 - rgt, y0, rgt, r.h),
                        _ => Rect::new(x0, y0, l, r.h),
                    };
                    canvas.fill_rect(rect, color);
                } else {
                    canvas.fill_path(&Path::polygon(&pts[i]), &Paint::Solid(color));
                }
            }
        }
    }
}

fn lerp_pt(a: Point, b: Point, t: f32) -> Point {
    Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}

/// Convenience to build gradient paints for a box.
pub fn linear_gradient_for(rect: Rect, angle_deg: f32, stops: Vec<Stop>, repeating: bool) -> Paint {
    // CSS Images 3 §3.1.1: gradient line length for the box and angle.
    let a = angle_deg.to_radians();
    let (dx, dy) = (a.sin(), -a.cos());
    let len = (rect.w * a.sin()).abs() + (rect.h * a.cos()).abs();
    let (cx, cy) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    Paint::Linear {
        x0: cx - dx * len / 2.0,
        y0: cy - dy * len / 2.0,
        x1: cx + dx * len / 2.0,
        y1: cy + dy * len / 2.0,
        stops,
        repeating,
    }
}

/// Shared handle type for decoded images inside display lists.
pub type SharedImage = Arc<bb_image::Image>;
