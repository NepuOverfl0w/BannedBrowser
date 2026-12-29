//! The properties that transform boxes, as computed styles hold and combine them (CSS Transforms
//! 1 and 2).

use std::rc::Rc;

use bb_css::matrix::{axis_angle, multiply, plain, quaternion, slerp, Combine, Mat};
use bb_css::transform::{self, Function, Px};
use bb_css::{Cv, LP};

use crate::animate::Op;
use crate::computed::{lp, px};
use crate::ComputedStyle;

/// What `transform-box` refers to, for boxes laid out by CSS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransformBox {
    ContentBox,
    BorderBox,
    FillBox,
    StrokeBox,
    #[default]
    ViewBox,
}

/// The computed values of these properties; angles are in degrees.
#[derive(Debug, Clone, PartialEq)]
pub struct Transforms {
    /// `transform`, where `none` is an empty list.
    pub functions: Vec<Function>,
    /// None is `none`.
    pub translate: Option<(LP, LP, f64)>,
    /// The axis and the angle.
    pub rotate: Option<([f64; 3], f64)>,
    pub scale: Option<[f64; 3]>,
    pub origin: (LP, LP, f64),
    pub reference: TransformBox,
    /// `transform-style: preserve-3d`.
    pub preserve_3d: bool,
    pub perspective: Option<f64>,
    pub perspective_origin: (LP, LP),
    /// `backface-visibility: hidden`.
    pub hides_back: bool,
}

const MIDDLE: LP = LP::Pct(50.0);

impl Default for Transforms {
    fn default() -> Self {
        Transforms {
            functions: Vec::new(),
            translate: None,
            rotate: None,
            scale: None,
            origin: (MIDDLE, MIDDLE, 0.0),
            reference: TransformBox::default(),
            preserve_3d: false,
            perspective: None,
            perspective_origin: (MIDDLE, MIDDLE),
            hides_back: false,
        }
    }
}

impl Transforms {
    /// Whether the box is transformed, if only by an identity matrix.
    pub fn any(&self) -> bool {
        !self.functions.is_empty()
            || self.translate.is_some()
            || self.rotate.is_some()
            || self.scale.is_some()
    }

    /// CSS Transforms 2 §4.2 "the current transformation matrix", around the transform origin, for a
    /// reference box of that size.
    pub fn matrix(&self, size: (f32, f32)) -> Mat {
        let mut all = Vec::with_capacity(3 + self.functions.len());
        all.extend(self.translate.clone().map(|(x, y, z)| match z {
            0.0 => Function::Translate(x, y),
            z => Function::Translate3d(x, y, z),
        }));
        all.extend(self.rotate.map(|(axis, deg)| match axis {
            [0.0, 0.0, 1.0] => Function::Rotate(deg),
            axis => Function::Rotate3d(axis, deg),
        }));
        all.extend(self.scale.map(|v| match v {
            [x, y, 1.0] => Function::Scale(x, y),
            v => Function::Scale3d(v),
        }));
        transform::matrix(&all, size).mul(&transform::matrix(&self.functions, size))
    }
}

fn change(s: &mut ComputedStyle, f: impl FnOnce(&mut Transforms) -> Option<()>) -> Option<()> {
    let mut v = s.transforms.as_deref().cloned().unwrap_or_default();
    f(&mut v)?;
    s.transforms = (v != Transforms::default()).then(|| Rc::new(v));
    Some(())
}

