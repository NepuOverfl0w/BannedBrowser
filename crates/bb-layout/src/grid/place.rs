//! Which rows and columns of a grid each item is in (CSS Grid Layout 2 §7.1, §8).
//!
//! Lines and tracks are counted from the start of the explicit grid, from 0; what is before that is
//! negative. Axis 0 is that of the columns, 1 that of the rows.

use bb_style::grid::{Areas, Flow, Line, Names, MOST};
use rustc_hash::FxHashMap;

/// From which line to which, along both axes.
pub type Area = [(i32, i32); 2];

/// The explicit grid along an axis.
#[derive(Debug, Clone, Default)]
pub struct Explicit {
    /// How many tracks it has.
    pub count: usize,
    /// The names of its lines.
    pub names: Vec<Names>,
    /// The names of areas, with the lines that they are between.
    pub areas: Vec<(String, (usize, usize))>,
}

impl Explicit {
    /// That with as many `names` as a list of tracks has lines, and what `areas` are along `axis`.
    pub fn new(names: Vec<Names>, areas: Option<&Areas>, axis: usize) -> Explicit {
        let mut out = Explicit { count: names.len().saturating_sub(1), names, areas: Vec::new() };
        if let Some(a) = areas {
            out.count = out.count.max(if axis == 0 { a.columns() } else { a.rows.len() });
            out.areas = a
                .names()
                .into_iter()
                .filter_map(|n| {
                    let [r0, c0, r1, c1] = a.find(n)?;
                    Some((n.to_string(), if axis == 0 { (c0, c1 + 1) } else { (r0, r1 + 1) }))
                })
                .collect();
        }
        out.count = out.count.min(MOST as usize);
        out.names.resize(out.count + 1, Names::new());
        out
    }

    /// Whether line `i` is called `name`, as such or by an area (§7.3.2 "implicitly-assigned line
    /// names").
    fn is_named(&self, i: usize, name: &str) -> bool {
        self.names.get(i).is_some_and(|n| n.iter().any(|x| x == name))
            || self.areas.iter().any(|(area, (from, to))| {
                name.strip_prefix(area.as_str()).is_some_and(|end| match end {
                    "-start" => i == *from,
                    "-end" => i == *to,
                    _ => false,
                })
            })
    }

    fn named<'a>(&'a self, name: &'a str) -> impl DoubleEndedIterator<Item = i32> + 'a {
        (0..=self.count).filter(move |&i| self.is_named(i, name)).map(|i| i as i32)
    }

    /// The line that `l` is, unless it is `auto` or a span (§8.3); `end` tells which edge it is for.
    fn line(&self, l: &Line, end: bool) -> Option<i32> {
        if l.span || l.is_auto() {
            return None;
        }
        let count = self.count as i32;
        let Some(name) = &l.name else {
            return Some(match l.n? {
                n if n > 0 => n - 1,
                n => count + 1 + n,
            });
        };
        if l.n.is_none() {
            let edge = format!("{name}{}", if end { "-end" } else { "-start" });
            let there = self.named(&edge).next();
            if there.is_some() {
                return there;
            }
        }
        // All lines that aren't in the explicit grid are taken to have the name.
        Some(match l.n.unwrap_or(1) {
            n if n > 0 => {
                let there = self.named(name).count() as i32;
                self.named(name).nth(n as usize - 1).unwrap_or(count + n - there)
            }
            n => {
                let there = self.named(name).count() as i32;
                self.named(name).rev().nth(-n as usize - 1).unwrap_or(n + there)
            }
        })
    }

    /// The line that is the `n`th called `name` from line `from`, onwards or backwards.
    fn span(&self, from: i32, n: i32, name: &str, back: bool) -> i32 {
        let count = self.count as i32;
        if back {
            let before: Vec<i32> = self.named(name).rev().filter(|i| *i < from).take(n as usize).collect();
            let left = n - before.len() as i32;
            match before.last() {
                Some(i) if left == 0 => *i,
                _ => from.min(0) - left,
            }
        } else {
            let after: Vec<i32> = self.named(name).filter(|i| *i > from).take(n as usize).collect();
            let left = n - after.len() as i32;
            match after.last() {
                Some(i) if left == 0 => *i,
                _ => from.max(count) + left,
            }
        }
    }

