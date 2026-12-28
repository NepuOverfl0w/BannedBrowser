//! The values of the properties that transform boxes (CSS Transforms 1 and 2). What animations do
//! with lists of functions is `bb-style`'s matter.

use std::rc::Rc;

use crate::calc::{parse_math_function, Calc, Kind};
use crate::length::LP;
pub use crate::matrix::{plain, Combine, Mat};
use crate::values::{unit_from_str, Length};
use crate::{Cv, Token};

type V3 = [f64; 3];

/// Property `name` without its legacy prefix, if it is one of these.
pub fn property(name: &str) -> Option<&'static str> {
    let bare = name.strip_prefix("-webkit-").unwrap_or(name);
    let own = ["translate", "rotate", "scale", "transform-box"];
    PROPERTIES.iter().find(|p| **p == bare && (bare == name || !own.contains(p))).copied()
}

const PROPERTIES: [&str; 10] = [
    "transform",
    "transform-origin",
    "transform-box",
    "transform-style",
    "perspective",
    "perspective-origin",
    "backface-visibility",
    "translate",
    "rotate",
    "scale",
];

/// A length in f64: the decimal number that was written, which f32 only comes near to.
fn exact(v: f32) -> f64 {
    v.to_string().parse().unwrap_or(f64::from(v))
}

/// A computed `<transform-function>`; angles are in degrees.
#[derive(Debug, Clone, PartialEq)]
pub enum Function {
    Translate(LP, LP),
    TranslateX(LP),
    TranslateY(LP),
    TranslateZ(f64),
    Translate3d(LP, LP, f64),
    Scale(f64, f64),
    ScaleX(f64),
    ScaleY(f64),
    ScaleZ(f64),
    Scale3d(V3),
    Rotate(f64),
    RotateX(f64),
    RotateY(f64),
    RotateZ(f64),
    Rotate3d(V3, f64),
    Skew(f64, f64),
    SkewX(f64),
    SkewY(f64),
    /// `matrix()` and `matrix3d()`.
    Matrix(Mat),
    /// None is `perspective(none)`.
    Perspective(Option<f64>),
    /// Two lists that only combine as matrices, which their percentages have to be known for.
    Combined(Rc<(Vec<Function>, Vec<Function>)>, Combine),
}

impl Function {
    /// The function for more than one axis that does the same, if there is one (CSS Transforms 1 §10
    /// "2D primitives", CSS Transforms 2 §12 "3D primitives").
    pub fn general(&self) -> Function {
        match self {
            Function::TranslateX(x) => Function::Translate(x.clone(), LP::ZERO),
            Function::TranslateY(y) => Function::Translate(LP::ZERO, y.clone()),
            Function::TranslateZ(z) => Function::Translate3d(LP::ZERO, LP::ZERO, *z),
            Function::ScaleX(x) => Function::Scale(*x, 1.0),
            Function::ScaleY(y) => Function::Scale(1.0, *y),
            Function::ScaleZ(z) => Function::Scale3d([1.0, 1.0, *z]),
            Function::RotateX(a) => Function::Rotate3d([1.0, 0.0, 0.0], *a),
            Function::RotateY(a) => Function::Rotate3d([0.0, 1.0, 0.0], *a),
            Function::RotateZ(a) => Function::Rotate3d([0.0, 0.0, 1.0], *a),
            f => f.clone(),
        }
    }

    /// Its matrix for a reference box of that size.
    pub fn matrix(&self, size: (f32, f32)) -> Mat {
        let deep = |m: Mat| Mat { is_2d: false, ..m };
        let at = |x: &LP, y: &LP| (exact(x.resolve(size.0)), exact(y.resolve(size.1)));
        match self {
            Function::Translate(x, y) => Mat::translate(at(x, y).0, at(x, y).1, 0.0),
            Function::Translate3d(x, y, z) => deep(Mat::translate(at(x, y).0, at(x, y).1, *z)),
            Function::Scale(x, y) => Mat::scale(*x, *y, 1.0),
            Function::Scale3d([x, y, z]) => deep(Mat::scale(*x, *y, *z)),
            Function::Rotate(a) => Mat::rotate_axis(0.0, 0.0, 1.0, *a),
            Function::Rotate3d([x, y, z], a) => deep(Mat::rotate_axis(*x, *y, *z, *a)),
            Function::Skew(x, y) => Mat::skew(*x, *y),
            Function::SkewX(x) => Mat::skew(*x, 0.0),
            Function::SkewY(y) => Mat::skew(0.0, *y),
            Function::Matrix(m) => *m,
            Function::Perspective(d) => deep(Mat::perspective(*d)),
            Function::Combined(lists, how) => {
                let (a, b) = (matrix(&lists.0, size), matrix(&lists.1, size));
                a.combine(&b, *how).unwrap_or(if matches!(how, Combine::Mix(p) if *p < 0.5) { a } else { b })
            }
            f => f.general().matrix(size),
        }
    }

