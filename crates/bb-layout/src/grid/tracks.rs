//! How wide columns and how high rows are (CSS Grid Layout 2 §12.3 – §12.8).

use bb_style::grid::{Breadth, TrackSize};
use bb_style::LP;

/// What may be the least a track is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Min {
    Fixed(f32),
    MinContent,
    MaxContent,
    Auto,
}

/// And the most.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Max {
    Fixed(f32),
    MinContent,
    MaxContent,
    Auto,
    FitContent(f32),
    Flex(f32),
}

#[derive(Debug, Clone)]
pub struct Track {
    pub min: Min,
    pub max: Max,
    /// The size it has so far, and how far that may grow.
    pub base: f32,
    pub limit: f32,
    /// It was made by `auto-fit` and nothing is in it: it isn't there, nor is a gap at it.
    pub collapsed: bool,
    /// See step 3.5 of `intrinsic`.
    growable: bool,
}

impl Track {
    /// With percentages of `size`; they are `auto` as long as that isn't known.
    pub fn new(of: &TrackSize<LP>, size: Option<f32>) -> Track {
        let known = |l: &LP| match size {
            None if l.has_percent() => None,
            size => Some(l.resolve(size.unwrap_or(0.0)).max(0.0)),
        };
        let min = |b: &Breadth<LP>| match b {
            Breadth::Length(l) => known(l).map_or(Min::Auto, Min::Fixed),
            Breadth::MinContent => Min::MinContent,
            Breadth::MaxContent => Min::MaxContent,
            Breadth::Auto | Breadth::Flex(_) => Min::Auto,
        };
        let max = |b: &Breadth<LP>| match b {
            Breadth::Length(l) => known(l).map_or(Max::Auto, Max::Fixed),
            Breadth::MinContent => Max::MinContent,
            Breadth::MaxContent => Max::MaxContent,
            Breadth::Auto => Max::Auto,
            // (So that sums of them, and of what they come to, are numbers.)
            Breadth::Flex(f) => Max::Flex(f.clamp(0.0, 1e6)),
        };
        let (min, max) = match of {
            TrackSize::One(b) => (min(b), max(b)),
            TrackSize::MinMax(a, b) => (min(a), max(b)),
            TrackSize::FitContent(l) => (Min::Auto, known(l).map_or(Max::MaxContent, Max::FitContent)),
        };
        Track { min, max, base: 0.0, limit: f32::INFINITY, collapsed: false, growable: false }
    }

    /// One that `auto-fit` leaves out.
    pub fn nothing() -> Track {
        Track {
            min: Min::Fixed(0.0),
            max: Max::Fixed(0.0),
            base: 0.0,
            limit: 0.0,
            collapsed: true,
            growable: false,
        }
    }

    pub fn flex(&self) -> Option<f32> {
        match self.max {
            Max::Flex(f) => Some(f),
            _ => None,
        }
    }

    /// Its size, if its contents don't matter for it.
    pub fn fixed(&self) -> Option<f32> {
        match (self.min, self.max) {
            (Min::Fixed(a), Max::Fixed(b)) if b <= a || self.collapsed => Some(a),
            _ => None,
        }
    }

    /// How far its base size may grow for its items.
    fn cap(&self) -> f32 {
        match self.max {
            Max::FitContent(l) => self.limit.min(l.max(self.base)),
            _ => self.limit,
        }
    }
}

/// What tracks are sized for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Space {
    Definite(f32),
    /// As much as there is, in the block axis.
    Indefinite,
    MinContent,
    MaxContent,
}

/// An item: the tracks it spans, as indexes.
#[derive(Debug, Clone, Copy)]
pub struct Spanned {
    pub from: usize,
    pub to: usize,
}

/// How much room items need along the axis, with their margins (§12.5).
pub trait Contributions {
    fn min_content(&mut self, item: usize) -> f32;
    fn max_content(&mut self, item: usize) -> f32;
    /// The "minimum contribution"; `tracks` are those that the item spans.
    fn minimum(&mut self, item: usize, tracks: &[Track], gaps: f32) -> f32;
}

