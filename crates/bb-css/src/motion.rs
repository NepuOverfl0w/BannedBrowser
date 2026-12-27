//! The values of the properties that start animations and transitions: `animation-*` (CSS
//! Animations §3), `transition-*` (CSS Transitions §2) and their shorthands.

use crate::calc::parse_math_function;
use crate::cssom::{serialize_ident, serialize_string};
use crate::easing::{number, Easing};
use crate::shorthands::longhands;
use crate::{Cv, Token};

/// How a keyframe's value combines with the value under it (Web Animations §5.4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Composite {
    #[default]
    Replace,
    Add,
    Accumulate,
}

/// The computed values of `animation-*`: lists whose items go together by index, over again
/// where one is shorter than `names`.
#[derive(Debug, Clone, PartialEq)]
pub struct Animations {
    /// None is `none`.
    pub names: Vec<Option<String>>,
    /// The index of the root of the shadow tree (None: the document) whose rule set the names,
    /// where their `@keyframes` are looked up first (CSS Scoping §3.5 "tree-scoped names").
    pub scope: Option<u32>,
    /// In seconds; None is `auto`.
    pub durations: Vec<Option<f64>>,
    pub easings: Vec<Easing>,
    pub delays: Vec<f64>,
    pub iterations: Vec<f64>,
    /// These are the CSS keywords.
    pub directions: Vec<&'static str>,
    pub fills: Vec<&'static str>,
    pub play_states: Vec<&'static str>,
    pub compositions: Vec<Composite>,
}

impl Default for Animations {
    fn default() -> Self {
        Animations {
            names: vec![None],
            scope: None,
            durations: vec![None],
            easings: vec![EASE],
            delays: vec![0.0],
            iterations: vec![1.0],
            directions: vec!["normal"],
            fills: vec!["none"],
            play_states: vec!["running"],
            compositions: vec![Composite::Replace],
        }
    }
}

/// What a transition is for.
#[derive(Debug, Clone, PartialEq)]
pub enum TransitionProperty {
    None,
    All,
    Named(String),
}

/// The computed values of `transition-*`, as [`Animations`] has them.
#[derive(Debug, Clone, PartialEq)]
pub struct Transitions {
    pub properties: Vec<TransitionProperty>,
    /// In seconds.
    pub durations: Vec<f64>,
    pub easings: Vec<Easing>,
    pub delays: Vec<f64>,
    /// `transition-behavior: allow-discrete`.
    pub discrete: Vec<bool>,
}

impl Default for Transitions {
    fn default() -> Self {
        Transitions {
            properties: vec![TransitionProperty::All],
            durations: vec![0.0],
            easings: vec![EASE],
            delays: vec![0.0],
            discrete: vec![false],
        }
    }
}

const EASE: Easing = Easing::Cubic { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0, keyword: Some("ease") };

/// The item for index `i` of a list that repeats.
pub fn at<T: Clone>(list: &[T], i: usize) -> Option<T> {
    list.get(i % list.len().max(1)).cloned()
}

/// Property `name` without its legacy prefix, if it is one of these.
pub fn property(name: &str) -> Option<&str> {
    let name = name.strip_prefix("-webkit-").unwrap_or(name);
    (name.starts_with("animation") || name.starts_with("transition")).then_some(name)
}

/// The items of a comma-separated list, each from what is between two commas.
fn list<T>(v: &[Cv], one: impl Fn(&[&Cv]) -> Option<T>) -> Option<Vec<T>> {
    v.split(|c| c.is_comma())
        .map(|part| one(&part.iter().filter(|c| !c.is_ws()).collect::<Vec<_>>()))
        .collect()
}

/// The same for items of a single component value.
fn singles<T>(v: &[Cv], one: impl Fn(&Cv) -> Option<T>) -> Option<Vec<T>> {
    list(v, |part| match part {
        [c] => one(c),
        _ => None,
    })
}