/// Apply declaration `name: v`, with a name from [`transform::property`].
pub(crate) fn apply(s: &mut ComputedStyle, name: &str, v: &[Cv], px: Px) -> Option<()> {
    change(s, |t| {
        match name {
            "transform" => t.functions = transform::parse(v, px)?,
            "translate" => t.translate = transform::parse_translate(v, px)?,
            "rotate" => t.rotate = transform::parse_rotate(v, px)?,
            "scale" => t.scale = transform::parse_scale(v, px)?,
            "transform-origin" => t.origin = transform::parse_origin(v, true, px)?,
            "perspective" => t.perspective = transform::parse_perspective(v, px)?,
            "perspective-origin" => {
                let (x, y, _) = transform::parse_origin(v, false, px)?;
                t.perspective_origin = (x, y);
            }
            _ => match transform::parse_keyword(name, v)? {
                "content-box" => t.reference = TransformBox::ContentBox,
                "border-box" => t.reference = TransformBox::BorderBox,
                "fill-box" => t.reference = TransformBox::FillBox,
                "stroke-box" => t.reference = TransformBox::StrokeBox,
                "view-box" => t.reference = TransformBox::ViewBox,
                "flat" => t.preserve_3d = false,
                "preserve-3d" => t.preserve_3d = true,
                "visible" => t.hides_back = false,
                _ => t.hides_back = true,
            },
        }
        Some(())
    })
}

/// Copy what property `name` (from [`transform::property`]) sets from `src`.
pub(crate) fn copy(name: &str, dst: &mut ComputedStyle, src: &ComputedStyle) {
    let from = src.transforms.as_deref().cloned().unwrap_or_default();
    let _ = change(dst, |t| {
        match name {
            "transform" => t.functions = from.functions,
            "translate" => t.translate = from.translate,
            "rotate" => t.rotate = from.rotate,
            "scale" => t.scale = from.scale,
            "transform-origin" => t.origin = from.origin,
            "transform-box" => t.reference = from.reference,
            "transform-style" => t.preserve_3d = from.preserve_3d,
            "perspective" => t.perspective = from.perspective,
            "perspective-origin" => t.perspective_origin = from.perspective_origin,
            _ => t.hides_back = from.hides_back,
        }
        Some(())
    });
}

/// The size of the box that percentages refer to.
#[derive(Debug, Clone, Default)]
pub struct UsedBoxes {
    /// The border box, in px.
    pub border: (f32, f32),
    pub content: (f32, f32),
    /// Where the content box begins in the border box.
    pub inset: (f32, f32),
    /// Its margins and paddings: top, right, bottom, left.
    pub margin: [f32; 4],
    pub padding: [f32; 4],
    /// The tracks of a grid container.
    pub tracks: Option<crate::grid::UsedTracks>,
}

/// What layout made of an element's properties, for the ones whose resolved values are used values.
#[derive(Debug, Clone, Default)]
pub struct Used {
    /// Its boxes, unless it has none or `width` and `height` don't apply to it.
    pub boxes: Option<UsedBoxes>,
    /// The inset properties of a positioned box: top, right, bottom, left (None for `auto`).
    pub insets: Option<[Option<f32>; 4]>,
    /// Its `min-width: auto` and `min-height: auto` can be more than nothing.
    pub automatic: bool,
}

impl UsedBoxes {
    /// The reference box: how far it is in the border box, and its size.
    pub fn reference(&self, of: TransformBox) -> ((f32, f32), (f32, f32)) {
        // (CSS Transforms 1 §8: `fill-box` is the content box and the others the border box for what
        // isn't in an SVG image.)
        match of {
            TransformBox::ContentBox | TransformBox::FillBox => (self.inset, self.content),
            _ => ((0.0, 0.0), self.border),
        }
    }
}