    /// Whether its matrix depends on the size of the box.
    pub fn has_percent(&self) -> bool {
        match self {
            Function::TranslateX(v) | Function::TranslateY(v) => v.has_percent(),
            Function::Translate(x, y) | Function::Translate3d(x, y, _) => x.has_percent() || y.has_percent(),
            Function::Combined(..) => true,
            _ => false,
        }
    }
}

/// The matrix of a list of functions for a reference box of that size.
pub fn matrix(list: &[Function], size: (f32, f32)) -> Mat {
    list.iter().fold(Mat::IDENTITY, |m, f| m.mul(&f.matrix(size)))
}

/// The value of `transform` that `list` is, with lengths as `lp` writes them.
pub fn list_text(list: &[Function], lp: &dyn Fn(&LP) -> String) -> String {
    let deg = |a: &f64| format!("{}deg", plain(*a));
    let one = |f: &Function| match f {
        Function::Translate(x, y) => match lp(y).as_str() {
            "0px" | "0%" => format!("translate({})", lp(x)),
            y => format!("translate({}, {y})", lp(x)),
        },
        Function::TranslateX(x) => format!("translateX({})", lp(x)),
        Function::TranslateY(y) => format!("translateY({})", lp(y)),
        Function::TranslateZ(z) => format!("translateZ({}px)", plain(*z)),
        Function::Translate3d(x, y, z) => format!("translate3d({}, {}, {}px)", lp(x), lp(y), plain(*z)),
        Function::Scale(x, y) if x == y => format!("scale({})", plain(*x)),
        Function::Scale(x, y) => format!("scale({}, {})", plain(*x), plain(*y)),
        Function::ScaleX(x) => format!("scaleX({})", plain(*x)),
        Function::ScaleY(y) => format!("scaleY({})", plain(*y)),
        Function::ScaleZ(z) => format!("scaleZ({})", plain(*z)),
        Function::Scale3d(v) => format!("scale3d({})", v.map(plain).join(", ")),
        Function::Rotate(a) => format!("rotate({})", deg(a)),
        Function::RotateX(a) => format!("rotateX({})", deg(a)),
        Function::RotateY(a) => format!("rotateY({})", deg(a)),
        Function::RotateZ(a) => format!("rotateZ({})", deg(a)),
        Function::Rotate3d(v, a) => format!("rotate3d({}, {})", v.map(plain).join(", "), deg(a)),
        Function::Skew(x, y) => format!("skew({}, {})", deg(x), deg(y)),
        Function::SkewX(x) => format!("skewX({})", deg(x)),
        Function::SkewY(y) => format!("skewY({})", deg(y)),
        Function::Perspective(None) => "perspective(none)".to_string(),
        Function::Perspective(Some(d)) => format!("perspective({}px)", plain(*d)),
        // (There is no syntax for what depends on the size of the box here.)
        Function::Matrix(_) | Function::Combined(..) => f.matrix((0.0, 0.0)).to_string(),
    };
    if list.is_empty() {
        "none".to_string()
    } else {
        list.iter().map(one).collect::<Vec<_>>().join(" ")
    }
}

/// What an argument of a function is.
#[derive(Clone, Copy, PartialEq)]
enum Arg {
    Number,
    /// `<number> | <percentage>`.
    Factor,
    /// `<angle> | <zero>`.
    Angle,
    LengthPercentage,
    Length,
    /// `<length [0,∞]> | none`.
    Depth,
}

/// A function's name, its arguments, and how many it needs.
type Signature = (&'static str, &'static [Arg], usize);

