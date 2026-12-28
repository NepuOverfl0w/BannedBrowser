//! The properties that make grids and place what is in them (CSS Grid Layout 2 §7, §8), as parsed
//! and serialized values. There are no subgrids.
//!
//! Sizes are of type `L`: computed values have [`crate::LP`]s, specified ones the text of theirs.

use crate::cssom::{serialize_ident, serialize_string};
use crate::motion::WIDE;
use crate::shorthands::longhands;
use crate::{Cv, Token};

/// `<track-breadth>`.
#[derive(Debug, Clone, PartialEq)]
pub enum Breadth<L> {
    Length(L),
    /// `fr`
    Flex(f32),
    MinContent,
    MaxContent,
    Auto,
}

/// `<track-size>`.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackSize<L> {
    One(Breadth<L>),
    MinMax(Breadth<L>, Breadth<L>),
    FitContent(L),
}

/// `<line-names>`; empty where there are none.
pub type Names = Vec<String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    Times(u16),
    AutoFill,
    AutoFit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item<L> {
    Track(TrackSize<L>),
    Repeat(Count, Tracks<TrackSize<L>>),
}

/// Tracks, or groups of them, with the names of the lines before, between and after them: there is
/// always one more of those.
#[derive(Debug, Clone, PartialEq)]
pub struct Tracks<T> {
    pub names: Vec<Names>,
    pub items: Vec<T>,
}

/// `grid-template-columns` or `-rows`; `none` has no items.
pub type TrackList<L> = Tracks<Item<L>>;

/// `grid-template-areas`: rows of as many cells each, which are in the area with that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Areas {
    pub rows: Vec<Vec<Option<String>>>,
}

/// `grid-auto-flow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flow {
    pub column: bool,
    pub dense: bool,
}

/// `<grid-line>`; the default is `auto`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Line {
    pub span: bool,
    pub n: Option<i32>,
    /// What that is as a specified value, if it is calculated.
    pub calculation: Option<String>,
    pub name: Option<String>,
}

/// The values of all these properties.
#[derive(Debug, Clone, PartialEq)]
pub struct Grid<L> {
    pub columns: TrackList<L>,
    pub rows: TrackList<L>,
    pub areas: Option<Areas>,
    pub auto_columns: Vec<TrackSize<L>>,
    pub auto_rows: Vec<TrackSize<L>>,
    pub flow: Flow,
    /// `grid-row-start`, `grid-column-start`, `grid-row-end` and `grid-column-end`.
    pub lines: [Line; 4],
}

/// More lines than that, or as many tracks, aren't told apart (CSS Grid 2 §6.6 "Clamping Overly
/// Large Grids").
pub const MOST: i32 = 10_000;

impl<T> Default for Tracks<T> {
    fn default() -> Self {
        Tracks { names: vec![Names::new()], items: Vec::new() }
    }
}

impl<L> TrackSize<L> {
    pub const AUTO: TrackSize<L> = TrackSize::One(Breadth::Auto);

    fn is_auto(&self) -> bool {
        matches!(self, TrackSize::One(Breadth::Auto))
    }

    /// `<fixed-size>`.
    fn is_fixed(&self) -> bool {
        let fixed = |b: &Breadth<L>| matches!(b, Breadth::Length(_));
        match self {
            TrackSize::One(b) => fixed(b),
            TrackSize::MinMax(a, b) => fixed(a) || fixed(b),
            TrackSize::FitContent(_) => false,
        }
    }
}

impl<L> Default for Grid<L> {
    fn default() -> Self {
        Grid {
            columns: Tracks::default(),
            rows: Tracks::default(),
            areas: None,
            auto_columns: vec![TrackSize::AUTO],
            auto_rows: vec![TrackSize::AUTO],
            flow: Flow::default(),
            lines: Default::default(),
        }
    }
}

impl Areas {
    /// The first and last row and column of the area called `name`.
    pub fn find(&self, name: &str) -> Option<[usize; 4]> {
        let of = |cell: &Option<String>| cell.as_deref() == Some(name);
        let first = self.rows.iter().position(|r| r.iter().any(of))?;
        let last = self.rows.iter().rposition(|r| r.iter().any(of))?;
        let row = &self.rows[first];
        Some([first, row.iter().position(of)?, last, row.iter().rposition(of)?])
    }