/// The resolved values of these properties, or the computed ones without `used` boxes. `transform`
/// is a matrix.
pub(crate) fn css_values(s: &ComputedStyle, used: Option<&UsedBoxes>, put: &mut dyn FnMut(&str, String)) {
    let initial = Transforms::default();
    let t = s.transforms.as_deref().unwrap_or(&initial);
    let size = used.map(|u| u.reference(t.reference).1);
    let place = |x: &LP, y: &LP, z: f64| {
        let (x, y) = match size {
            Some((w, h)) => (px(x.resolve(w)), px(y.resolve(h))),
            None => (lp(x), lp(y)),
        };
        match plain(z).as_str() {
            "0" => format!("{x} {y}"),
            z => format!("{x} {y} {z}px"),
        }
    };
    put(
        "transform",
        if t.functions.is_empty() {
            "none".into()
        } else {
            transform::matrix(&t.functions, size.unwrap_or_default()).to_string()
        },
    );
    put("transform-origin", place(&t.origin.0, &t.origin.1, t.origin.2));
    put("transform-box", crate::computed::keyword(&t.reference));
    put("transform-style", if t.preserve_3d { "preserve-3d" } else { "flat" }.into());
    put("perspective", t.perspective.map_or("none".into(), |d| px(d as f32)));
    put("perspective-origin", place(&t.perspective_origin.0, &t.perspective_origin.1, 0.0));
    put("backface-visibility", if t.hides_back { "hidden" } else { "visible" }.into());
    let none = || "none".to_string();
    put(
        "translate",
        t.translate.as_ref().map_or_else(none, |(x, y, z)| {
            transform::translate_text([lp(x), lp(y), format!("{}px", plain(*z))])
        }),
    );
    put(
        "rotate",
        t.rotate.map_or_else(none, |(axis, deg)| transform::rotate_text(axis, &format!("{}deg", plain(deg)))),
    );
    put("scale", t.scale.map_or_else(none, |v| transform::scale_text(v.map(plain))));
}

// ---- animation (CSS Transforms 2 §11, CSS Transforms 1 §10) ----

fn num(op: Op, a: f64, b: f64) -> f64 {
    let (x, y) = op.weights();
    a * x + b * y
}

/// Scale factors add up from 1 when they accumulate, and multiply when they are added.
fn factor(op: Op, a: f64, b: f64) -> f64 {
    match op {
        Op::Mix(_) => num(op, a, b),
        Op::Add => a * b,
        Op::Repeat(n) => (a - 1.0) * n + b,
    }
}

type Rotation = ([f64; 3], f64);

fn rotation(op: Op, a: Rotation, b: Rotation) -> Rotation {
    let unit = |v: [f64; 3]| {
        let len = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        if len == 0.0 {
            [0.0, 0.0, 1.0]
        } else {
            v.map(|x| x / len)
        }
    };
    let (ua, ub) = (unit(a.0), unit(b.0));
    let same = ua.iter().zip(ub).all(|(x, y)| (x - y).abs() < 1e-6);
    let still = |r: Rotation| r.1 == 0.0 || r.0 == [0.0; 3];
    if same || still(a) || still(b) {
        // One that doesn't turn goes around any axis.
        let axis = if still(a) && !still(b) { ub } else { ua };
        let deg = |r: Rotation| if still(r) { 0.0 } else { r.1 };
        return (axis, num(op, if same { a.1 } else { deg(a) }, if same { b.1 } else { deg(b) }));
    }
    let q = |r: Rotation| quaternion(r.0, r.1);
    axis_angle(match op {
        Op::Mix(p) => slerp(q(a), q(b), p),
        Op::Add => multiply(q(a), q(b)),
        Op::Repeat(n) => multiply(quaternion(a.0, a.1 * n), q(b)),
    })
}

/// The function of the kind of `f` that does nothing.
fn identity(f: &Function) -> Function {
    match f {
        Function::Translate(..) => Function::Translate(LP::ZERO, LP::ZERO),
        Function::TranslateX(_) => Function::TranslateX(LP::ZERO),
        Function::TranslateY(_) => Function::TranslateY(LP::ZERO),
        Function::TranslateZ(_) => Function::TranslateZ(0.0),
        Function::ScaleX(_) => Function::ScaleX(1.0),
        Function::ScaleY(_) => Function::ScaleY(1.0),
        Function::ScaleZ(_) => Function::ScaleZ(1.0),
        Function::RotateX(_) => Function::RotateX(0.0),
        Function::RotateY(_) => Function::RotateY(0.0),
        Function::RotateZ(_) => Function::RotateZ(0.0),
        Function::Translate3d(..) => Function::Translate3d(LP::ZERO, LP::ZERO, 0.0),
        Function::Scale(..) => Function::Scale(1.0, 1.0),
        Function::Scale3d(_) => Function::Scale3d([1.0; 3]),
        Function::Rotate(_) => Function::Rotate(0.0),
        Function::Rotate3d(axis, _) => Function::Rotate3d(*axis, 0.0),
        Function::Skew(..) => Function::Skew(0.0, 0.0),
        Function::SkewX(_) => Function::SkewX(0.0),
        Function::SkewY(_) => Function::SkewY(0.0),
        Function::Perspective(_) => Function::Perspective(None),
        Function::Matrix(_) | Function::Combined(..) => Function::Matrix(Mat::IDENTITY),
    }
}