const FUNCTIONS: [Signature; 21] = {
    use Arg::*;
    [
        ("matrix", &[Number; 6], 6),
        ("matrix3d", &[Number; 16], 16),
        ("translate", &[LengthPercentage; 2], 1),
        ("translate3d", &[LengthPercentage, LengthPercentage, Length], 3),
        ("translateX", &[LengthPercentage], 1),
        ("translateY", &[LengthPercentage], 1),
        ("translateZ", &[Length], 1),
        ("scale", &[Factor; 2], 1),
        ("scale3d", &[Factor; 3], 3),
        ("scaleX", &[Factor], 1),
        ("scaleY", &[Factor], 1),
        ("scaleZ", &[Factor], 1),
        ("rotate", &[Angle], 1),
        ("rotate3d", &[Number, Number, Number, Angle], 4),
        ("rotateX", &[Angle], 1),
        ("rotateY", &[Angle], 1),
        ("rotateZ", &[Angle], 1),
        ("skew", &[Angle; 2], 1),
        ("skewX", &[Angle], 1),
        ("skewY", &[Angle], 1),
        ("perspective", &[Depth], 1),
    ]
};

fn items(v: &[Cv]) -> Vec<&Cv> {
    v.iter().filter(|c| !c.is_ws()).collect()
}

