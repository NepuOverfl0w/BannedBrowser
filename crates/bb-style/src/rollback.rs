//! `revert`, `revert-layer` and `revert-rule` (CSS Cascade 5 §7.3.4 to §7.3.6), which take the value that
//! a property would have without some of its declarations.

use std::borrow::Cow;

use bb_css::shorthands::{is_in_all, longhands, physical, ALL};
use bb_css::Cv;
use rustc_hash::FxHashSet;

use crate::cascade::{Key, Matched};
use crate::computed::ComputedStyle;
use crate::layers::ATTACHED;
use crate::properties::{self, contains_var, copy_property, substitute_vars, Ctx};

/// Over everything in the cascade.
const TOP: Key = (u8::MAX, 0, 0, 0, 0);

/// What a keyword takes away of the cascade.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Back {
    Origin,
    Layer,
    Rule,
}

/// What the value `v` takes away, if it is one of these keywords.
pub(crate) fn back(v: &[Cv]) -> Option<Back> {
    let mut v = v.iter().filter(|c| !c.is_ws());
    let word = v.next().filter(|_| v.next().is_none())?;
    let all = [("revert", Back::Origin), ("revert-layer", Back::Layer), ("revert-rule", Back::Rule)];
    all.into_iter().find(|(k, _)| word.is_ident(k)).map(|x| x.1)
}

/// Whether the value `v` can turn out to be one of these keywords: `var()` can have one to fall back on.
pub(crate) fn may_go_back(v: &[Cv]) -> bool {
    let has = |c: &Cv| match c {
        Cv::Function(_, args) => contains_var(std::slice::from_ref(c)) && may_go_back(args),
        c => ["revert", "revert-layer", "revert-rule"].iter().any(|k| c.is_ident(k)),
    };
    v.iter().any(has)
}

/// The longhands that property `name` sets.
#[derive(Clone, Copy)]
pub(crate) enum Sets<'n> {
    One(&'n str),
    Many(&'static [&'static str]),
    All,
}

impl<'n> Sets<'n> {
    pub fn of(name: &'n str) -> Sets<'n> {
        if name == "all" {
            return Sets::All;
        }
        let name = bb_css::align::property(name)
            .or_else(|| bb_css::motion::property(name))
            .or_else(|| bb_css::transform::property(name))
            .unwrap_or(name);
        match longhands(name) {
            [] if name == "font-variant-caps" => Sets::One("font-variant"),
            [] => Sets::One(physical(name)),
            all => Sets::Many(all),
        }
    }

    pub fn names(&self) -> &[&'n str] {
        match self {
            Sets::One(name) => std::slice::from_ref(name),
            Sets::Many(all) => all,
            Sets::All => ALL,
        }
    }

    pub fn has(&self, name: &str) -> bool {
        match self {
            Sets::One(one) => *one == name,
            Sets::Many(all) => all.contains(&name),
            Sets::All => is_in_all(name),
        }
    }
}

/// A property whose declarations are gone through from the strongest down, without those that were taken
/// away.
pub(crate) struct Search<'n> {
    pub name: &'n str,
    /// Only what is under this in the cascade counts, and only so many of the weakest.
    below: Key,
    count: usize,
    /// Without these rules.
    without: FxHashSet<u32>,
    /// What animations do counts no more either.
    over_animations: bool,
}

impl<'n> Search<'n> {
    /// One of all that is under `below`.
    pub fn new(name: &'n str, below: Key) -> Search<'n> {
        Search { name, below, count: usize::MAX, without: FxHashSet::default(), over_animations: false }
    }

    /// One that goes on from declaration `m`, which is after `count` weaker ones and takes away `by`.
    pub fn from(name: &'n str, count: usize, m: &Matched, by: Back) -> Search<'n> {
        let mut search = Search { count, ..Search::new(name, TOP) };
        search.go_back(m, by);
        search
    }

    /// Whether `m`, after `at` weaker ones, counts.
    pub fn has(&self, at: usize, m: &Matched) -> bool {
        at < self.count && m.key < self.below && !self.without.contains(&m.rule())
    }

    /// Take away what `by` in declaration `m` does.
    pub fn go_back(&mut self, m: &Matched, by: Back) {
        let important = m.decl.important;
        match by {
            // All of a rule's declarations of one importance are next to each other.
            Back::Rule if !important => self.below = self.below.min(m.key),
            Back::Rule => {
                self.without.insert(m.rule());
            }
            // Important ones attached to the element only take away those attached to it, and what
            // animates it.
            Back::Layer if important && m.layer == ATTACHED => {
                self.without.insert(m.rule());
                self.over_animations = true;
            }
            Back::Layer => {
                self.below = self.below.min(m.layer_start());
                self.over_animations |= important;
            }
            Back::Origin => {
                self.below = self.below.min(m.origin_start());
                self.over_animations |= important;
            }
        }
    }
}

/// What applies to an element, the weakest first.
pub(crate) struct Cascade<'a> {
    pub matched: &'a [Matched<'a>],
    pub ctx: &'a Ctx<'a>,
}