/// A `<time>`, in seconds.
fn time(c: &Cv) -> Option<f64> {
    /// Times in a math function as numbers of seconds; None if there is another unit.
    fn seconds(cvs: &[Cv], times: &mut bool) -> Option<Vec<Cv>> {
        cvs.iter()
            .map(|c| {
                Some(match c {
                    Cv::Token(Token::Dimension { .. }) => {
                        *times = true;
                        let value = time(c)? as f32;
                        Cv::Token(Token::Number { value, int: false })
                    }
                    Cv::Function(f, args) => Cv::Function(f.clone(), seconds(args, times)?),
                    Cv::Block(b, inner) => Cv::Block(*b, seconds(inner, times)?),
                    c => c.clone(),
                })
            })
            .collect()
    }
    match c {
        Cv::Token(Token::Dimension { value, unit }) => {
            // (Token values are single precision: 0.1 is meant to be 0.1.)
            let v: f64 = value.to_string().parse().ok()?;
            match unit.to_ascii_lowercase().as_str() {
                "s" => Some(v),
                "ms" => Some(v / 1000.0),
                _ => None,
            }
        }
        Cv::Function(f, args) => {
            let mut times = false;
            let args = seconds(args, &mut times)?;
            let v = parse_math_function(f, &args)?.eval_number()?;
            times.then_some(v).and_then(|v| v.to_string().parse().ok())
        }
        _ => None,
    }
}

fn duration(c: &Cv) -> Option<f64> {
    time(c).filter(|t| *t >= 0.0)
}

fn duration_or_auto(c: &Cv) -> Option<Option<f64>> {
    if c.is_ident("auto") {
        Some(None)
    } else {
        duration(c).map(Some)
    }
}

fn iterations(c: &Cv) -> Option<f64> {
    if c.is_ident("infinite") {
        return Some(f64::INFINITY);
    }
    number(&[c]).filter(|n| *n >= 0.0)
}

fn word(c: &Cv, words: &[&'static str]) -> Option<&'static str> {
    words.iter().find(|w| c.is_ident(w)).copied()
}

fn direction(c: &Cv) -> Option<&'static str> {
    word(c, &["normal", "reverse", "alternate", "alternate-reverse"])
}

fn fill(c: &Cv) -> Option<&'static str> {
    word(c, &["none", "forwards", "backwards", "both"])
}

fn play_state(c: &Cv) -> Option<&'static str> {
    word(c, &["running", "paused"])
}

/// `animation-composition`'s keywords.
pub fn composition(c: &Cv) -> Option<Composite> {
    Some(match word(c, &["replace", "add", "accumulate"])? {
        "add" => Composite::Add,
        "accumulate" => Composite::Accumulate,
        _ => Composite::Replace,
    })
}

/// Not a `<custom-ident>`.
fn reserved(word: &str) -> bool {
    ["initial", "inherit", "unset", "revert", "revert-layer", "default"]
        .iter()
        .any(|w| w.eq_ignore_ascii_case(word))
}

/// `none | <keyframes-name>`.
fn name(c: &Cv) -> Option<Option<String>> {
    match c {
        Cv::Token(Token::Ident(n)) if n.eq_ignore_ascii_case("none") => Some(None),
        Cv::Token(Token::Ident(n)) if !reserved(n) => Some(Some(n.clone())),
        Cv::Token(Token::String(s)) if !s.is_empty() => Some(Some(s.clone())),
        _ => None,
    }
}

fn transition_property(c: &Cv) -> Option<TransitionProperty> {
    match c {
        Cv::Token(Token::Ident(n)) if n.eq_ignore_ascii_case("all") => Some(TransitionProperty::All),
        Cv::Token(Token::Ident(n)) if n.eq_ignore_ascii_case("none") => Some(TransitionProperty::None),
        Cv::Token(Token::Ident(n)) if !reserved(n) => Some(TransitionProperty::Named(n.clone())),
        _ => None,
    }
}

/// `none` stands alone.
fn properties_ok(list: &[TransitionProperty]) -> bool {
    list.len() == 1 || !list.contains(&TransitionProperty::None)
}

fn discrete(c: &Cv) -> Option<bool> {
    word(c, &["normal", "allow-discrete"]).map(|w| w != "normal")
}

/// Fill the first of `slots` that is empty and takes the component value.
macro_rules! first {
    ($c:ident: $($slot:ident = $parse:expr),+) => {
        $(if $slot.is_none() {
            if let Some(v) = $parse($c) {
                $slot = Some(v);
                continue;
            }
        })+
    };
}

/// Copy the fields of a property's name, or all.
macro_rules! copy {
    ($to:ident, $name:ident, $from:ident: $($property:literal => $($f:ident)+),+) => {
        match $name {
            $($property => { $($to.$f = $from.$f.clone();)+ })+
            _ => *$to = $from.clone(),
        }
    };
}