/// The function that `c` calls, with its arguments, as many as it can have.
fn call(c: &Cv) -> Option<(&'static Signature, Vec<&Cv>)> {
    let Cv::Function(name, args) = c else { return None };
    let f = FUNCTIONS.iter().find(|f| f.0.eq_ignore_ascii_case(name))?;
    let args: Vec<&Cv> = args
        .split(|c| c.is_comma())
        .map(|part| match items(part)[..] {
            [one] => Some(one),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (args.len() >= f.2 && args.len() <= f.1.len()).then_some((f, args))
}

/// A math function's calculation.
fn math(c: &Cv) -> Option<Calc> {
    match c {
        Cv::Function(f, args) => parse_math_function(f, args),
        _ => None,
    }
}

/// The degrees of a dimension with a unit of angles.
pub fn angle(c: &Cv) -> Option<f64> {
    let Cv::Token(Token::Dimension { value, unit }) = c else { return None };
    let v = exact(*value);
    Some(match unit.to_ascii_lowercase().as_str() {
        "deg" => v,
        "grad" => v * 0.9,
        "rad" => v.to_degrees(),
        "turn" => v * 360.0,
        _ => return None,
    })
}

/// How long a `<length>` is in px, if that can be told.
pub type Px<'a> = &'a dyn Fn(&Length) -> Option<f32>;

/// The value of a math function that isn't of a length or percentage.
pub fn calculated(c: &Cv, kinds: &[Kind], px: Px) -> Option<f64> {
    let calc = math(c).filter(|m| m.kind().is_some_and(|k| kinds.contains(&k)))?;
    Some(exact(calc.resolved(px)?.eval_px(&crate::length::PxOnly, 1.0)))
}

/// A `<number>`; or `factor`, a `<percentage>`.
fn number(c: &Cv, factor: bool, px: Px) -> Option<f64> {
    match c {
        Cv::Token(Token::Number { value, .. }) => Some(exact(*value)),
        Cv::Token(Token::Percentage(p)) if factor => Some(exact(*p) / 100.0),
        c if factor => calculated(c, &[Kind::Number, Kind::Percent], px),
        c => calculated(c, &[Kind::Number], px),
    }
}

fn is_zero(c: &Cv) -> bool {
    matches!(c, Cv::Token(Token::Number { value, .. }) if *value == 0.0)
}

fn degrees(c: &Cv, zero: bool, px: Px) -> Option<f64> {
    if zero && is_zero(c) {
        return Some(0.0);
    }
    angle(c).or_else(|| calculated(c, &[Kind::Angle], px))
}

/// A `<length-percentage>`.
pub fn length_percentage(c: &Cv, px: Px) -> Option<LP> {
    match c {
        c if is_zero(c) => Some(LP::ZERO),
        Cv::Token(Token::Dimension { value, unit }) => {
            px(&Length { value: *value, unit: unit_from_str(unit)? }).map(LP::Px)
        }
        Cv::Token(Token::Percentage(p)) => Some(LP::Pct(*p)),
        c => {
            let calc = math(c)?;
            let kind = calc.kind()?;
            let calc = calc.resolved(px)?;
            match kind {
                Kind::Length => Some(LP::Px(calc.eval_px(&crate::length::PxOnly, 0.0))),
                Kind::Percent | Kind::Mixed => Some(LP::Calc(Rc::new(calc))),
                _ => None,
            }
        }
    }
}

/// A `<length>` in px.
fn length(c: &Cv, px: Px) -> Option<f64> {
    match length_percentage(c, px)? {
        LP::Px(v) => Some(exact(v)),
        _ => None,
    }
}

/// `none | <length [0,∞]>` in px; the outer None is a syntax error.
fn depth(c: &Cv, px: Px) -> Option<Option<f64>> {
    if c.is_ident("none") {
        return Some(None);
    }
    let v = length(c, px)?;
    // (Only what is calculated is brought into the range.)
    (v >= 0.0 || math(c).is_some()).then_some(Some(v.max(0.0)))
}

/// Parse a value of `transform`; `none` is an empty list.
pub fn parse(v: &[Cv], px: Px) -> Option<Vec<Function>> {
    match items(v)[..] {
        [] => None,
        [c] if c.is_ident("none") => Some(Vec::new()),
        ref list => list.iter().map(|c| function(c, px)).collect(),
    }
}

fn function(c: &Cv, px: Px) -> Option<Function> {
    let ((name, args, _), given) = call(c)?;
    let at = |i: usize| given.get(i).copied();
    let numbers: Option<Vec<f64>> = given
        .iter()
        .zip(*args)
        .map(|(c, arg)| match arg {
            Arg::Number => number(c, false, px),
            Arg::Factor => number(c, true, px),
            Arg::Angle => degrees(c, true, px),
            Arg::Length => length(c, px),
            _ => Some(0.0),
        })
        .collect();
    let n = numbers?;
    let lp = |i: usize| at(i).map_or(Some(LP::ZERO), |c| length_percentage(c, px));
    Some(match *name {
        "matrix" => Function::Matrix(Mat::from_2d(n[0], n[1], n[2], n[3], n[4], n[5])),
        "matrix3d" => Function::Matrix(Mat::from_16(&n)),
        "translate" => Function::Translate(lp(0)?, lp(1)?),
        "translateX" => Function::TranslateX(lp(0)?),
        "translateY" => Function::TranslateY(lp(0)?),
        "translateZ" => Function::TranslateZ(n[0]),
        "translate3d" => Function::Translate3d(lp(0)?, lp(1)?, n[2]),
        "scale" => Function::Scale(n[0], n.get(1).copied().unwrap_or(n[0])),
        "scaleX" => Function::ScaleX(n[0]),
        "scaleY" => Function::ScaleY(n[0]),
        "scaleZ" => Function::ScaleZ(n[0]),
        "scale3d" => Function::Scale3d([n[0], n[1], n[2]]),
        "rotate" => Function::Rotate(n[0]),
        "rotateX" => Function::RotateX(n[0]),
        "rotateY" => Function::RotateY(n[0]),
        "rotateZ" => Function::RotateZ(n[0]),
        "rotate3d" => Function::Rotate3d([n[0], n[1], n[2]], n[3]),
        "skew" => Function::Skew(n[0], n.get(1).copied().unwrap_or(0.0)),
        "skewX" => Function::SkewX(n[0]),
        "skewY" => Function::SkewY(n[0]),
        "perspective" => Function::Perspective(depth(at(0)?, px)?),
        _ => return None,
    })
}

// ---- the other properties ----

/// Parse a value of `translate`; the outer None is a syntax error, the inner `none`.
pub fn parse_translate(v: &[Cv], px: Px) -> Option<Option<(LP, LP, f64)>> {
    match items(v)[..] {
        [c] if c.is_ident("none") => Some(None),
        ref all @ ([_] | [_, _] | [_, _, _]) => {
            let lp = |i: usize| all.get(i).map_or(Some(LP::ZERO), |c| length_percentage(c, px));
            let z = all.get(2).map_or(Some(0.0), |c| length(c, px))?;
            Some(Some((lp(0)?, lp(1)?, z)))
        }
        _ => None,
    }
}

/// Parse a value of `scale`.
pub fn parse_scale(v: &[Cv], px: Px) -> Option<Option<V3>> {
    match items(v)[..] {
        [c] if c.is_ident("none") => Some(None),
        ref all @ ([_] | [_, _] | [_, _, _]) => {
            let n: Vec<f64> = all.iter().map(|c| number(c, true, px)).collect::<Option<_>>()?;
            Some(Some([n[0], *n.get(1).unwrap_or(&n[0]), *n.get(2).unwrap_or(&1.0)]))
        }
        _ => None,
    }
}

/// What a value of `rotate` consists of: the angle, and the axis around which.
fn rotation<'a>(v: &'a [Cv], px: Px) -> Option<(&'a Cv, V3)> {
    let all = items(v);
    let (angle, axis) = match all.split_first()? {
        (first, rest) if degrees(first, false, px).is_some() => (*first, rest),
        _ => all.split_last().map(|(last, rest)| (*last, rest))?,
    };
    degrees(angle, false, px)?;
    let axis = match axis {
        [] => [0.0, 0.0, 1.0],
        [c] if c.is_ident("x") => [1.0, 0.0, 0.0],
        [c] if c.is_ident("y") => [0.0, 1.0, 0.0],
        [c] if c.is_ident("z") => [0.0, 0.0, 1.0],
        [x, y, z] => [number(x, false, px)?, number(y, false, px)?, number(z, false, px)?],
        _ => return None,
    };
    Some((angle, axis))
}

/// Parse a value of `rotate`: the axis and the degrees.
pub fn parse_rotate(v: &[Cv], px: Px) -> Option<Option<(V3, f64)>> {
    if matches!(items(v)[..], [c] if c.is_ident("none")) {
        return Some(None);
    }
    let (angle, axis) = rotation(v, px)?;
    let (axis, sign) = straight(axis);
    Some(Some((axis, sign * degrees(angle, false, px)?)))
}

/// An axis that is along one of the coordinates as that, with the direction of turning.
fn straight(axis: V3) -> (V3, f64) {
    let along: Vec<usize> = (0..3).filter(|&i| axis[i] != 0.0).collect();
    match along[..] {
        [i] => (std::array::from_fn(|k| f64::from(k == i)), axis[i].signum()),
        _ => (axis, 1.0),
    }
}

/// The value of `rotate` with that axis, `angle` being text.
pub fn rotate_text(axis: V3, angle: &str) -> String {
    match axis {
        [0.0, 0.0, 1.0] => angle.to_string(),
        [1.0, 0.0, 0.0] => format!("x {angle}"),
        [0.0, 1.0, 0.0] => format!("y {angle}"),
        axis => format!("{} {angle}", axis.map(plain).join(" ")),
    }
}

/// The value of `scale` whose components are written so.
pub fn scale_text(v: [String; 3]) -> String {
    let [x, y, z] = v;
    match (y == x, z == "1") {
        (true, true) => x,
        (false, true) => format!("{x} {y}"),
        _ => format!("{x} {y} {z}"),
    }
}

/// The value of `translate` whose components are written so.
pub fn translate_text(v: [String; 3]) -> String {
    let [x, y, z] = v;
    match (y == "0px", z == "0px") {
        (true, true) => x,
        (false, true) => format!("{x} {y}"),
        _ => format!("{x} {y} {z}"),
    }
}

/// Parse a value of `perspective`.
pub fn parse_perspective(v: &[Cv], px: Px) -> Option<Option<f64>> {
    match items(v)[..] {
        [c] => depth(c, px),
        _ => None,
    }
}

/// One coordinate of a position.
#[derive(Clone, Copy)]
enum Place<'a> {
    Keyword(&'static str),
    At(&'a Cv),
    /// So far from an edge.
    From(&'static str, &'a Cv),
}

fn edge(c: &Cv) -> Option<&'static str> {
    ["left", "center", "right", "top", "bottom"].into_iter().find(|k| c.is_ident(k))
}

/// A `<position>` with one, two or (`four`) four values, not looking into lengths.
fn position<'a>(all: &[&'a Cv], four: bool) -> Option<[Place<'a>; 2]> {
    const CENTER: Place = Place::Keyword("center");
    let vertical = |k: &str| k == "top" || k == "bottom";
    let horizontal = |k: &str| k == "left" || k == "right";
    Some(match all {
        [a] => match edge(a) {
            Some(k) if vertical(k) => [CENTER, Place::Keyword(k)],
            Some(k) => [Place::Keyword(k), CENTER],
            None => [Place::At(a), CENTER],
        },
        [a, b] => match (edge(a), edge(b)) {
            // Two keywords can be in either order.
            (Some(x), Some(y)) if vertical(x) || horizontal(y) => {
                if horizontal(x) || vertical(y) {
                    return None;
                }
                [Place::Keyword(y), Place::Keyword(x)]
            }
            (Some(x), _) if vertical(x) => return None,
            (_, Some(y)) if horizontal(y) => return None,
            (x, y) => [x.map_or(Place::At(a), Place::Keyword), y.map_or(Place::At(b), Place::Keyword)],
        },
        [a, x, b, y] if four => match (edge(a)?, edge(b)?) {
            (a, b) if horizontal(a) && vertical(b) => [Place::From(a, x), Place::From(b, y)],
            (a, b) if vertical(a) && horizontal(b) => [Place::From(b, y), Place::From(a, x)],
            _ => return None,
        },
        _ => return None,
    })
}