impl Cascade<'_> {
    /// The value of `m` with its `var()`s replaced by what they are in `style`; None if that fails.
    pub fn value<'m>(m: &'m Matched, style: &ComputedStyle) -> Option<Cow<'m, [Cv]>> {
        if contains_var(&m.decl.value) {
            substitute_vars(&m.decl.value, style, 0).map(Cow::Owned)
        } else {
            Some(Cow::Borrowed(&m.decl.value))
        }
    }

    /// What declaration `m` takes away, if it does.
    pub fn back(m: &Matched, style: &ComputedStyle) -> Option<Back> {
        m.goes_back.then(|| Self::value(m, style).and_then(|v| back(&v))).flatten()
    }

    /// Set the property of each of `open` to what the strongest declaration that counts for it says.
    /// `unset` has what they are without any.
    pub fn settle(&self, style: &mut ComputedStyle, mut open: Vec<Search>, unset: &ComputedStyle) {
        for (at, m) in self.matched.iter().enumerate().rev() {
            if open.is_empty() {
                return;
            }
            if m.decl.name.starts_with("--") {
                continue;
            }
            let sets = Sets::of(&m.decl.name);
            let for_it = |s: &Search| sets.has(s.name) && s.has(at, m);
            if !open.iter().any(for_it) {
                continue;
            }
            let with = match Self::value(m, style) {
                // Invalid at computed-value time: as `unset`.
                None => unset.clone(),
                Some(v) => {
                    if let Some(by) = back(&v).filter(|_| m.goes_back) {
                        open.iter_mut().filter(|s| for_it(s)).for_each(|s| s.go_back(m, by));
                        continue;
                    }
                    let mut with = style.clone();
                    if apply(&mut with, m, &v, self.ctx, unset) {
                        with
                    } else if contains_var(&m.decl.value) {
                        unset.clone()
                    } else {
                        continue;
                    }
                }
            };
            open.retain(|s| {
                let found = for_it(s);
                if found {
                    copy_property(s.name, style, &with);
                }
                !found
            });
        }
        open.iter().for_each(|s| copy_property(s.name, style, unset));
    }

    /// Whether what counts for property `name` is over what animates it: an important declaration, or
    /// what one says to take instead.
    pub fn is_over_animations(&self, name: &str, style: &ComputedStyle) -> bool {
        let mut search = Search::new(name, TOP);
        for (at, m) in self.matched.iter().enumerate().rev() {
            if search.over_animations || !m.decl.important {
                break;
            }
            if !Sets::of(&m.decl.name).has(name) || !search.has(at, m) {
                continue;
            }
            match Self::back(m, style) {
                Some(by) => search.go_back(m, by),
                None => return true,
            }
        }
        search.over_animations
    }

    /// The value of custom property `name` without what declaration `at` takes away by `by`; None if no
    /// declaration is left for it.
    pub fn custom(&self, at: usize, by: Back, style: &ComputedStyle) -> Option<Cow<'_, [Cv]>> {
        let name = &self.matched[at].decl.name;
        let mut search = Search::from(name, at, &self.matched[at], by);
        for (at, m) in self.matched[..at].iter().enumerate().rev() {
            if m.decl.name != *name || !search.has(at, m) {
                continue;
            }
            match Self::back(m, style) {
                Some(by) => search.go_back(m, by),
                None => return Self::value(m, style),
            }
        }
        None
    }
}

/// Apply `value` to `style` as declaration `m` does. False if it isn't valid.
pub(crate) fn apply(
    style: &mut ComputedStyle,
    m: &Matched,
    value: &[Cv],
    ctx: &Ctx,
    unset: &ComputedStyle,
) -> bool {
    if m.decl.name == "all" {
        return apply_all(style, value, ctx, unset, &|_| true, true);
    }
    let valid = properties::apply(style, &m.decl.name, value, ctx);
    m.name_animations(style);
    valid
}

/// Take out the searches for what a declaration of `sets` sets.
pub(crate) fn close(open: &mut Vec<Search>, sets: Sets) {
    open.retain(|s| !sets.has(s.name));
}

/// Set properties as an `all` declaration of `value` does (CSS Cascade 5 §3.2): those of the early ones
/// that `early` picks, and with `rest` all others. False if that isn't a CSS-wide keyword, which is all
/// that it takes.
pub(crate) fn apply_all(
    style: &mut ComputedStyle,
    value: &[Cv],
    ctx: &Ctx,
    unset: &ComputedStyle,
    early: &dyn Fn(&str) -> bool,
    rest: bool,
) -> bool {
    let mut words = value.iter().filter(|c| !c.is_ws());
    let Some(word) = words.next().filter(|_| words.next().is_none()) else { return false };
    let initial;
    let from = if word.is_ident("initial") {
        initial = ComputedStyle::initial();
        &initial
    } else if word.is_ident("inherit") {
        ctx.parent
    } else if word.is_ident("unset") {
        unset
    } else {
        return false;
    };
    if rest {
        // All of them at once, but for those that this isn't about.
        let old = style.clone();
        *style = ComputedStyle {
            color: old.color,
            font_family: old.font_family,
            font_size: old.font_size,
            color_scheme_dark: old.color_scheme_dark,
            color_scheme_allows_dark: old.color_scheme_allows_dark,
            direction_rtl: old.direction_rtl,
            custom: old.custom,
            quotes_depth: old.quotes_depth,
            unanimated_display: old.unanimated_display,
            has_important: old.has_important,
            in_flex: old.in_flex,
            native_radius: old.native_radius,
            ..from.clone()
        };
    }
    let names = ALL.iter().take_while(|n| properties::is_early(n));
    names.filter(|n| early(n)).for_each(|n| copy_property(n, style, from));
    true
}