    /// The names of all areas.
    pub fn names(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.rows.iter().flatten().flatten().map(|n| n.as_str()).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn columns(&self) -> usize {
        self.rows.first().map_or(0, |r| r.len())
    }
}

impl Line {
    pub fn is_auto(&self) -> bool {
        *self == Line::default()
    }

    /// Whether it is only a name.
    fn is_name(&self) -> bool {
        self.name.is_some() && self.n.is_none() && !self.span
    }
}

/// Property `name` without what is before it in its older names, if it is one of these.
pub fn property(name: &str) -> Option<&'static str> {
    const ALL: [&str; 15] = [
        "grid-template-columns",
        "grid-template-rows",
        "grid-template-areas",
        "grid-auto-columns",
        "grid-auto-rows",
        "grid-auto-flow",
        "grid-row-start",
        "grid-column-start",
        "grid-row-end",
        "grid-column-end",
        "grid-template",
        "grid",
        "grid-area",
        "grid-row",
        "grid-column",
    ];
    name.strip_prefix("grid").and_then(|_| ALL.into_iter().find(|p| *p == name))
}

/// How sizes and integers are read.
pub struct Reader<'a, L> {
    /// A `<length-percentage>`; where it isn't calculated, it isn't negative.
    pub length: &'a dyn Fn(&Cv) -> Option<L>,
    /// The value of a math function that is a number, with its text if that matters.
    pub number: &'a dyn Fn(&Cv) -> Option<(f32, Option<String>)>,
}

fn items(v: &[Cv]) -> Vec<&Cv> {
    v.iter().filter(|c| !c.is_ws()).collect()
}

/// A `<custom-ident>` that can name a line.
fn line_name(c: &Cv) -> Option<String> {
    let n = c.ident()?;
    let reserved = ["span", "auto", "default"].iter().chain(WIDE).any(|w| n.eq_ignore_ascii_case(w));
    (!reserved).then(|| n.to_string())
}

/// `<line-names>`.
fn line_names(c: &Cv) -> Option<Names> {
    let Cv::Block('[', inner) = c else { return None };
    items(inner).into_iter().map(line_name).collect()
}

/// A name in a string of `grid-template-areas`, or None for `.`; the rows of cells of one.
fn cells(s: &str) -> Option<Vec<Option<String>>> {
    let mut out = Vec::new();
    let mut rest = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0C']);
    while let Some(first) = rest.chars().next() {
        let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii();
        let is_dot = |c: char| c == '.';
        let len = |of: &dyn Fn(char) -> bool| rest.find(|c| !of(c)).unwrap_or(rest.len());
        let n = match first {
            '.' => len(&is_dot),
            c if word(c) => len(&word),
            _ => return None,
        };
        out.push((first != '.').then(|| rest[..n].to_string()));
        rest = rest[n..].trim_start_matches([' ', '\t', '\n', '\r', '\x0C']);
    }
    (!out.is_empty()).then_some(out)
}

/// The areas of some strings (§7.3): each has to be a rectangle.
fn areas(strings: &[&str]) -> Option<Areas> {
    let rows = strings.iter().map(|s| cells(s)).collect::<Option<Vec<_>>>()?;
    let a = Areas { rows };
    let same = a.rows.iter().all(|r| r.len() == a.columns());
    let whole = |name: &&str| {
        let Some([r0, c0, r1, c1]) = a.find(name) else { return false };
        a.rows.iter().enumerate().all(|(r, row)| {
            row.iter().enumerate().all(|(c, cell)| {
                let inside = (r0..=r1).contains(&r) && (c0..=c1).contains(&c);
                inside == (cell.as_deref() == Some(*name))
            })
        })
    };
    (same && !a.rows.is_empty() && a.names().iter().all(whole)).then_some(a)
}