/// The coordinates of `transform-origin` (`three`: it can have a depth) or `perspective-origin`.
fn origin<'a>(v: &'a [Cv], three: bool) -> Option<([Place<'a>; 2], Option<&'a Cv>)> {
    let all = items(v);
    match &all[..] {
        [x, y, z] if three => Some((position(&[*x, *y], false)?, Some(*z))),
        all => Some((position(all, !three)?, None)),
    }
}

/// Parse a value of `transform-origin` (`three`) or `perspective-origin`.
pub fn parse_origin(v: &[Cv], three: bool, px: Px) -> Option<(LP, LP, f64)> {
    let (at, z) = origin(v, three)?;
    let one = |p: Place| {
        let far = |k: &str| k == "right" || k == "bottom";
        Some(match p {
            Place::Keyword("center") => LP::Pct(50.0),
            Place::Keyword(k) => LP::Pct(if far(k) { 100.0 } else { 0.0 }),
            Place::At(c) => length_percentage(c, px)?,
            Place::From(k, c) if far(k) => {
                let (to, c) = (Calc::Percent(100.0), length_percentage(c, px)?.calc());
                LP::Calc(Rc::new(Calc::Sub(Box::new(to), Box::new(c))))
            }
            Place::From(_, c) => length_percentage(c, px)?,
        })
    };
    Some((one(at[0])?, one(at[1])?, z.map_or(Some(0.0), |c| length(c, px))?))
}

/// The keywords of the properties that only have such.
fn keywords(name: &str) -> &'static [&'static str] {
    match name {
        "transform-box" => &["content-box", "border-box", "fill-box", "stroke-box", "view-box"],
        "transform-style" => &["flat", "preserve-3d"],
        "backface-visibility" => &["visible", "hidden"],
        _ => &[],
    }
}