    /// Where something between those lines is, or how many tracks it spans (§8.3, §8.3.1).
    pub fn place(&self, start: &Line, end: &Line) -> Place {
        let limit = |v: i32| v.clamp(-MOST, MOST);
        let tracks = |l: &Line| match l {
            // (A span to a named line, from who knows where, is one track.)
            Line { span: true, name: None, n: Some(n), .. } => *n,
            _ => 1,
        };
        let far = |from: i32, l: &Line, back: bool| match (l.span, &l.name) {
            (true, Some(name)) => self.span(from, l.n.unwrap_or(1), name, back),
            _ if back => from - tracks(l),
            _ => from + tracks(l),
        };
        let (a, b) = match (self.line(start, false), self.line(end, true)) {
            (Some(a), Some(b)) if a == b => (a, a + 1),
            (Some(a), Some(b)) => (a.min(b), a.max(b)),
            (Some(a), None) => (a, far(a, end, false)),
            (None, Some(b)) => (far(b, start, true), b),
            (None, None) => {
                return Place::Span(limit(if start.span { tracks(start) } else { tracks(end) }).max(1));
            }
        };
        let a = limit(a).min(MOST - 1);
        Place::At(a, limit(b).max(a + 1))
    }

    /// The two lines that an absolutely positioned box is between, where it says so (§9.1).
    pub fn edges(&self, start: &Line, end: &Line) -> (Option<i32>, Option<i32>) {
        match (self.line(start, false), self.line(end, true)) {
            // (As in browsers. One could also read it as `auto`, which is the edge of the padding here.)
            (Some(a), Some(b)) if a == b => (Some(a), Some(a + 1)),
            (Some(a), Some(b)) => (Some(a.min(b)), Some(a.max(b))),
            (Some(a), None) if end.span => match self.place(start, end) {
                Place::At(a, b) => (Some(a), Some(b)),
                Place::Span(_) => (Some(a), None),
            },
            (None, Some(b)) if start.span => match self.place(start, end) {
                Place::At(a, b) => (Some(a), Some(b)),
                Place::Span(_) => (None, Some(b)),
            },
            lines => lines,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    At(i32, i32),
    /// Anywhere, over so many tracks.
    Span(i32),
}

/// The cells that are taken: for each track of the one axis, where along the other.
#[derive(Default)]
struct Taken(FxHashMap<i32, Vec<(i32, i32)>>);

impl Taken {
    fn take(&mut self, major: (i32, i32), minor: (i32, i32)) {
        for i in major.0..major.1 {
            let row = self.0.entry(i).or_default();
            // (Items often come one after the other.)
            match row.last_mut() {
                Some(last) if last.1 == minor.0 => last.1 = minor.1,
                _ => row.push(minor),
            }
        }
    }

    /// Where what is in the way of an item there ends, along the minor axis.
    fn beyond(&self, major: (i32, i32), minor: (i32, i32)) -> Option<i32> {
        (major.0..major.1)
            .filter_map(|i| self.0.get(&i))
            .flatten()
            .filter(|t| t.0 < minor.1 && t.1 > minor.0)
            .map(|t| t.1)
            .max()
    }
}

/// §8.5 "Grid Item Placement Algorithm": where items are, in the order they come in, in a grid with
/// so many explicit columns and rows.
pub fn auto_place(items: &[[Place; 2]], count: [usize; 2], flow: Flow) -> Vec<Area> {
    // The grid grows along the major axis, which is that of the rows in a grid that fills row by row.
    let (major, minor) = if flow.column { (0, 1) } else { (1, 0) };
    let mut at: Vec<[Option<(i32, i32)>; 2]> = items
        .iter()
        .map(|i| {
            i.map(|p| match p {
                Place::At(a, b) => Some((a, b)),
                Place::Span(_) => None,
            })
        })
        .collect();
    let spans = |i: usize, axis: usize| match items[i][axis] {
        Place::At(a, b) => b - a,
        Place::Span(n) => n,
    };
    let first = |axis: usize| at.iter().filter_map(|i| i[axis]).map(|i| i.0).min().unwrap_or(0).min(0);
    let (major_start, minor_start) = (first(major), first(minor));
    let mut taken = Taken::default();
    for i in &at {
        if let (Some(a), Some(b)) = (i[major], i[minor]) {
            taken.take(a, b);
        }
    }
    // The items that are locked to a row.
    let mut cursors: FxHashMap<i32, i32> = FxHashMap::default();
    for (i, item) in at.iter_mut().enumerate() {
        let (Some(row), None) = (item[major], item[minor]) else { continue };
        let n = spans(i, minor);
        let mut from = match cursors.get(&row.0) {
            Some(c) if !flow.dense => *c,
            _ => minor_start,
        };
        while let Some(next) = taken.beyond(row, (from, from + n)) {
            from = next;
        }
        item[minor] = Some((from, from + n));
        taken.take(row, (from, from + n));
        cursors.insert(row.0, from + n);
    }
    // How many columns there are.
    let mut minor_end = count[minor] as i32;
    for (i, item) in at.iter().enumerate() {
        minor_end = minor_end.max(item[minor].map_or(minor_start + spans(i, minor), |m| m.1));
    }
    // All others.
    let mut cursor = (major_start, minor_start);
    for (i, item) in at.iter_mut().enumerate() {
        if item[major].is_some() {
            continue;
        }
        let rows = spans(i, major);
        if flow.dense {
            cursor = (major_start, minor_start);
        }
        if let Some(column) = item[minor] {
            if column.0 < cursor.1 {
                cursor.0 += 1;
            }
            cursor.1 = column.0;
            while taken.beyond((cursor.0, cursor.0 + rows), column).is_some() {
                cursor.0 += 1;
            }
        } else {
            let n = spans(i, minor);
            loop {
                if cursor.1 + n > minor_end {
                    cursor = (cursor.0 + 1, minor_start);
                }
                match taken.beyond((cursor.0, cursor.0 + rows), (cursor.1, cursor.1 + n)) {
                    Some(next) => cursor.1 = next,
                    None => break,
                }
            }
            item[minor] = Some((cursor.1, cursor.1 + n));
        }
        let row = (cursor.0, cursor.0 + rows);
        item[major] = Some(row);
        taken.take(row, item[minor].unwrap_or((cursor.1, cursor.1 + 1)));
    }
    at.into_iter().map(|i| i.map(|a| a.unwrap_or((0, 1)))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Line {
        let mut g = bb_style::grid::Grid::default();
        let read = bb_css::grid::Reader { length: &|_| None, number: &|_| None };
        g.set("grid-row-start", &bb_css::parser::parse_component_values(text), &read).expect(text);
        g.lines[0].clone()
    }

    fn explicit(names: &[&str]) -> Explicit {
        let names = names.iter().map(|n| n.split_whitespace().map(str::to_string).collect()).collect();
        Explicit::new(names, None, 0)
    }

    #[test]
    fn lines() {
        let e = explicit(&["a", "b", "a", "main-start", "", "main-end"]);
        let at = |a: &str, b: &str| e.place(&line(a), &line(b));
        assert_eq!(at("1", "3"), Place::At(0, 2));
        assert_eq!(at("3", "1"), Place::At(0, 2));
        assert_eq!(at("2", "2"), Place::At(1, 2));
        assert_eq!(at("-1", "auto"), Place::At(5, 6));
        assert_eq!(at("-2", "-9"), Place::At(-3, 4));
        assert_eq!(at("main", "main"), Place::At(3, 5));
        assert_eq!(at("a", "a 2"), Place::At(0, 2));
        // One more than there are is the first line after the explicit grid.
        assert_eq!(at("a 3", "auto"), Place::At(6, 7));
        assert_eq!(at("a -3", "auto"), Place::At(-1, 0));
        assert_eq!(at("nowhere", "auto"), Place::At(6, 7));
        assert_eq!(at("1", "span a"), Place::At(0, 2));
        assert_eq!(at("1", "span 2 a"), Place::At(0, 6));
        assert_eq!(at("span b", "4"), Place::At(1, 3));
        assert_eq!(at("span 2 b", "4"), Place::At(-1, 3));
        assert_eq!(at("span 3", "2"), Place::At(-2, 1));
        assert_eq!(at("span 3", "span 2"), Place::Span(3));
        assert_eq!(at("span x", "auto"), Place::Span(1));
        assert_eq!(at("auto", "span 2"), Place::Span(2));
        assert_eq!(at("999999", "auto"), Place::At(MOST - 1, MOST));
    }

    #[test]
    fn filling() {
        let (one, two) = (Place::Span(1), Place::Span(2));
        let items = [[two, one], [two, one], [one, one], [Place::At(0, 1), one], [one, Place::At(0, 1)]];
        let at = |flow| -> Vec<(i32, i32)> {
            auto_place(&items, [3, 0], flow).iter().map(|a| (a[0].0, a[1].0)).collect()
        };
        let row = Flow::default();
        // What is locked to the first row is placed before the others.
        assert_eq!(at(row), [(1, 0), (0, 1), (2, 1), (0, 2), (0, 0)]);
        assert_eq!(at(Flow { dense: true, ..row }), [(1, 0), (0, 1), (2, 1), (0, 2), (0, 0)]);
        let sparse = [[one, one], [two, one], [two, one], [one, one]];
        let at = |flow| auto_place(&sparse, [2, 0], flow)[3];
        assert_eq!(at(row), [(0, 1), (3, 4)]);
        assert_eq!(at(Flow { dense: true, ..row }), [(1, 2), (0, 1)]);
        assert_eq!(
            auto_place(&sparse[..2], [2, 2], Flow { column: true, dense: false })[1],
            [(0, 2), (1, 2)]
        );
    }
}