/// Two functions with the same primitive combined; None if they have none in common.
fn functions(op: Op, a: &Function, b: &Function) -> Option<Function> {
    use Function::*;
    let deep = |f: Function| match f {
        Translate(x, y) => Translate3d(x, y, 0.0),
        Scale(x, y) => Scale3d([x, y, 1.0]),
        Rotate(deg) => Rotate3d([0.0, 0.0, 1.0], deg),
        f => f,
    };
    Some(match (a, b) {
        (TranslateX(a), TranslateX(b)) => TranslateX(op.lp(a, b)),
        (TranslateY(a), TranslateY(b)) => TranslateY(op.lp(a, b)),
        (TranslateZ(a), TranslateZ(b)) => TranslateZ(num(op, *a, *b)),
        (ScaleX(a), ScaleX(b)) => ScaleX(factor(op, *a, *b)),
        (ScaleY(a), ScaleY(b)) => ScaleY(factor(op, *a, *b)),
        (ScaleZ(a), ScaleZ(b)) => ScaleZ(factor(op, *a, *b)),
        (RotateX(a), RotateX(b)) => RotateX(num(op, *a, *b)),
        (RotateY(a), RotateY(b)) => RotateY(num(op, *a, *b)),
        (RotateZ(a), RotateZ(b)) => RotateZ(num(op, *a, *b)),
        (Translate(ax, ay), Translate(bx, by)) => Translate(op.lp(ax, bx), op.lp(ay, by)),
        (Translate3d(ax, ay, az), Translate3d(bx, by, bz)) => {
            Translate3d(op.lp(ax, bx), op.lp(ay, by), num(op, *az, *bz))
        }
        (Scale(ax, ay), Scale(bx, by)) => Scale(factor(op, *ax, *bx), factor(op, *ay, *by)),
        (Scale3d(a), Scale3d(b)) => Scale3d(std::array::from_fn(|i| factor(op, a[i], b[i]))),
        (Rotate(a), Rotate(b)) => Rotate(num(op, *a, *b)),
        (Rotate3d(ax, a), Rotate3d(bx, b)) => {
            let (axis, deg) = rotation(op, (*ax, *a), (*bx, *b));
            Rotate3d(axis, deg)
        }
        (Translate(..), Translate3d(..))
        | (Translate3d(..), Translate(..))
        | (Scale(..), Scale3d(..))
        | (Scale3d(..), Scale(..))
        | (Rotate(..), Rotate3d(..))
        | (Rotate3d(..), Rotate(..)) => functions(op, &deep(a.clone()), &deep(b.clone()))?,
        (Skew(ax, ay), Skew(bx, by)) => Skew(num(op, *ax, *bx), num(op, *ay, *by)),
        (SkewX(a), SkewX(b)) => SkewX(num(op, *a, *b)),
        (SkewY(a), SkewY(b)) => SkewY(num(op, *a, *b)),
        (Perspective(a), Perspective(b)) => {
            // (Their matrices are linear in how much there is of it.)
            let much = |d: &Option<f64>| d.map_or(0.0, |d| 1.0 / d.max(1.0));
            let v = num(op, much(a), much(b));
            Perspective((v > 0.0).then_some(1.0 / v))
        }
        (Matrix(a), Matrix(b)) => Matrix(a.combine(b, how(op)?)?),
        (a, b) => {
            // (Those for one axis are of the kind of those for more.)
            let general = (a.general(), b.general());
            if (&general.0, &general.1) == (a, b) {
                return None;
            }
            functions(op, &general.0, &general.1)?
        }
    })
}