/// Parse a value of one of those.
pub fn parse_keyword(name: &str, v: &[Cv]) -> Option<&'static str> {
    match items(v)[..] {
        [c] => keywords(name).iter().find(|k| c.is_ident(k)).copied(),
        _ => None,
    }
}

/// The specified value of property `name` (from [`property`]) that `v` is; None if it is invalid.
pub fn specified(name: &str, v: &[Cv]) -> Option<String> {
    // (Any size does to tell whether a length is one.)
    let px: Px = &|l| Some(l.value);
    let lp = |c: &Cv| length_percentage(c, px).map(|_| text(c, "px"));
    let factor = |c: &Cv| match c {
        Cv::Token(Token::Percentage(p)) => plain(exact(*p) / 100.0),
        c => text(c, ""),
    };
    Some(match name {
        "transform" => {
            if parse(v, px)?.is_empty() {
                return Some("none".into());
            }
            let one = |c: &&Cv| {
                let ((name, args, _), given) = call(c)?;
                let given = given.into_iter().zip(*args).map(|(c, arg)| match arg {
                    Arg::Number | Arg::Factor => factor(c),
                    Arg::Angle => text(c, "deg"),
                    _ => text(c, "px"),
                });
                Some(format!("{name}({})", given.collect::<Vec<_>>().join(", ")))
            };
            items(v).iter().map(one).collect::<Option<Vec<_>>>()?.join(" ")
        }
        "transform-origin" | "perspective-origin" => {
            parse_origin(v, name == "transform-origin", px)?;
            let (at, z) = origin(v, name == "transform-origin")?;
            let one = |p: Place| match p {
                Place::Keyword(k) => k.to_string(),
                Place::At(c) => text(c, "px"),
                Place::From(k, c) => format!("{k} {}", text(c, "px")),
            };
            match z.map(|c| text(c, "px")).filter(|z| z != "0px") {
                Some(z) => format!("{} {} {z}", one(at[0]), one(at[1])),
                None => format!("{} {}", one(at[0]), one(at[1])),
            }
        }
        "translate" | "scale" => {
            let (scale, all) = (name == "scale", items(v));
            let none = if scale { parse_scale(v, px)?.is_none() } else { parse_translate(v, px)?.is_none() };
            if none {
                return Some("none".into());
            }
            let one =
                |i: usize| all.get(i).map(|c| if scale { factor(c) } else { lp(c).unwrap_or_default() });
            let first = one(0)?;
            let second = one(1).unwrap_or_else(|| if scale { first.clone() } else { "0px".into() });
            let third = one(2).unwrap_or_else(|| if scale { "1" } else { "0px" }.into());
            if scale {
                scale_text([first, second, third])
            } else {
                translate_text([first, second, third])
            }
        }
        "rotate" => {
            if parse_rotate(v, px)?.is_none() {
                return Some("none".into());
            }
            let (angle, axis) = rotation(v, px)?;
            let unknown = |c: &&Cv| math(c).is_some_and(|m| m.resolved(&|_| None).is_none());
            let numbers: Vec<&Cv> = items(v).into_iter().filter(|c| !std::ptr::eq(*c, angle)).collect();
            if numbers.iter().any(unknown) {
                // (It depends on the element which axis that is.)
                let numbers: Vec<String> = numbers.into_iter().map(|c| text(c, "")).collect();
                return Some(format!("{} {}", numbers.join(" "), text(angle, "deg")));
            }
            let (axis, sign) = straight(axis);
            let angle = match angle {
                Cv::Token(Token::Dimension { value, unit }) if sign < 0.0 => {
                    format!("{}{}", -value, unit.to_ascii_lowercase())
                }
                Cv::Function(..) if sign < 0.0 => {
                    format!("calc(-1 * {})", text(angle, "deg").trim_start_matches("calc"))
                }
                c => text(c, "deg"),
            };
            rotate_text(axis, &angle)
        }
        "perspective" => {
            parse_perspective(v, px)?;
            text(items(v).first()?, "px")
        }
        _ => parse_keyword(name, v)?.to_string(),
    })
}