/// The gaps between tracks: how many there are before each.
pub fn gaps_before(tracks: &[Track]) -> Vec<bool> {
    let mut any = false;
    tracks
        .iter()
        .map(|t| {
            let gap = any && !t.collapsed;
            any |= !t.collapsed;
            gap
        })
        .collect()
}

pub struct Sizing<'a> {
    pub tracks: &'a mut [Track],
    pub items: &'a [Spanned],
    pub gap: f32,
    pub space: Space,
    /// The least and the most that the container may be, as far as that is known.
    pub limits: (Option<f32>, Option<f32>),
    /// `auto` tracks take what is left over.
    pub stretch: bool,
}

/// The sizes that `distribute` changes.
#[derive(Clone, Copy, PartialEq)]
enum Of {
    Base,
    Limit,
}

impl Sizing<'_> {
    fn gaps(&self) -> f32 {
        gaps_before(self.tracks).iter().filter(|g| **g).count() as f32 * self.gap
    }

    fn gaps_in(&self, s: Spanned) -> f32 {
        let there = self.tracks[s.from..s.to].iter().filter(|t| !t.collapsed).count();
        there.saturating_sub(1) as f32 * self.gap
    }

    fn total(&self) -> f32 {
        self.tracks.iter().map(|t| t.base).sum::<f32>() + self.gaps()
    }

    /// §12.3 "Track Sizing Algorithm".
    pub fn run(&mut self, c: &mut dyn Contributions) {
        // §12.4 "Initialize Track Sizes".
        for t in self.tracks.iter_mut() {
            t.base = if let Min::Fixed(v) = t.min { v } else { 0.0 };
            t.limit = match t.max {
                Max::Fixed(v) => v.max(t.base),
                _ => f32::INFINITY,
            };
            t.growable = false;
        }
        self.intrinsic(c);
        self.maximize();
        self.flex(c);
        self.stretch();
    }

    /// §12.5 "Resolve Intrinsic Track Sizes".
    fn intrinsic(&mut self, c: &mut dyn Contributions) {
        let flexible = |t: &[Track], s: &Spanned| t[s.from..s.to].iter().any(|t| t.flex().is_some());
        let needs = |t: &[Track], s: &Spanned| {
            t[s.from..s.to]
                .iter()
                .any(|t| !matches!((t.min, t.max), (Min::Fixed(_), Max::Fixed(_) | Max::Flex(_))))
        };
        let mut order: Vec<usize> =
            (0..self.items.len()).filter(|&i| needs(self.tracks, &self.items[i])).collect();
        order.sort_by_key(|&i| self.items[i].to - self.items[i].from);
        let (mut flexed, plain): (Vec<_>, Vec<_>) =
            order.into_iter().partition(|&i| flexible(self.tracks, &self.items[i]));
        // An item in a single track (step 2) needs all of that: it is the simplest case of the steps
        // for those that span several, if each is as big as they come.
        for group in plain
            .chunk_by(|&a, &b| self.items[a].to - self.items[a].from == self.items[b].to - self.items[b].from)
        {
            self.accommodate(group, false, c);
        }
        flexed.sort_unstable();
        if !flexed.is_empty() {
            self.accommodate(&flexed, true, c);
        }
        for t in self.tracks.iter_mut() {
            if t.limit.is_infinite() {
                t.limit = t.base;
            }
        }
    }

    /// Steps 3 and 4 there: "Increase sizes to accommodate spanning items crossing content-sized
    /// tracks" (or, with `flexed`, flexible ones, which are the only ones that change).
    fn accommodate(&mut self, items: &[usize], flexed: bool, c: &mut dyn Contributions) {
        let on = move |t: &Track| t.flex().is_some() == flexed || !flexed;
        let single = !flexed && items.iter().all(|&i| self.items[i].to - self.items[i].from == 1);
        // A "limited" contribution is no more than the tracks can be, but the minimum one at least.
        let limited = |this: &Self, i: usize, v: f32, least: f32| {
            let s = this.items[i];
            let most = this.tracks[s.from..s.to]
                .iter()
                .map(|t| match t.max {
                    Max::Fixed(v) | Max::FitContent(v) => Some(v),
                    _ => None,
                })
                .sum::<Option<f32>>()
                .map(|v| v + this.gaps_in(s));
            v.min(most.unwrap_or(f32::INFINITY)).max(least)
        };
        let minimum = |this: &Self, i: usize, c: &mut dyn Contributions| {
            let s = this.items[i];
            c.minimum(i, &this.tracks[s.from..s.to], this.gaps_in(s))
        };
        // 1. For intrinsic minimums.
        let needs: Vec<f32> = items
            .iter()
            .map(|&i| {
                let least = minimum(self, i, c);
                match self.space {
                    // (A single track needs no steps to grow in: it has the last of them at once.)
                    Space::MaxContent if single && self.tracks[self.items[i].from].min == Min::Auto => {
                        let v = c.max_content(i);
                        limited(self, i, v, least)
                    }
                    Space::MinContent | Space::MaxContent => {
                        let v = c.min_content(i);
                        limited(self, i, v, least)
                    }
                    _ => least,
                }
            })
            .collect();
        self.distribute(
            Of::Base,
            items,
            &needs,
            &|t| on(t) && !matches!(t.min, Min::Fixed(_)),
            &intrinsic_max,
        );
        // 2. For content-based minimums.
        let wants = |t: &Track| on(t) && matches!(t.min, Min::MinContent | Min::MaxContent);
        if self.any(items, &wants) {
            let needs: Vec<f32> = items.iter().map(|&i| c.min_content(i)).collect();
            self.distribute(Of::Base, items, &needs, &wants, &intrinsic_max);
        }
        // 3. For max-content minimums.
        if self.space == Space::MaxContent {
            let wants = |t: &Track| on(t) && matches!(t.min, Min::Auto | Min::MaxContent);
            if self.any(items, &wants) {
                let needs: Vec<f32> = items
                    .iter()
                    .map(|&i| {
                        let (v, least) = (c.max_content(i), minimum(self, i, c));
                        limited(self, i, v, least)
                    })
                    .collect();
                self.distribute(Of::Base, items, &needs, &wants, &max_content_max);
            }
        }
        let wants = |t: &Track| on(t) && t.min == Min::MaxContent;
        if self.any(items, &wants) {
            let needs: Vec<f32> = items.iter().map(|&i| c.max_content(i)).collect();
            self.distribute(Of::Base, items, &needs, &wants, &max_content_max);
        }
        // 4.
        for t in self.tracks.iter_mut() {
            t.limit = t.limit.max(t.base);
        }
        if flexed {
            return;
        }
        // 5. For intrinsic maximums.
        let wants = |t: &Track| intrinsic_max(t);
        if self.any(items, &wants) {
            let needs: Vec<f32> = items.iter().map(|&i| c.min_content(i)).collect();
            let before: Vec<bool> = self.tracks.iter().map(|t| t.limit.is_infinite()).collect();
            self.distribute(Of::Limit, items, &needs, &wants, &wants);
            for (t, infinite) in self.tracks.iter_mut().zip(before) {
                t.growable = infinite && t.limit.is_finite();
            }
        }
        // 6. For max-content maximums.
        let wants = |t: &Track| max_content_max(t);
        if self.any(items, &wants) {
            let needs: Vec<f32> = items.iter().map(|&i| c.max_content(i)).collect();
            self.distribute(Of::Limit, items, &needs, &wants, &wants);
        }
        for t in self.tracks.iter_mut() {
            t.growable = false;
        }
    }

    fn any(&self, items: &[usize], wants: &dyn Fn(&Track) -> bool) -> bool {
        items.iter().any(|&i| self.tracks[self.items[i].from..self.items[i].to].iter().any(wants))
    }

    /// §12.5.1 "Distributing Extra Space Across Spanned Tracks": those that `affected` is true for,
    /// and beyond their limits those of them that `beyond` is true for.
    fn distribute(
        &mut self,
        of: Of,
        items: &[usize],
        needs: &[f32],
        affected: &dyn Fn(&Track) -> bool,
        beyond: &dyn Fn(&Track) -> bool,
    ) {
        let size = |t: &Track| match of {
            Of::Limit if t.limit.is_finite() => t.limit,
            _ => t.base,
        };
        let mut plan = rustc_hash::FxHashMap::<usize, f32>::default();
        for (&i, &need) in items.iter().zip(needs) {
            let s = self.items[i];
            let tracks = &self.tracks[s.from..s.to];
            let which: Vec<usize> = (0..tracks.len()).filter(|&k| affected(&tracks[k])).collect();
            if which.is_empty() {
                continue;
            }
            let mut left = need - tracks.iter().map(size).sum::<f32>() - self.gaps_in(s);
            if left <= 0.0 {
                continue;
            }
            let mut more = vec![0.0f32; tracks.len()];
            let cap = |t: &Track| match of {
                Of::Base => t.cap(),
                Of::Limit if t.limit.is_infinite() || t.growable => match t.max {
                    Max::FitContent(l) => l.max(size(t)),
                    _ => f32::INFINITY,
                },
                Of::Limit => t.limit,
            };
            let share = |k: usize| tracks[k].flex();
            grow(&mut left, &mut more, &which, &share, &|k| cap(&tracks[k]) - size(&tracks[k]));
            if left > 0.0 && of == Of::Base {
                let others: Vec<usize> =
                    (0..tracks.len()).filter(|&k| !affected(&tracks[k]) && !tracks[k].collapsed).collect();
                grow(&mut left, &mut more, &others, &|_| None, &|k| cap(&tracks[k]) - size(&tracks[k]));
            }
            if left > 0.0 {
                let over: Vec<usize> = which.iter().copied().filter(|&k| beyond(&tracks[k])).collect();
                // (`fit-content()` is like a fixed size once it is reached.)
                let room = |k: usize| match tracks[k].max {
                    Max::FitContent(l) => l - size(&tracks[k]),
                    _ => f32::INFINITY,
                };
                grow(&mut left, &mut more, &over, &share, &room);
                if of == Of::Base {
                    grow(&mut left, &mut more, &which, &share, &|_| f32::INFINITY);
                }
            }
            for (k, m) in more.into_iter().enumerate().filter(|(_, m)| *m > 0.0) {
                let p = plan.entry(s.from + k).or_default();
                *p = p.max(m);
            }
        }
        for (k, m) in plan {
            let t = &mut self.tracks[k];
            match of {
                Of::Base => t.base += m,
                Of::Limit => t.limit = size(t) + m,
            }
        }
        if of == Of::Limit {
            // What needs no more than it has is limited to that.
            for &i in items {
                for t in &mut self.tracks[self.items[i].from..self.items[i].to] {
                    if affected(t) && t.limit.is_infinite() {
                        t.limit = t.base;
                    }
                }
            }
        }
    }

    /// §12.6 "Maximize Tracks".
    fn maximize(&mut self) {
        let free = match self.space {
            Space::Definite(v) => v - self.total(),
            Space::MinContent => return,
            Space::Indefinite | Space::MaxContent => {
                let sizes: Vec<f32> = self.tracks.iter().map(|t| t.base).collect();
                for t in self.tracks.iter_mut() {
                    t.base = t.limit;
                }
                match self.limits.1 {
                    Some(most) if self.total() > most => {
                        for (t, v) in self.tracks.iter_mut().zip(sizes) {
                            t.base = v;
                        }
                        most - self.total()
                    }
                    _ => return,
                }
            }
        };
        self.grow_all(free, &|_| true, &|t| t.limit - t.base);
    }

    fn grow_all(&mut self, free: f32, which: &dyn Fn(&Track) -> bool, room: &dyn Fn(&Track) -> f32) {
        if free <= 0.0 {
            return;
        }
        let of: Vec<usize> =
            (0..self.tracks.len()).filter(|&k| which(&self.tracks[k]) && !self.tracks[k].collapsed).collect();
        let (mut left, mut more) = (free, vec![0.0; self.tracks.len()]);
        grow(&mut left, &mut more, &of, &|_| None, &|k| room(&self.tracks[k]));
        for (t, m) in self.tracks.iter_mut().zip(more) {
            t.base += m;
        }
    }

    /// §12.7 "Expand Flexible Tracks".
    fn flex(&mut self, c: &mut dyn Contributions) {
        if !self.tracks.iter().any(|t| t.flex().is_some()) {
            return;
        }
        let all = Spanned { from: 0, to: self.tracks.len() };
        let fraction = match self.space {
            Space::MinContent => return,
            Space::Definite(v) if v <= self.total() => return,
            Space::Definite(v) => self.fraction(all, v - self.gaps()),
            _ => {
                let own = self.tracks.iter().filter_map(|t| Some(t.base / t.flex()?.max(1.0)));
                let mut fr = own.fold(0.0, f32::max);
                for (i, &s) in self.items.iter().enumerate() {
                    if self.tracks[s.from..s.to].iter().any(|t| t.flex().is_some()) {
                        fr = fr.max(self.fraction(s, c.max_content(i) - self.gaps_in(s)));
                    }
                }
                let total = self.gaps()
                    + self
                        .tracks
                        .iter()
                        .map(|t| t.flex().map_or(t.base, |f| t.base.max(f * fr)))
                        .sum::<f32>();
                match self.limits {
                    (Some(least), _) if total < least => self.fraction(all, least - self.gaps()),
                    (_, Some(most)) if total > most => self.fraction(all, most - self.gaps()),
                    _ => fr,
                }
            }
        };
        for t in self.tracks.iter_mut() {
            if let Some(f) = t.flex() {
                t.base = t.base.max(f * fraction);
            }
        }
    }

    /// §12.7.1 "Find the Size of an 'fr'", for tracks that are to fill `space`.
    fn fraction(&self, s: Spanned, space: f32) -> f32 {
        let tracks = &self.tracks[s.from..s.to];
        let mut inflexible = vec![false; tracks.len()];
        loop {
            let (mut left, mut sum) = (space, 0.0);
            for (t, still) in tracks.iter().zip(&inflexible) {
                match t.flex() {
                    Some(f) if !still => sum += f,
                    _ => left -= t.base,
                }
            }
            let fr = left / sum.max(1.0);
            let mut again = false;
            for (t, still) in tracks.iter().zip(&mut inflexible) {
                if t.flex().is_some_and(|f| !*still && f * fr < t.base) {
                    (*still, again) = (true, true);
                }
            }
            if !again {
                return fr.max(0.0);
            }
        }
    }

    /// §12.8 "Stretch auto Tracks".
    fn stretch(&mut self) {
        if !self.stretch {
            return;
        }
        let space = match (self.space, self.limits.0) {
            (Space::Definite(v), _) => v,
            (_, Some(least)) => least,
            _ => return,
        };
        self.grow_all(space - self.total(), &|t| t.max == Max::Auto, &|_| f32::INFINITY);
    }
}