impl<L: Clone + PartialEq> Reader<'_, L> {
    fn length(&self, c: &Cv) -> Option<L> {
        let negative = match c {
            Cv::Token(
                Token::Dimension { value, .. } | Token::Percentage(value) | Token::Number { value, .. },
            ) => *value < 0.0,
            _ => false,
        };
        if negative {
            return None;
        }
        (self.length)(c)
    }

    fn integer(&self, c: &Cv) -> Option<(i32, Option<String>)> {
        let limit = |v: f32| (v.round() as i32).clamp(-MOST, MOST);
        match c {
            Cv::Token(Token::Number { value, int: true }) => Some((limit(*value), None)),
            Cv::Function(..) => (self.number)(c).map(|(v, text)| (limit(v), text)),
            _ => None,
        }
    }

    fn breadth(&self, c: &Cv) -> Option<Breadth<L>> {
        Some(match c {
            Cv::Token(Token::Dimension { value, unit }) if unit.eq_ignore_ascii_case("fr") => {
                Breadth::Flex(Some(*value).filter(|v| *v >= 0.0)?)
            }
            c if c.is_ident("auto") => Breadth::Auto,
            c if c.is_ident("min-content") => Breadth::MinContent,
            c if c.is_ident("max-content") => Breadth::MaxContent,
            c => Breadth::Length(self.length(c)?),
        })
    }

    fn size(&self, c: &Cv) -> Option<TrackSize<L>> {
        if let Cv::Function(f, args) = c {
            let args: Vec<_> = args.split(|c| c.is_comma()).map(items).collect();
            if f.eq_ignore_ascii_case("minmax") {
                let [[min], [max]] = [args.first()?.as_slice(), args.get(1)?.as_slice()] else { return None };
                let min = self.breadth(min).filter(|b| !matches!(b, Breadth::Flex(_)))?;
                return (args.len() == 2).then_some(TrackSize::MinMax(min, self.breadth(max)?));
            }
            if f.eq_ignore_ascii_case("fit-content") {
                let [one] = args.as_slice() else { return None };
                let [limit] = one.as_slice() else { return None };
                return self.length(limit).map(TrackSize::FitContent);
            }
        }
        self.breadth(c).map(TrackSize::One)
    }

    /// `[ <line-names>? T ]+ <line-names>?`.
    fn tracks<T>(&self, v: &[&Cv], one: impl Fn(&Cv) -> Option<T>) -> Option<Tracks<T>> {
        let mut out = Tracks::default();
        let mut named = false;
        for c in v {
            if let Some(n) = line_names(c) {
                if std::mem::replace(&mut named, true) {
                    return None;
                }
                *out.names.last_mut()? = n;
            } else {
                out.items.push(one(c)?);
                out.names.push(Names::new());
                named = false;
            }
        }
        (!out.items.is_empty()).then_some(out)
    }

    fn repeat(&self, c: &Cv) -> Option<Item<L>> {
        let Cv::Function(f, args) = c else { return None };
        if !f.eq_ignore_ascii_case("repeat") {
            return None;
        }
        let comma = args.iter().position(|c| c.is_comma())?;
        let [count] = items(&args[..comma])[..] else { return None };
        let of = self.tracks(&items(&args[comma + 1..]), |c| self.size(c))?;
        let count = match count {
            c if c.is_ident("auto-fill") => Count::AutoFill,
            c if c.is_ident("auto-fit") => Count::AutoFit,
            c => match self.integer(c)? {
                // (A calculated one is brought into the range.)
                (n, _) if n >= 1 || matches!(c, Cv::Function(..)) => Count::Times(n.max(1) as u16),
                _ => return None,
            },
        };
        Some(Item::Repeat(count, of))
    }

    /// `none | <track-list> | <auto-track-list>` (§7.2).
    fn track_list(&self, v: &[&Cv]) -> Option<TrackList<L>> {
        if matches!(v, [c] if c.is_ident("none")) {
            return Some(Tracks::default());
        }
        let list = self.tracks(v, |c| self.repeat(c).or_else(|| self.size(c).map(Item::Track)))?;
        let auto = list.items.iter().filter(|i| matches!(i, Item::Repeat(c, _) if !c.is_times())).count();
        let fixed = |i: &Item<L>| match i {
            Item::Track(t) => t.is_fixed(),
            Item::Repeat(_, of) => of.items.iter().all(|t| t.is_fixed()),
        };
        (auto == 0 || auto == 1 && list.items.iter().all(fixed)).then_some(list)
    }

    fn sizes(&self, v: &[&Cv]) -> Option<Vec<TrackSize<L>>> {
        let sizes: Vec<_> = v.iter().map(|c| self.size(c)).collect::<Option<_>>()?;
        (!sizes.is_empty()).then_some(sizes)
    }

    fn line(&self, v: &[&Cv]) -> Option<Line> {
        if matches!(v, [c] if c.is_ident("auto")) {
            return Some(Line::default());
        }
        let mut out = Line::default();
        let mut calculated = false;
        for (i, c) in v.iter().enumerate() {
            if c.is_ident("span") {
                // (It comes before or after the other two.)
                if out.span || i > 0 && i + 1 < v.len() {
                    return None;
                }
                out.span = true;
            } else if let (None, Some(name)) = (&out.name, line_name(c)) {
                out.name = Some(name);
            } else {
                let (n, text) = self.integer(c).filter(|_| out.n.is_none())?;
                calculated = matches!(c, Cv::Function(..));
                (out.n, out.calculation) = (Some(n), text);
            }
        }
        if out.n.is_none() && out.name.is_none() {
            return None;
        }
        match out.n {
            Some(n) if out.span && n < 1 => {
                if !calculated {
                    return None;
                }
                out.n = Some(1);
            }
            Some(0) if !calculated => return None,
            _ => {}
        }
        Some(out)
    }

    /// The strings of `grid-template`, with the names of lines and sizes of rows between them.
    fn drawn(&self, v: &[&Cv]) -> Option<(TrackList<L>, Areas)> {
        let mut rows = Tracks::default();
        let mut strings = Vec::new();
        let mut i = 0;
        let names = |i: &mut usize| {
            let n = v.get(*i).and_then(|c| line_names(c));
            *i += usize::from(n.is_some());
            n.unwrap_or_default()
        };
        while i < v.len() {
            rows.names.last_mut()?.extend(names(&mut i));
            let Some(Cv::Token(Token::String(s))) = v.get(i) else { return None };
            strings.push(s.as_str());
            i += 1;
            let size = v.get(i).and_then(|c| self.size(c));
            i += usize::from(size.is_some());
            rows.items.push(Item::Track(size.unwrap_or(TrackSize::AUTO)));
            rows.names.push(names(&mut i));
        }
        Some((rows, areas(&strings)?))
    }
}