/// A valid component as it is serialized; a zero gets `unit`.
pub(crate) fn text(c: &Cv, unit: &str) -> String {
    let raw = || crate::parser::serialize_cvs(std::slice::from_ref(c));
    match c {
        c if is_zero(c) => format!("0{unit}"),
        Cv::Token(Token::Ident(i)) => i.to_ascii_lowercase(),
        Cv::Token(Token::Dimension { value, unit }) => format!("{}{}", value, unit.to_ascii_lowercase()),
        Cv::Function(..) => match math(c).and_then(|m| m.sum()) {
            Some(terms) => {
                let mut out = String::new();
                for (i, (v, unit)) in terms.iter().enumerate() {
                    let sign = match (i, *v < 0.0) {
                        (0, _) => "",
                        (_, false) => " + ",
                        (_, true) => " - ",
                    };
                    out += &format!("{sign}{}{unit}", plain(if i == 0 { *v } else { v.abs() }));
                }
                format!("calc({out})")
            }
            None => raw(),
        },
        _ => raw(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_component_values;

    fn of(name: &str, v: &str) -> Option<String> {
        specified(name, &parse_component_values(v))
    }

    fn same(name: &str, v: &str) {
        assert_eq!(of(name, v).as_deref(), Some(v), "{name}: {v}");
    }

    fn list(v: &str) -> Vec<Function> {
        parse(&parse_component_values(v), &|l| l.to_px_static(16.0)).expect(v)
    }

    #[test]
    fn specified_values() {
        same("transform", "none");
        same("transform", "translate(1px, 2%) rotate(90deg)");
        same("transform", "matrix(1, 2, 3, 4, 5, 6)");
        same("transform", "translate3d(calc(-10% + 10px), 0px, 0px)");
        same("rotate", "calc(sign(1em - 1px)) 0 0 45deg");
        for (from, to) in [
            ("rotate(0)", "rotate(0deg)"),
            ("scale(50%)", "scale(0.5)"),
            ("TRANSLATEX(-4PX)", "translateX(-4px)"),
            ("rotate(calc(2 * 45deg))", "rotate(calc(90deg))"),
            ("scale(calc(2 * 1), 1)", "scale(calc(2), 1)"),
            ("translate(calc(10px - 10%))", "translate(calc(-10% + 10px))"),
        ] {
            assert_eq!(of("transform", from).as_deref(), Some(to), "{from}");
        }
        for bad in [
            "",
            "none none",
            "translate()",
            "translate(1)",
            "translate(1px 2px)",
            "translateX(1px, 2px)",
            "rotate(1)",
            "rotate(1px)",
            "scale(1px)",
            "scale(1,)",
            "matrix(1, 2, 3)",
            "perspective(-1px)",
            "perspective(1000)",
            "rotate(calc(1px + 1deg))",
            "translateZ(1%)",
            "skew(1deg, 2deg, 3deg)",
            "foo(1)",
        ] {
            assert_eq!(of("transform", bad), None, "{bad}");
        }
    }

    #[test]
    fn specified_values_of_the_others() {
        for (name, from, to) in [
            ("transform-origin", "left", "left center"),
            ("transform-origin", "bottom 3px", ""),
            ("transform-origin", "bottom right", "right bottom"),
            ("transform-origin", "1px 2px 0", "1px 2px"),
            ("transform-origin", "1px 2px 3%", ""),
            ("perspective-origin", "right 3% top 1px", "right 3% top 1px"),
            ("translate", "1px 0 0", "1px"),
            ("translate", "1px 0%", "1px 0%"),
            ("translate", "1px 2px 3px 4px", ""),
            ("scale", "2 200% 1", "2"),
            ("scale", "2 1", "2 1"),
            ("scale", "none", "none"),
            ("rotate", "0.5 0 0 400grad", "x 400grad"),
            ("rotate", "-1 0 0 400grad", "x -400grad"),
            ("rotate", "1deg z", "1deg"),
            ("rotate", "1 1 0 10deg", "1 1 0 10deg"),
            ("rotate", "0", ""),
            ("perspective", "0", "0px"),
            ("perspective", "-1px", ""),
            ("transform-style", "PRESERVE-3D", "preserve-3d"),
            ("backface-visibility", "none", ""),
        ] {
            assert_eq!(of(name, from).unwrap_or_default(), to, "{name}: {from}");
        }
        assert_eq!(property("-webkit-transform-origin"), Some("transform-origin"));
        assert_eq!(property("-webkit-scale"), None);
    }

    #[test]
    fn matrices() {
        let text = |v: &str| matrix(&list(v), (200.0, 100.0)).to_string();
        assert_eq!(text("translate(10%, 10%) scale(2)"), "matrix(2, 0, 0, 2, 20, 10)");
        assert_eq!(text("rotate(90deg)"), "matrix(0, 1, -1, 0, 0, 0)");
        assert_eq!(text("perspective(10px)"), "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.1, 0, 0, 0, 1)");
        assert_eq!(text("matrix3d(1,0,0,0, 0,1,0,0, 0,0,1,0, 7,8,0,1)"), "matrix(1, 0, 0, 1, 7, 8)");
        let turned = matrix(&list("rotateY(180deg)"), (0.0, 0.0));
        assert!(turned.shows_back() && !Mat::IDENTITY.shows_back());
    }

    #[test]
    fn matrices_between() {
        let m = |v: &str| matrix(&list(v), (0.0, 0.0));
        let mix = |a: &str, b: &str, p| m(a).combine(&m(b), Combine::Mix(p)).map(|m| m.to_string());
        let close = |a: Option<String>, b: &str| assert_eq!(a, Some(m(b).to_string()));
        close(mix("rotate(0deg)", "rotate(90deg)", 0.5), "rotate(45deg)");
        close(mix("scale(1) translate(10px)", "translate(20px) scale(3)", 0.5), "translate(15px) scale(2)");
        close(mix("rotateY(0deg)", "rotateY(60deg)", 0.5), "rotateY(30deg)");
        close(mix("perspective(100px)", "none", 0.0), "perspective(100px)");
        assert_eq!(mix("scale(0)", "none", 0.5), None);
        let twice = m("translate3d(5px, 0, 1px)").combine(&m("rotateX(20deg)"), Combine::Repeat(2.0));
        close(twice.map(|m| m.to_string()), "translate3d(10px, 0, 2px) rotateX(20deg)");
        // Decomposing and recomposing gives the same.
        let all = "translate3d(1px, 2px, 3px) rotate3d(1, 2, 3, 40deg) skewX(20deg) scale3d(1, 2, -3)";
        close(mix(all, all, 0.5), all);
    }
}
