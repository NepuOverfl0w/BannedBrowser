//! The properties that make grids and place what is in them, as computed styles hold and combine them
//! (CSS Grid Layout 2 §7, §8).

use std::rc::Rc;

pub use bb_css::grid::{Areas, Breadth, Count, Flow, Item, Line, Names, TrackList, TrackSize, Tracks, MOST};
use bb_css::grid::{Grid as Values, Reader};
use bb_css::{Cv, LP};

use crate::animate::Op;
use crate::computed::{lp, px};
use crate::ComputedStyle;

/// The computed values of all these properties.
pub type Grid = Values<LP>;

/// The tracks that layout made for a grid container, implicit ones too: columns, then rows. An axis
/// that has only implicit ones has no names.
pub type UsedTracks = Rc<[Tracks<f32>; 2]>;

fn change(s: &mut ComputedStyle, f: impl FnOnce(&mut Grid) -> Option<()>) -> Option<()> {
    let mut v = s.grid.as_deref().cloned().unwrap_or_default();
    f(&mut v)?;
    s.grid = (v != Grid::default()).then(|| Rc::new(v));
    Some(())
}

/// Apply declaration `name: v`, with a name from [`bb_css::grid::property`].
pub(crate) fn apply(
    s: &mut ComputedStyle,
    name: &str,
    v: &[Cv],
    length: bb_css::transform::Px,
) -> Option<()> {
    let read = Reader {
        length: &|c| {
            Some(match bb_css::transform::length_percentage(c, length)? {
                LP::Px(v) => LP::Px(v.max(0.0)),
                LP::Pct(v) => LP::Pct(v.max(0.0)),
                v => v,
            })
        },
        number: &|c| {
            let v = bb_css::transform::calculated(c, &[bb_css::calc::Kind::Number], length)?;
            Some((v as f32, None))
        },
    };
    change(s, |g| g.set(name, v, &read))
}

/// Copy what property `name` (from [`bb_css::grid::property`]) sets from `src`.
pub(crate) fn copy(name: &str, dst: &mut ComputedStyle, src: &ComputedStyle) {
    let from = src.grid.as_deref().cloned().unwrap_or_default();
    change(dst, |g| {
        g.copy(name, &from);
        Some(())
    });
}

/// The resolved values of these properties: with the `used` tracks of the grid, if it is one (§7.2.6).
pub(crate) fn css_values(s: &ComputedStyle, used: Option<&UsedTracks>, put: &mut dyn FnMut(&str, String)) {
    let initial = Grid::default();
    let axis = |i: usize| {
        let t = used.map(|u| &u[i]).filter(|t| !t.items.is_empty())?;
        let mut out: Vec<String> = Vec::new();
        for (i, names) in t.names.iter().enumerate() {
            out.extend(bb_css::grid::names(names));
            out.extend(t.items.get(i).map(|v| px(*v)));
        }
        Some(out.join(" "))
    };
    let (columns, rows) = (axis(0), axis(1));
    let mut all: Vec<(&str, String)> = Vec::new();
    s.grid.as_deref().unwrap_or(&initial).values(&lp, &mut |n, v| {
        let used = match n {
            "grid-template-columns" => columns.clone(),
            "grid-template-rows" => rows.clone(),
            _ => None,
        };
        all.push((n, used.unwrap_or(v)));
    });
    for (n, v) in &all {
        let get = |n: &str| all.iter().find(|(m, _)| *m == n).map(|(_, v)| v.clone());
        put(
            n,
            match *n {
                "grid" | "grid-template" if columns.is_some() || rows.is_some() => {
                    bb_css::checked::shorthand(n, &get)
                }
                _ => v.clone(),
            },
        );
    }
}

fn breadth(op: Op, a: &Breadth<LP>, b: &Breadth<LP>) -> Breadth<LP> {
    match (a, b) {
        (Breadth::Length(x), Breadth::Length(y)) => Breadth::Length(op.lp(x, y)),
        (Breadth::Flex(x), Breadth::Flex(y)) => Breadth::Flex(op.num(*x, *y).max(0.0)),
        _ if op.second() => b.clone(),
        _ => a.clone(),
    }
}

fn size(op: Op, a: &TrackSize<LP>, b: &TrackSize<LP>) -> TrackSize<LP> {
    match (a, b) {
        (TrackSize::One(x), TrackSize::One(y)) => TrackSize::One(breadth(op, x, y)),
        (TrackSize::MinMax(x0, x1), TrackSize::MinMax(y0, y1)) => {
            TrackSize::MinMax(breadth(op, x0, y0), breadth(op, x1, y1))
        }
        (TrackSize::FitContent(x), TrackSize::FitContent(y)) => TrackSize::FitContent(op.lp(x, y)),
        _ if op.second() => b.clone(),
        _ => a.clone(),
    }
}

/// Two lists of as many tracks: each combines with its counterpart, and the lines have the names of
/// one of them.
fn tracks<T>(op: Op, a: &Tracks<T>, b: &Tracks<T>, one: impl Fn(&T, &T) -> Option<T>) -> Option<Tracks<T>> {
    if a.items.len() != b.items.len() || a.items.is_empty() {
        return None;
    }
    let items = a.items.iter().zip(&b.items).map(|(x, y)| one(x, y)).collect::<Option<_>>()?;
    Some(Tracks { names: if op.second() { b } else { a }.names.clone(), items })
}

/// §7.2.3.4 "Interpolation/Combination of repeat()", §7.2.5.
fn list(op: Op, a: &TrackList<LP>, b: &TrackList<LP>) -> Option<TrackList<LP>> {
    tracks(op, a, b, |x, y| match (x, y) {
        (Item::Track(x), Item::Track(y)) => Some(Item::Track(size(op, x, y))),
        (Item::Repeat(n @ Count::Times(_), x), Item::Repeat(m, y)) if n == m => {
            Some(Item::Repeat(*n, tracks(op, x, y, |x, y| Some(size(op, x, y)))?))
        }
        _ => None,
    })
}

/// See `animate::combine`: `dst` already has what `name` is if they don't combine.
pub(crate) fn combine(
    name: &str,
    dst: &mut ComputedStyle,
    a: &ComputedStyle,
    b: &ComputedStyle,
    op: Op,
) -> bool {
    let (Some(a), Some(b)) = (a.grid.as_deref(), b.grid.as_deref()) else { return false };
    let v = match name {
        "grid-template-columns" => list(op, &a.columns, &b.columns),
        "grid-template-rows" => list(op, &a.rows, &b.rows),
        _ => None,
    };
    let Some(v) = v else { return false };
    change(dst, |g| {
        if name == "grid-template-columns" {
            g.columns = v;
        } else {
            g.rows = v;
        }
        Some(())
    });
    true
}
