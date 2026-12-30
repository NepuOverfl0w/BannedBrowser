//! The properties whose declarations are parsed and serialized as CSSOM §6.7 says ("serialize a CSS
//! value"): those of animations and transitions, of grids and alignment, those that transform
//! boxes, and `aspect-ratio`. Others are kept as they were written.

use crate::shorthands::longhands;
use crate::{align, grid, motion, ratio, transform, Cv, Token};

/// The shorthands among them, which declaration blocks have as their longhands: one that has all the
/// longhands of another, and more, comes before it.
pub const SHORTHANDS: [&str; 11] = [
    "animation",
    "transition",
    "grid",
    "grid-template",
    "grid-area",
    "grid-row",
    "grid-column",
    "gap",
    "place-content",
    "place-items",
    "place-self",
];

/// Property `name` without its legacy prefix, or by its newer name, if it is one of these.
pub fn property(name: &str) -> Option<&str> {
    motion::property(name)
        .or_else(|| transform::property(name))
        .or_else(|| grid::property(name))
        .or_else(|| align::property(name))
        .or_else(|| [RATIO, ALL].into_iter().find(|n| *n == name))
}

const RATIO: &str = "aspect-ratio";
/// It is kept as it is, not as all its longhands, and takes nothing but a CSS-wide keyword (CSS Cascade 5 §3.2).
const ALL: &str = "all";

/// The CSS-wide keyword that `v` is.
fn wide(v: &[Cv]) -> Option<&'static str> {
    let mut items = v.iter().filter(|c| !c.is_ws());
    match (items.next(), items.next()) {
        (Some(Cv::Token(Token::Ident(w))), None) => {
            motion::WIDE.iter().find(|k| w.eq_ignore_ascii_case(k)).copied()
        }
        _ => None,
    }
}

/// What the declaration `name: v` sets, each with its specified value; None if it is invalid. `name`
/// comes from [`property`].
pub fn specified(name: &str, v: &[Cv]) -> Option<Vec<(&'static str, String)>> {
    if let Some(name) = transform::property(name) {
        return Some(vec![(name, wide(v).map(str::to_string).or_else(|| transform::specified(name, v))?)]);
    }
    if name == ALL {
        return Some(vec![(ALL, wide(v)?.to_string())]);
    }
    if name == RATIO {
        return Some(vec![(RATIO, wide(v).map(str::to_string).or_else(|| ratio::specified(v))?)]);
    }
    let of = grid::property(name).or_else(|| align::property(name));
    let Some(name) = of else { return motion::specified(name, v) };
    if let Some(w) = wide(v) {
        let one = [name];
        let all = if longhands(name).is_empty() { &one } else { longhands(name) };
        return Some(all.iter().map(|n| (*n, w.to_string())).collect());
    }
    match grid::property(name) {
        Some(_) => grid::specified(name, v),
        None => align::specified(name, v),
    }
}

/// The value of shorthand `name` where its longhands have those that `get` returns, or "" if it can't
/// stand for them.
pub fn shorthand(name: &str, get: &dyn Fn(&str) -> Option<String>) -> String {
    let values: Option<Vec<(&str, String)>> = longhands(name).iter().map(|n| Some((*n, get(n)?))).collect();
    let Some(values) = values.filter(|v| !v.is_empty()) else { return String::new() };
    let wide = |v: &str| motion::WIDE.contains(&v);
    if values.iter().any(|(_, v)| wide(v)) {
        let first = &values[0].1;
        return if values.iter().all(|(_, v)| v == first) { first.clone() } else { String::new() };
    }
    if grid::property(name).is_some() {
        grid::shorthand(name, &values)
    } else if align::property(name).is_some() {
        align::shorthand(name, &values)
    } else {
        motion::shorthand(name, &values)
    }
}
