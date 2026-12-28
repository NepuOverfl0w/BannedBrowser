//! The properties that align boxes (CSS Box Alignment 3): `align-*`, `justify-*`, `place-*` and gaps.

use crate::shorthands::longhands;
use crate::Cv;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Auto,
    Normal,
    Stretch,
    Baseline,
    LastBaseline,
    Center,
    Start,
    End,
    SelfStart,
    SelfEnd,
    FlexStart,
    FlexEnd,
    Left,
    Right,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// The value of one of the longhands, but for gaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alignment {
    pub at: Align,
    /// `safe` (true) or `unsafe`, if given.
    pub safe: Option<bool>,
    /// `legacy`, in `justify-items`.
    pub legacy: bool,
}

impl Alignment {
    pub const NORMAL: Alignment = Alignment::of(Align::Normal);
    pub const AUTO: Alignment = Alignment::of(Align::Auto);

    pub const fn of(at: Align) -> Alignment {
        Alignment { at, safe: None, legacy: false }
    }
}

const LONGHANDS: [&str; 6] =
    ["align-content", "justify-content", "align-items", "justify-items", "align-self", "justify-self"];
const GAPS: [&str; 2] = ["row-gap", "column-gap"];
const SHORTHANDS: [&str; 4] = ["place-content", "place-items", "place-self", "gap"];

/// Property `name` (or the one it is an older name of), if it is one of these.
pub fn property(name: &str) -> Option<&'static str> {
    let name = match name {
        "grid-gap" => "gap",
        "grid-row-gap" => "row-gap",
        "grid-column-gap" => "column-gap",
        name => name,
    };
    LONGHANDS.into_iter().chain(GAPS).chain(SHORTHANDS).find(|p| *p == name)
}

fn items(v: &[Cv]) -> Vec<&Cv> {
    v.iter().filter(|c| !c.is_ws()).collect()
}

fn word<T: Copy>(c: &Cv, all: &[(&str, T)]) -> Option<T> {
    all.iter().find(|(w, _)| c.is_ident(w)).map(|x| x.1)
}

const SIDES: [(&str, Align); 2] = [("left", Align::Left), ("right", Align::Right)];

fn one(name: &str, v: &[&Cv]) -> Option<Alignment> {
    let content = name.ends_with("content");
    let justify = name.starts_with("justify");
    let position = |c: &Cv| {
        let all = [
            ("center", Align::Center),
            ("start", Align::Start),
            ("end", Align::End),
            ("flex-start", Align::FlexStart),
            ("flex-end", Align::FlexEnd),
        ];
        let own = [("self-start", Align::SelfStart), ("self-end", Align::SelfEnd)];
        word(c, &all)
            .or_else(|| word(c, &own).filter(|_| !content))
            .or_else(|| word(c, &SIDES).filter(|_| justify))
    };
    match v {
        [c] if c.is_ident("normal") => Some(Alignment::NORMAL),
        [c] if c.is_ident("stretch") => Some(Alignment::of(Align::Stretch)),
        [c] if c.is_ident("auto") && name.ends_with("self") => Some(Alignment::AUTO),
        [c] if c.is_ident("legacy") && name == "justify-items" => {
            Some(Alignment { legacy: true, ..Alignment::NORMAL })
        }
        [a, b] if name == "justify-items" && (a.is_ident("legacy") || b.is_ident("legacy")) => {
            let side = if a.is_ident("legacy") { b } else { a };
            let at = word(side, &SIDES).or_else(|| word(side, &[("center", Align::Center)]))?;
            Some(Alignment { legacy: true, ..Alignment::of(at) })
        }
        [.., c] if c.is_ident("baseline") && name != "justify-content" => {
            let at = match &v[..v.len() - 1] {
                [] => Align::Baseline,
                [which] => word(which, &[("first", Align::Baseline), ("last", Align::LastBaseline)])?,
                _ => return None,
            };
            Some(Alignment::of(at))
        }
        [c] => {
            let spread = [
                ("space-between", Align::SpaceBetween),
                ("space-around", Align::SpaceAround),
                ("space-evenly", Align::SpaceEvenly),
            ];
            position(c).or_else(|| word(c, &spread).filter(|_| content)).map(Alignment::of)
        }
        [how, c] => {
            let safe = word(how, &[("safe", true), ("unsafe", false)])?;
            Some(Alignment { safe: Some(safe), ..Alignment::of(position(c)?) })
        }
        _ => None,
    }
}