impl Count {
    fn is_times(self) -> bool {
        matches!(self, Count::Times(_))
    }
}

/// What is before and after the `/`, if there is one.
fn halves<'a, 'b>(v: &'b [&'a Cv]) -> (&'b [&'a Cv], Option<&'b [&'a Cv]>) {
    match v.iter().position(|c| c.is_delim('/')) {
        Some(at) => (&v[..at], Some(&v[at + 1..])),
        None => (v, None),
    }
}

/// `auto-flow && dense?` at the start of `v`: whether it is dense, and what follows.
fn auto_flow<'a, 'b>(v: &'b [&'a Cv]) -> Option<(bool, &'b [&'a Cv])> {
    let is = |i: usize, w: &str| v.get(i).is_some_and(|c| c.is_ident(w));
    match () {
        _ if is(0, "auto-flow") && is(1, "dense") || is(0, "dense") && is(1, "auto-flow") => {
            Some((true, &v[2..]))
        }
        _ if is(0, "auto-flow") => Some((false, &v[1..])),
        _ => None,
    }
}

impl<L: Clone + PartialEq> Grid<L> {
    /// Take what declaration `name: v` sets, with a name from [`property`]; None if it is invalid.
    pub fn set(&mut self, name: &str, v: &[Cv], read: &Reader<L>) -> Option<()> {
        let all = items(v);
        let none = matches!(all[..], [c] if c.is_ident("none"));
        match name {
            "grid-template-columns" => self.columns = read.track_list(&all)?,
            "grid-template-rows" => self.rows = read.track_list(&all)?,
            "grid-template-areas" if none => self.areas = None,
            "grid-template-areas" => {
                let strings: Vec<&str> = all
                    .iter()
                    .map(|c| match c {
                        Cv::Token(Token::String(s)) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect::<Option<_>>()?;
                self.areas = Some(areas(&strings)?);
            }
            "grid-auto-columns" => self.auto_columns = read.sizes(&all)?,
            "grid-auto-rows" => self.auto_rows = read.sizes(&all)?,
            "grid-auto-flow" => {
                let mut flow = Flow::default();
                let mut way = false;
                for c in &all {
                    match c {
                        c if c.is_ident("dense") && !flow.dense => flow.dense = true,
                        c if (c.is_ident("row") || c.is_ident("column")) && !way => {
                            (way, flow.column) = (true, c.is_ident("column"));
                        }
                        _ => return None,
                    }
                }
                self.flow = (!all.is_empty()).then_some(flow)?;
            }
            "grid-template" => {
                let (rows, columns) = halves(&all);
                if none {
                    (self.rows, self.columns, self.areas) = (Tracks::default(), Tracks::default(), None);
                } else if let Some((rows, areas)) = read.drawn(rows) {
                    self.columns = match columns {
                        Some(c) => read.tracks(c, |c| read.size(c).map(Item::Track))?,
                        None => Tracks::default(),
                    };
                    (self.rows, self.areas) = (rows, Some(areas));
                } else {
                    self.rows = read.track_list(rows)?;
                    (self.columns, self.areas) = (read.track_list(columns?)?, None);
                }
            }
            "grid" => {
                let mut g = Grid { lines: self.lines.clone(), ..Grid::default() };
                let (rows, columns) = halves(&all);
                let sizes = |v: &[&Cv]| match v {
                    [] => Some(vec![TrackSize::AUTO]),
                    v => read.sizes(v),
                };
                if let (Some((dense, rows)), Some(columns)) = (auto_flow(rows), columns) {
                    g.flow.dense = dense;
                    (g.auto_rows, g.columns) = (sizes(rows)?, read.track_list(columns)?);
                } else if let Some((dense, columns)) = columns.and_then(auto_flow) {
                    g.flow = Flow { column: true, dense };
                    (g.rows, g.auto_columns) = (read.track_list(rows)?, sizes(columns)?);
                } else {
                    g.set("grid-template", v, read)?;
                }
                *self = g;
            }
            _ => {
                let at: &[usize] = match name {
                    "grid-row-start" => &[0],
                    "grid-column-start" => &[1],
                    "grid-row-end" => &[2],
                    "grid-column-end" => &[3],
                    "grid-row" => &[0, 2],
                    "grid-column" => &[1, 3],
                    "grid-area" => &[0, 1, 2, 3],
                    _ => return None,
                };
                let mut given = Vec::new();
                for part in all.split(|c| c.is_delim('/')) {
                    given.push(read.line(part)?);
                }
                if given.len() > at.len() {
                    return None;
                }
                for i in given.len()..at.len() {
                    // §8.4: a name stands for the other end, too, or for all.
                    let from: &Line = &given[if at.len() == 4 && i == 3 { 1 } else { 0 }];
                    given.push(if from.is_name() { from.clone() } else { Line::default() });
                }
                for (i, line) in at.iter().zip(given) {
                    self.lines[*i] = line;
                }
            }
        }
        Some(())
    }

    /// Take what property `name` sets from `from`.
    pub fn copy(&mut self, name: &str, from: &Grid<L>) {
        for n in longhands(name).iter().copied().chain(property(name)) {
            match n {
                "grid-template-columns" => self.columns = from.columns.clone(),
                "grid-template-rows" => self.rows = from.rows.clone(),
                "grid-template-areas" => self.areas = from.areas.clone(),
                "grid-auto-columns" => self.auto_columns = from.auto_columns.clone(),
                "grid-auto-rows" => self.auto_rows = from.auto_rows.clone(),
                "grid-auto-flow" => self.flow = from.flow,
                "grid-row-start" => self.lines[0] = from.lines[0].clone(),
                "grid-column-start" => self.lines[1] = from.lines[1].clone(),
                "grid-row-end" => self.lines[2] = from.lines[2].clone(),
                "grid-column-end" => self.lines[3] = from.lines[3].clone(),
                _ => {}
            }
        }
    }

    /// The values of all these properties, with `text` for sizes. A shorthand that can't stand for
    /// its longhands is empty.
    pub fn values(&self, text: &dyn Fn(&L) -> String, put: &mut dyn FnMut(&'static str, String)) {
        let sizes = |v: &[TrackSize<L>]| v.iter().map(|t| size(t, text)).collect::<Vec<_>>().join(" ");
        put("grid-template-columns", track_list(&self.columns, text));
        put("grid-template-rows", track_list(&self.rows, text));
        put(
            "grid-template-areas",
            match &self.areas {
                None => "none".into(),
                Some(a) => a.rows.iter().map(|r| row(r)).collect::<Vec<_>>().join(" "),
            },
        );
        put("grid-auto-columns", sizes(&self.auto_columns));
        put("grid-auto-rows", sizes(&self.auto_rows));
        let flow = match (self.flow.column, self.flow.dense) {
            (false, false) => "row",
            (false, true) => "dense",
            (true, false) => "column",
            (true, true) => "column dense",
        };
        put("grid-auto-flow", flow.into());
        for (i, name) in longhands("grid-area").iter().enumerate() {
            put(name, line(&self.lines[i]));
        }
        let template = self.template(text).unwrap_or_default();
        put("grid-template", template.clone());
        let auto = |v: &[TrackSize<L>]| matches!(v, [t] if t.is_auto());
        let flowing = |v: &[TrackSize<L>]| {
            let mut out = String::from(if self.flow.dense { "auto-flow dense" } else { "auto-flow" });
            if !auto(v) {
                out += &format!(" {}", sizes(v));
            }
            out
        };
        put(
            "grid",
            if self.flow == Flow::default() && auto(&self.auto_rows) && auto(&self.auto_columns) {
                template
            } else if self.areas.is_some() {
                String::new()
            } else if self.flow.column && self.columns.items.is_empty() && auto(&self.auto_rows) {
                format!("{} / {}", track_list(&self.rows, text), flowing(&self.auto_columns))
            } else if !self.flow.column && self.rows.items.is_empty() && auto(&self.auto_columns) {
                format!("{} / {}", flowing(&self.auto_rows), track_list(&self.columns, text))
            } else {
                String::new()
            },
        );
        for (name, at) in [("grid-row", &[0, 2][..]), ("grid-column", &[1, 3]), ("grid-area", &[0, 1, 2, 3])]
        {
            let mut n = at.len();
            // Leave out what the others stand for.
            while n > 1 {
                let from = &self.lines[at[if n == 4 { 1 } else { 0 }]];
                let implied = if from.is_name() { from.clone() } else { Line::default() };
                if self.lines[at[n - 1]] != implied {
                    break;
                }
                n -= 1;
            }
            put(name, at[..n].iter().map(|&i| line(&self.lines[i])).collect::<Vec<_>>().join(" / "));
        }
    }

    fn template(&self, text: &dyn Fn(&L) -> String) -> Option<String> {
        let columns = track_list(&self.columns, text);
        let Some(areas) = &self.areas else {
            if self.rows.items.is_empty() && self.columns.items.is_empty() {
                return Some("none".into());
            }
            return Some(format!("{} / {columns}", track_list(&self.rows, text)));
        };
        let plain = |t: &TrackList<L>| t.items.iter().all(|i| matches!(i, Item::Track(_)));
        if !plain(&self.rows) || !plain(&self.columns) || self.rows.items.len() != areas.rows.len() {
            return None;
        }
        let mut out: Vec<String> = Vec::new();
        for ((n, item), cells) in self.rows.names.iter().zip(&self.rows.items).zip(&areas.rows) {
            out.extend(names(n));
            out.push(row(cells));
            if let Item::Track(t) = item {
                out.extend((!t.is_auto()).then(|| size(t, text)));
            }
        }
        out.extend(self.rows.names.last().and_then(names));
        if !self.columns.items.is_empty() {
            out.push(format!("/ {columns}"));
        }
        Some(out.join(" "))
    }
}

/// `[a b]`, if there are any.
pub fn names(n: &Names) -> Option<String> {
    let all: Vec<String> = n.iter().map(|n| serialize_ident(n)).collect();
    (!n.is_empty()).then(|| format!("[{}]", all.join(" ")))
}

fn row(cells: &[Option<String>]) -> String {
    serialize_string(&cells.iter().map(|c| c.as_deref().unwrap_or(".")).collect::<Vec<_>>().join(" "))
}

fn breadth<L>(b: &Breadth<L>, text: &dyn Fn(&L) -> String) -> String {
    match b {
        Breadth::Length(l) => text(l),
        Breadth::Flex(f) => format!("{f}fr"),
        Breadth::MinContent => "min-content".into(),
        Breadth::MaxContent => "max-content".into(),
        Breadth::Auto => "auto".into(),
    }
}

fn size<L>(t: &TrackSize<L>, text: &dyn Fn(&L) -> String) -> String {
    match t {
        TrackSize::One(b) => breadth(b, text),
        TrackSize::MinMax(a, b) => format!("minmax({}, {})", breadth(a, text), breadth(b, text)),
        TrackSize::FitContent(l) => format!("fit-content({})", text(l)),
    }
}

fn tracks<T>(t: &Tracks<T>, one: &dyn Fn(&T) -> String) -> String {
    let mut out: Vec<String> = Vec::new();
    for (n, item) in t.names.iter().zip(&t.items) {
        out.extend(names(n));
        out.push(one(item));
    }
    out.extend(t.names.last().and_then(names));
    out.join(" ")
}

fn track_list<L>(t: &TrackList<L>, text: &dyn Fn(&L) -> String) -> String {
    if t.items.is_empty() {
        return "none".into();
    }
    tracks(t, &|item| match item {
        Item::Track(t) => size(t, text),
        Item::Repeat(count, of) => {
            let count = match count {
                Count::Times(n) => n.to_string(),
                Count::AutoFill => "auto-fill".into(),
                Count::AutoFit => "auto-fit".into(),
            };
            format!("repeat({count}, {})", tracks(of, &|t| size(t, text)))
        }
    })
}

fn line(l: &Line) -> String {
    let mut out: Vec<String> = Vec::new();
    out.extend(l.span.then(|| "span".into()));
    match (&l.calculation, l.n) {
        (Some(c), _) => out.push(c.clone()),
        (_, Some(1)) if l.span && l.name.is_some() => {}
        (_, n) => out.extend(n.map(|n| n.to_string())),
    }
    out.extend(l.name.as_deref().map(serialize_ident));
    if out.is_empty() {
        "auto".into()
    } else {
        out.join(" ")
    }
}

/// How specified values are read.
fn as_text<R>(f: impl FnOnce(&Reader<String>) -> R) -> R {
    use crate::transform::{calculated, length_percentage, text};
    f(&Reader {
        length: &|c| length_percentage(c, &|l| Some(l.value)).map(|_| text(c, "px")),
        number: &|c| {
            calculated(c, &[crate::calc::Kind::Number], &|l| Some(l.value))
                .map(|v| (v as f32, Some(text(c, ""))))
        },
    })
}

/// The longhands that declaration `name: v` sets, with their specified values; None if it is
/// invalid. The name is one from [`property`].
pub fn specified(name: &str, v: &[Cv]) -> Option<Vec<(&'static str, String)>> {
    let mut g = Grid::<String>::default();
    as_text(|read| g.set(name, v, read))?;
    let mut out = Vec::new();
    g.values(&String::clone, &mut |n, value| {
        if n == name && longhands(name).is_empty() || longhands(name).contains(&n) {
            out.push((n, value));
        }
    });
    Some(out)
}

/// The value of shorthand `name` for longhands with those values, or "" if there is none.
pub fn shorthand(name: &str, values: &[(&str, String)]) -> String {
    let mut g = Grid::<String>::default();
    for (n, v) in values {
        let v = crate::parser::parse_component_values(v);
        if as_text(|read| g.set(n, &v, read)).is_none() {
            return String::new();
        }
    }
    let mut out = String::new();
    g.values(&String::clone, &mut |n, v| {
        if n == name {
            out = v;
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values as values;

    /// What a declaration sets, as `name: value` lines.
    fn set(name: &str, v: &str) -> Option<Vec<String>> {
        Some(specified(name, &values(v))?.into_iter().map(|(n, v)| format!("{n}: {v}")).collect())
    }

    #[test]
    fn track_lists() {
        for (v, want) in [
            ("none", "none"),
            ("10PX  Auto 1.50fr", "10px auto 1.5fr"),
            ("[a  b] minmax( 10px,1fr ) [c]", "[a b] minmax(10px, 1fr) [c]"),
            ("[] 10px [] []", ""),
            ("fit-content(20%) min-content max-content", "fit-content(20%) min-content max-content"),
            ("repeat( 2 , [x] 10px [y] )", "repeat(2, [x] 10px [y])"),
            (
                "10px repeat(auto-fill, minmax(100px, 1fr)) [z]",
                "10px repeat(auto-fill, minmax(100px, 1fr)) [z]",
            ),
            ("minmax(1fr, 10px)", ""),
            ("-10px", ""),
            ("-1fr", ""),
            ("repeat(0, 10px)", ""),
            ("repeat(2, none)", ""),
            ("repeat(auto-fill, auto)", ""),
            ("repeat(auto-fill, 10px) repeat(auto-fit, 10px)", ""),
            ("repeat(auto-fit, 10px) 1fr", ""),
            ("repeat(2, repeat(2, 10px))", ""),
            ("[a]", ""),
            ("[span] 10px", ""),
            ("[auto] 10px", ""),
            ("10px,", ""),
        ] {
            let want = (!want.is_empty()).then(|| vec![format!("grid-template-columns: {want}")]);
            assert_eq!(set("grid-template-columns", v), want, "{v}");
        }
    }

    #[test]
    fn areas_are_rectangles() {
        let areas = |v| set("grid-template-areas", v);
        assert_eq!(areas("'a  a .' 'b b ...'").unwrap(), [r#"grid-template-areas: "a a ." "b b .""#]);
        for bad in ["'a a' 'a'", "'a b a'", "'a b' 'b a'", "''", "'a !'", "'a' none"] {
            assert_eq!(areas(bad), None, "{bad}");
        }
    }

    #[test]
    fn lines_and_their_shorthands() {
        let line = |v| set("grid-row-start", v).map(|v| v.concat());
        for (v, want) in [
            ("auto", "auto"),
            ("2 a", "2 a"),
            ("a 2", "2 a"),
            ("a span", "span a"),
            ("3 span", "span 3"),
            ("a 1 span", "span a"),
        ] {
            assert_eq!(line(v), Some(format!("grid-row-start: {want}")), "{v}");
        }
        for bad in ["0", "span 0", "span -1", "span", "1.5", "auto 1", "span auto", "a b", "1 2", "a span 2"]
        {
            assert_eq!(line(bad), None, "{bad}");
        }
        let area = set("grid-area", "a / 2").unwrap();
        assert_eq!(
            area,
            ["grid-row-start: a", "grid-column-start: 2", "grid-row-end: a", "grid-column-end: auto"]
        );
        assert!(set("grid-area", "1 / 2 / 3 / 4 / 5").is_none());
    }

    /// What the shorthands set comes back as them.
    #[test]
    fn shorthands_come_back() {
        for (name, v) in [
            ("grid-area", "a"),
            ("grid-area", "1 / 2 / 3"),
            ("grid-row", "1 / span 2"),
            ("grid-column", "x"),
            ("grid-template", "none"),
            ("grid-template", "10px 1fr / auto"),
            ("grid-template", r#"[top] "a b" 20px [mid] "c c" [end] / 1fr 2fr"#),
            ("grid", "none"),
            ("grid", "10px / 20px"),
            ("grid", "auto-flow dense 10px / 1fr 1fr"),
            ("grid", "50px / auto-flow"),
        ] {
            let longhands = specified(name, &values(v)).unwrap_or_else(|| panic!("{name}: {v}"));
            assert_eq!(shorthand(name, &longhands), v, "{name}");
        }
    }

    /// Whatever is thrown at them, the parsers answer, and take back what they made of it.
    #[test]
    fn any_tokens_are_fine() {
        const TOKENS: [&str; 44] = [
            "auto",
            "none",
            "a",
            "span",
            "1",
            "-1",
            "0",
            "2.5",
            "99999999999999999999",
            "10px",
            "-3px",
            "20%",
            "1fr",
            "0.1fr",
            "1e38fr",
            "[",
            "]",
            "[a]",
            "[]",
            "/",
            ",",
            "(",
            ")",
            "\"a b\"",
            "\"a a\"",
            "\". .\"",
            "''",
            "minmax(",
            "repeat(",
            "fit-content(",
            "auto-fill",
            "auto-fit",
            "auto-flow",
            "dense",
            "row",
            "column",
            "min-content",
            "calc(1px + 2%)",
            "calc(1 / 0)",
            "calc(3)",
            "subgrid",
            "safe",
            "center",
            "last baseline",
        ];
        const NAMES: [&str; 14] = [
            "grid",
            "grid-area",
            "grid-auto-columns",
            "grid-auto-flow",
            "grid-column",
            "grid-row-end",
            "grid-template",
            "grid-template-areas",
            "grid-template-rows",
            "gap",
            "place-items",
            "place-content",
            "justify-self",
            "align-content",
        ];
        let mut seed = 0x6d2b_79f5u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as usize % n
        };
        let mut good = 0;
        for _ in 0..60_000 {
            let text: Vec<&str> = (0..1 + next(7)).map(|_| TOKENS[next(TOKENS.len())]).collect();
            let (name, text) = (NAMES[next(NAMES.len())], text.join(" "));
            let Some(set) = crate::checked::specified(name, &values(&text)) else { continue };
            good += 1;
            for (n, v) in &set {
                let again = crate::checked::specified(n, &values(v));
                assert_eq!(again, Some(vec![(*n, v.clone())]), "{name}: {text}");
            }
            let get = |n: &str| set.iter().find(|(m, _)| *m == n).map(|(_, v)| v.clone());
            let short = crate::checked::shorthand(name, &get);
            if !short.is_empty() {
                assert_eq!(
                    crate::checked::specified(name, &values(&short)),
                    Some(set.clone()),
                    "{name}: {text}"
                );
            }
        }
        assert!(good > 1000, "{good}");
    }
}