fn intrinsic_max(t: &Track) -> bool {
    !matches!(t.max, Max::Fixed(_) | Max::Flex(_))
}

fn max_content_max(t: &Track) -> bool {
    matches!(t.max, Max::MaxContent | Max::Auto | Max::FitContent(_))
}

/// Share `left` out equally among tracks (or as their `flex` factors are, if they have such), each
/// as far as it has `room`.
fn grow(
    left: &mut f32,
    more: &mut [f32],
    of: &[usize],
    flex: &dyn Fn(usize) -> Option<f32>,
    room: &dyn Fn(usize) -> f32,
) {
    let mut of = of.to_vec();
    while *left > 1e-4 && !of.is_empty() {
        let factors: f32 = of.iter().map(|&k| flex(k).unwrap_or(0.0)).sum();
        let weight = |k: usize| if factors > 0.0 { flex(k).unwrap_or(0.0) } else { 1.0 };
        let total: f32 = of.iter().map(|&k| weight(k)).sum();
        // As much as fits in all of them.
        let each = of
            .iter()
            .filter(|&&k| weight(k) > 0.0)
            .map(|&k| (room(k) - more[k]).max(0.0) / weight(k))
            .fold(*left / total, f32::min);
        for &k in &of {
            more[k] += each * weight(k);
        }
        *left -= each * total;
        let n = of.len();
        of.retain(|&k| room(k) - more[k] > 1e-4);
        if of.len() == n {
            break;
        }
    }
}