/// What declaration `name: v` sets, for a name from [`property`] that isn't of gaps; None if it is
/// invalid.
pub fn parse(name: &str, v: &[Cv]) -> Option<Vec<(&'static str, Alignment)>> {
    let v = items(v);
    let [align, justify] = longhands(name) else {
        let name = LONGHANDS.into_iter().find(|p| *p == name)?;
        return Some(vec![(name, one(name, &v)?)]);
    };
    if let Some(a) = one(align, &v) {
        // (There is no baseline to align content to along a line.)
        let b = match a.at {
            Align::Baseline | Align::LastBaseline if name == "place-content" => Alignment::of(Align::Start),
            _ => a,
        };
        return Some(vec![(*align, a), (*justify, b)]);
    }
    (1..v.len())
        .find_map(|at| Some(vec![(*align, one(align, &v[..at])?), (*justify, one(justify, &v[at..])?)]))
}

impl std::fmt::Display for Alignment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let at = match self.at {
            Align::Auto => "auto",
            Align::Normal => "normal",
            Align::Stretch => "stretch",
            Align::Baseline => "baseline",
            Align::LastBaseline => "last baseline",
            Align::Center => "center",
            Align::Start => "start",
            Align::End => "end",
            Align::SelfStart => "self-start",
            Align::SelfEnd => "self-end",
            Align::FlexStart => "flex-start",
            Align::FlexEnd => "flex-end",
            Align::Left => "left",
            Align::Right => "right",
            Align::SpaceBetween => "space-between",
            Align::SpaceAround => "space-around",
            Align::SpaceEvenly => "space-evenly",
        };
        match (self.legacy, self.safe) {
            (true, _) if self.at == Align::Normal => f.write_str("legacy"),
            (true, _) => write!(f, "legacy {at}"),
            (_, Some(true)) => write!(f, "safe {at}"),
            (_, Some(false)) => write!(f, "unsafe {at}"),
            _ => f.write_str(at),
        }
    }
}

/// `normal | <length-percentage [0,∞]>`.
fn gap(c: &Cv) -> Option<String> {
    use crate::transform::{length_percentage, text};
    if c.is_ident("normal") {
        return Some("normal".into());
    }
    length_percentage(c, &|l| Some(l.value))?;
    let text = text(c, "px");
    (!text.starts_with('-')).then_some(text)
}

/// The longhands that declaration `name: v` sets, with their specified values; None if it is
/// invalid. The name is one from [`property`].
pub fn specified(name: &str, v: &[Cv]) -> Option<Vec<(&'static str, String)>> {
    if !name.ends_with("gap") {
        return Some(parse(name, v)?.into_iter().map(|(n, a)| (n, a.to_string())).collect());
    }
    let all: Vec<String> = items(v).into_iter().map(gap).collect::<Option<_>>()?;
    match (all.as_slice(), GAPS.into_iter().find(|p| *p == name)) {
        ([one], Some(name)) => Some(vec![(name, one.clone())]),
        ([one], None) => Some(vec![("row-gap", one.clone()), ("column-gap", one.clone())]),
        ([row, column], None) => Some(vec![("row-gap", row.clone()), ("column-gap", column.clone())]),
        _ => None,
    }
}

/// The value of shorthand `name` for longhands with those values, or "" if there is none.
pub fn shorthand(name: &str, values: &[(&str, String)]) -> String {
    let [(_, a), (_, b)] = values else { return String::new() };
    let both = format!("{a} {b}");
    let short = specified(name, &crate::parser::parse_component_values(a));
    if short.is_some_and(|v| v.iter().zip(values).all(|(x, y)| x.1 == y.1)) {
        a.clone()
    } else {
        both
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_shorthands() {
        let set = |name: &str, v: &str| -> Option<Vec<String>> {
            let v = specified(name, &crate::parser::parse_component_values(v))?;
            Some(v.into_iter().map(|(n, v)| format!("{n}: {v}")).collect())
        };
        let same = |name: &str, v: &str| assert_eq!(set(name, v), Some(vec![format!("{name}: {v}")]));
        same("align-items", "last baseline");
        same("justify-content", "safe center");
        same("justify-items", "legacy right");
        same("align-self", "auto");
        assert_eq!(set("align-items", "first baseline").unwrap(), ["align-items: baseline"]);
        assert_eq!(set("place-items", "center").unwrap(), ["align-items: center", "justify-items: center"]);
        assert_eq!(
            set("place-content", "baseline").unwrap(),
            ["align-content: baseline", "justify-content: start"]
        );
        assert_eq!(set("gap", "1px 2%").unwrap(), ["row-gap: 1px", "column-gap: 2%"]);
        for (name, v) in [
            ("align-items", "auto"),
            ("align-items", "left"),
            ("align-self", "space-between"),
            ("justify-content", "baseline"),
            ("align-content", "safe stretch"),
            ("align-items", "center safe"),
            ("gap", "-1px"),
            ("gap", "1px 2px 3px"),
        ] {
            assert_eq!(set(name, v), None, "{name}: {v}");
        }
        let both = |a: &str, b: &str| {
            shorthand("place-self", &[("align-self", a.to_string()), ("justify-self", b.to_string())])
        };
        assert_eq!(both("end", "end"), "end");
        assert_eq!(both("end", "left"), "end left");
    }
}