impl Animations {
    /// Take what declaration `name: v` sets, with a name from [`property`]; None if it is
    /// invalid.
    pub fn set(&mut self, name: &str, v: &[Cv]) -> Option<()> {
        match name {
            "animation-name" => self.names = singles(v, self::name)?,
            "animation-duration" => self.durations = singles(v, duration_or_auto)?,
            "animation-timing-function" => self.easings = singles(v, Easing::from_cv)?,
            "animation-delay" => self.delays = singles(v, time)?,
            "animation-iteration-count" => self.iterations = singles(v, iterations)?,
            "animation-direction" => self.directions = singles(v, direction)?,
            "animation-fill-mode" => self.fills = singles(v, fill)?,
            "animation-play-state" => self.play_states = singles(v, play_state)?,
            "animation-composition" => self.compositions = singles(v, composition)?,
            "animation" => {
                let one = |part: &[&Cv]| {
                    let (mut span, mut wait, mut easing, mut count) = (None, None, None, None);
                    let (mut way, mut fills, mut state, mut called) = (None, None, None, None);
                    for &c in part {
                        first!(c: span = duration_or_auto, wait = time, easing = Easing::from_cv,
                            count = iterations, way = direction, fills = fill, state = play_state,
                            called = self::name);
                        return None;
                    }
                    (!part.is_empty()).then_some((span, wait, easing, count, way, fills, state, called))
                };
                let all = list(v, one)?;
                self.durations = all.iter().map(|p| p.0.flatten()).collect();
                self.delays = all.iter().map(|p| p.1.unwrap_or(0.0)).collect();
                self.easings = all.iter().map(|p| p.2.clone().unwrap_or(EASE)).collect();
                self.iterations = all.iter().map(|p| p.3.unwrap_or(1.0)).collect();
                self.directions = all.iter().map(|p| p.4.unwrap_or("normal")).collect();
                self.fills = all.iter().map(|p| p.5.unwrap_or("none")).collect();
                self.play_states = all.iter().map(|p| p.6.unwrap_or("running")).collect();
                self.names = all.into_iter().map(|p| p.7.flatten()).collect();
            }
            _ => return None,
        }
        Some(())
    }

    /// Take what property `name` sets from `from`.
    pub fn copy(&mut self, name: &str, from: &Animations) {
        copy!(self, name, from: "animation-name" => names scope, "animation-duration" => durations,
            "animation-timing-function" => easings, "animation-delay" => delays,
            "animation-iteration-count" => iterations, "animation-direction" => directions,
            "animation-fill-mode" => fills, "animation-play-state" => play_states,
            "animation-composition" => compositions);
    }