fn how(op: Op) -> Option<Combine> {
    match op {
        Op::Mix(p) => Some(Combine::Mix(p)),
        Op::Repeat(n) => Some(Combine::Repeat(n)),
        Op::Add => None,
    }
}

/// Two lists combined (CSS Transforms 2 §12.2 "interpolation of transform lists"); None if they
/// only change at once from the one to the other.
fn lists(op: Op, a: &[Function], b: &[Function]) -> Option<Vec<Function>> {
    if matches!(op, Op::Add) {
        return Some(a.iter().chain(b).cloned().collect());
    }
    let mut out = Vec::new();
    for i in 0..a.len().max(b.len()) {
        let pair = match (a.get(i), b.get(i)) {
            (Some(a), Some(b)) => (a.clone(), b.clone()),
            (Some(a), None) => (a.clone(), identity(a)),
            (None, Some(b)) => (identity(b), b.clone()),
            (None, None) => break,
        };
        if let Some(f) = functions(op, &pair.0, &pair.1) {
            out.push(f);
            continue;
        }
        // What is left on both sides is combined as matrices.
        let rest = |v: &[Function]| v.get(i..).unwrap_or_default().to_vec();
        let (a, b, how) = (rest(a), rest(b), how(op)?);
        if a.iter().chain(&b).any(Function::has_percent) {
            out.push(Function::Combined(Rc::new((a, b)), how));
        } else {
            let of = |v: &[Function]| transform::matrix(v, (0.0, 0.0));
            out.push(Function::Matrix(of(&a).combine(&of(&b), how)?));
        }
        break;
    }
    Some(out)
}

/// Set property `name` of `dst` to its values in `a` and `b` combined, if they do.
pub(crate) fn combine(
    name: &str,
    dst: &mut ComputedStyle,
    a: &ComputedStyle,
    b: &ComputedStyle,
    op: Op,
) -> bool {
    let initial = Transforms::default();
    let of = |s: &ComputedStyle| s.transforms.as_deref().unwrap_or(&initial).clone();
    let (a, b) = (of(a), of(b));
    change(dst, |t| {
        match name {
            "transform" => t.functions = lists(op, &a.functions, &b.functions)?,
            "translate" => {
                let zero = (LP::ZERO, LP::ZERO, 0.0);
                t.translate = if (&a.translate, &b.translate) == (&None, &None) {
                    None
                } else {
                    let (a, b) = (a.translate.unwrap_or(zero.clone()), b.translate.unwrap_or(zero));
                    Some((op.lp(&a.0, &b.0), op.lp(&a.1, &b.1), num(op, a.2, b.2)))
                };
            }
            "scale" => {
                t.scale = if (a.scale, b.scale) == (None, None) {
                    None
                } else {
                    let (a, b) = (a.scale.unwrap_or([1.0; 3]), b.scale.unwrap_or([1.0; 3]));
                    Some(std::array::from_fn(|i| factor(op, a[i], b[i])))
                };
            }
            "rotate" => {
                t.rotate = match (a.rotate, b.rotate) {
                    (None, None) => None,
                    (Some(a), Some(b)) => Some(rotation(op, a, b)),
                    (Some(a), None) => Some(rotation(op, a, (a.0, 0.0))),
                    (None, Some(b)) => Some(rotation(op, (b.0, 0.0), b)),
                };
            }
            "transform-origin" => {
                let ((ax, ay, az), (bx, by, bz)) = (&a.origin, &b.origin);
                t.origin = (op.lp(ax, bx), op.lp(ay, by), num(op, *az, *bz));
            }
            "perspective-origin" => {
                let ((ax, ay), (bx, by)) = (&a.perspective_origin, &b.perspective_origin);
                t.perspective_origin = (op.lp(ax, bx), op.lp(ay, by));
            }
            "perspective" => t.perspective = Some(num(op, a.perspective?, b.perspective?).max(0.0)),
            _ => return None,
        }
        Some(())
    })
    .is_some()
}