    /// The computed values of all these properties, or `specified` ones, the shorthand's last.
    pub fn values(&self, specified: bool, put: &mut dyn FnMut(&'static str, String)) {
        // (`auto` computes to 0s but for timelines that depend on progress.)
        let duration = |d: &Option<f64>| match d {
            None if specified => "auto".to_string(),
            d => seconds(d.unwrap_or(0.0)),
        };
        put("animation-name", joined(&self.names, keyframes_name));
        put("animation-duration", joined(&self.durations, duration));
        put("animation-timing-function", joined(&self.easings, easing));
        put("animation-delay", joined(&self.delays, |d| seconds(*d)));
        put("animation-iteration-count", joined(&self.iterations, |n| count(*n)));
        put("animation-direction", joined(&self.directions, text));
        put("animation-fill-mode", joined(&self.fills, text));
        put("animation-play-state", joined(&self.play_states, text));
        put("animation-composition", joined(&self.compositions, composition_name));
        // The shorthands stand for lists as long as each other, and leave out initial values.
        let n = self.names.len();
        let same = [self.durations.len(), self.easings.len(), self.delays.len(), self.iterations.len()];
        let same_too = [self.directions.len(), self.fills.len(), self.play_states.len()];
        let whole =
            same.iter().chain(&same_too).all(|l| *l == n) && self.compositions == [Composite::Replace];
        let one = |i: usize| {
            let mut v: Vec<String> = Vec::new();
            let mut push = |differs: bool, text: String| v.extend(differs.then_some(text));
            // A name that is also one of the other values needs that before it.
            let named = self.names[i].clone().filter(|n| !quoted(n)).map(|n| Cv::Token(Token::Ident(n)));
            let clash = |parses: fn(&Cv) -> bool| named.as_ref().is_some_and(parses);
            push(self.durations[i].is_some() || self.delays[i] != 0.0, duration(&self.durations[i]));
            push(
                self.easings[i] != EASE || clash(|c| Easing::from_cv(c).is_some()),
                easing(&self.easings[i]),
            );
            push(self.delays[i] != 0.0, seconds(self.delays[i]));
            push(self.iterations[i] != 1.0 || clash(|c| iterations(c).is_some()), count(self.iterations[i]));
            push(
                self.directions[i] != "normal" || clash(|c| direction(c).is_some()),
                text(&self.directions[i]),
            );
            push(self.fills[i] != "none" || clash(|c| fill(c).is_some()), text(&self.fills[i]));
            push(
                self.play_states[i] != "running" || clash(|c| play_state(c).is_some()),
                text(&self.play_states[i]),
            );
            push(self.names[i].is_some(), keyframes_name(&self.names[i]));
            if v.is_empty() {
                "none".into()
            } else {
                v.join(" ")
            }
        };
        let indexes: Vec<usize> = (0..n).collect();
        put("animation", if whole { joined(&indexes, |i| one(*i)) } else { String::new() });
    }
}

impl Transitions {
    /// See [`Animations::set`].
    pub fn set(&mut self, name: &str, v: &[Cv]) -> Option<()> {
        match name {
            "transition-property" => {
                self.properties = singles(v, transition_property).filter(|l| properties_ok(l))?;
            }
            "transition-duration" => self.durations = singles(v, duration)?,
            "transition-timing-function" => self.easings = singles(v, Easing::from_cv)?,
            "transition-delay" => self.delays = singles(v, time)?,
            "transition-behavior" => self.discrete = singles(v, discrete)?,
            "transition" => {
                let one = |part: &[&Cv]| {
                    let (mut span, mut wait, mut easing) = (None, None, None);
                    let (mut allows, mut property) = (None, None);
                    for &c in part {
                        first!(c: span = duration, wait = time, easing = Easing::from_cv,
                            allows = discrete, property = transition_property);
                        return None;
                    }
                    (!part.is_empty()).then_some((span, wait, easing, allows, property))
                };
                let all = list(v, one)?;
                let properties = all.iter().map(|p| p.4.clone().unwrap_or(TransitionProperty::All));
                self.properties = Some(properties.collect()).filter(|l: &Vec<_>| properties_ok(l))?;
                self.durations = all.iter().map(|p| p.0.unwrap_or(0.0)).collect();
                self.delays = all.iter().map(|p| p.1.unwrap_or(0.0)).collect();
                self.easings = all.iter().map(|p| p.2.clone().unwrap_or(EASE)).collect();
                self.discrete = all.iter().map(|p| p.3.unwrap_or(false)).collect();
            }
            _ => return None,
        }
        Some(())
    }

    /// See [`Animations::copy`].
    pub fn copy(&mut self, name: &str, from: &Transitions) {
        copy!(self, name, from: "transition-property" => properties,
            "transition-duration" => durations, "transition-timing-function" => easings,
            "transition-delay" => delays, "transition-behavior" => discrete);
    }

    /// See [`Animations::values`].
    pub fn values(&self, put: &mut dyn FnMut(&'static str, String)) {
        put("transition-property", joined(&self.properties, property_name));
        put("transition-duration", joined(&self.durations, |d| seconds(*d)));
        put("transition-timing-function", joined(&self.easings, easing));
        put("transition-delay", joined(&self.delays, |d| seconds(*d)));
        put("transition-behavior", joined(&self.discrete, behavior));
        let n = self.properties.len();
        let whole = [self.durations.len(), self.easings.len(), self.delays.len(), self.discrete.len()]
            .iter()
            .all(|l| *l == n);
        let one = |i: usize| {
            let mut v: Vec<String> = Vec::new();
            let mut push = |differs: bool, text: String| v.extend(differs.then_some(text));
            push(self.properties[i] != TransitionProperty::All, property_name(&self.properties[i]));
            push(self.durations[i] != 0.0 || self.delays[i] != 0.0, seconds(self.durations[i]));
            push(self.easings[i] != EASE, easing(&self.easings[i]));
            push(self.delays[i] != 0.0, seconds(self.delays[i]));
            push(self.discrete[i], behavior(&self.discrete[i]));
            if v.is_empty() {
                "all".into()
            } else {
                v.join(" ")
            }
        };
        let indexes: Vec<usize> = (0..n).collect();
        put("transition", if whole { joined(&indexes, |i| one(*i)) } else { String::new() });
    }
}

fn seconds(v: f64) -> String {
    format!("{}s", (v * 1e6).round() / 1e6 + 0.0)
}

fn count(v: f64) -> String {
    if v.is_infinite() {
        "infinite".into()
    } else {
        format!("{}", (v * 1e6).round() / 1e6)
    }
}

/// Whether a name would be a keyword as an identifier.
fn quoted(name: &str) -> bool {
    reserved(name) || name.eq_ignore_ascii_case("none")
}

fn keyframes_name(n: &Option<String>) -> String {
    match n {
        None => "none".into(),
        Some(n) if quoted(n) => serialize_string(n),
        Some(n) => serialize_ident(n),
    }
}

fn composition_name(c: &Composite) -> String {
    match c {
        Composite::Replace => "replace",
        Composite::Add => "add",
        Composite::Accumulate => "accumulate",
    }
    .into()
}

fn property_name(p: &TransitionProperty) -> String {
    match p {
        TransitionProperty::None => "none".into(),
        TransitionProperty::All => "all".into(),
        TransitionProperty::Named(n) => serialize_ident(n),
    }
}

fn joined<T>(list: &[T], one: impl Fn(&T) -> String) -> String {
    list.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn text(w: &&str) -> String {
    w.to_string()
}

fn easing(e: &Easing) -> String {
    e.to_string()
}

fn behavior(d: &bool) -> String {
    if *d { "allow-discrete" } else { "normal" }.to_string()
}

/// The longhands that declaration `name: v` sets, with their specified values; None if it is
/// invalid. The name is one from [`property`].
pub fn specified(name: &str, v: &[Cv]) -> Option<Vec<(&'static str, String)>> {
    let animation = name.starts_with("animation");
    let more: &[&str] = if animation { &["animation-composition"] } else { &[] };
    let all = longhands(if animation { "animation" } else { "transition" }).iter().chain(more);
    let mut parts = v.iter().filter(|c| !c.is_ws());
    let wide = match (parts.next(), parts.next()) {
        (Some(Cv::Token(Token::Ident(w))), None) => WIDE.iter().find(|k| w.eq_ignore_ascii_case(k)),
        _ => None,
    };
    let sets = |n: &str| if longhands(name).is_empty() { n == name } else { longhands(name).contains(&n) };
    if let Some(w) = wide {
        return Some(all.filter(|n| sets(n)).map(|n| (*n, w.to_string())).collect());
    }
    let mut out = Vec::new();
    let mut put = |n: &'static str, value: String| {
        if sets(n) {
            // Times and numbers stay as they are.
            let raw = n == name && ["-duration", "-delay", "-count"].iter().any(|e| n.ends_with(e));
            out.push((n, if raw { crate::parser::serialize_cvs(v) } else { value }));
        }
    };
    if animation {
        let mut a = Animations::default();
        a.set(name, v)?;
        a.values(true, &mut put);
    } else {
        let mut t = Transitions::default();
        t.set(name, v)?;
        t.values(&mut put);
    }
    Some(out)
}

/// The value of shorthand `name` where its longhands have those that `get` returns, or "" if
/// it can't stand for them.
pub fn shorthand(name: &str, get: &dyn Fn(&str) -> Option<String>) -> String {
    let values: Option<Vec<(&str, String)>> = longhands(name).iter().map(|n| Some((*n, get(n)?))).collect();
    let Some(values) = values.filter(|v| !v.is_empty()) else { return String::new() };
    let wide = |v: &str| WIDE.contains(&v);
    if values.iter().any(|(_, v)| wide(v)) {
        let first = &values[0].1;
        return if values.iter().all(|(_, v)| v == first) { first.clone() } else { String::new() };
    }
    let mut out = String::new();
    let mut put = |n: &'static str, v: String| {
        if n == name {
            out = v;
        }
    };
    let (mut a, mut t) = (Animations::default(), Transitions::default());
    for (n, v) in &values {
        let v = crate::parser::parse_component_values(v);
        if a.set(n, &v).or_else(|| t.set(n, &v)).is_none() {
            return String::new();
        }
    }
    if name == "animation" {
        a.values(true, &mut put);
    } else {
        t.values(&mut put);
    }
    out
}

/// The CSS-wide keywords.
pub(crate) const WIDE: &[&str] = &["inherit", "initial", "unset", "revert", "revert-layer"];
