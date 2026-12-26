//! The timing of animation effects (Web Animations §4.5 to §4.10): from an effect's local time
//! to its phase, its iteration and how far along it is.

use bb_css::easing::Easing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    None,
    Forwards,
    Backwards,
    Both,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

macro_rules! words {
    ($t:ident: $($v:ident = $w:literal),+) => {
        impl $t {
            pub fn name(self) -> &'static str {
                match self { $($t::$v => $w),+ }
            }
            pub fn parse(s: &str) -> Option<$t> {
                match s { $($w => Some($t::$v),)+ _ => None }
            }
        }
    };
}
words!(Fill: None = "none", Forwards = "forwards", Backwards = "backwards", Both = "both", Auto = "auto");
words!(
    Direction: Normal = "normal",
    Reverse = "reverse",
    Alternate = "alternate",
    AlternateReverse = "alternate-reverse"
);

/// The timing properties of an effect; times in milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Timing {
    pub delay: f64,
    pub end_delay: f64,
    pub fill: Fill,
    pub iteration_start: f64,
    pub iterations: f64,
    /// The iteration duration; None is "auto", which is 0.
    pub duration: Option<f64>,
    pub direction: Direction,
    pub easing: Easing,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            delay: 0.0,
            end_delay: 0.0,
            fill: Fill::Auto,
            iteration_start: 0.0,
            iterations: 1.0,
            duration: None,
            direction: Direction::Normal,
            easing: Easing::Linear,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Before,
    Active,
    After,
}

/// Where an effect is at a time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moment {
    pub phase: Phase,
    /// The transformed progress, if the effect is in effect.
    pub progress: Option<f64>,
    pub iteration: Option<f64>,
    /// Easing functions' "before flag".
    pub before: bool,
}

impl Timing {
    /// §4.8.2 "active duration".
    pub fn active_duration(&self) -> f64 {
        let d = self.duration.unwrap_or(0.0);
        if d == 0.0 || self.iterations == 0.0 {
            0.0
        } else {
            d * self.iterations
        }
    }

    /// §4.5.7 the "effect end".
    pub fn end(&self) -> f64 {
        (self.delay + self.active_duration() + self.end_delay).max(0.0)
    }

    /// The effect at local time `local` (None: unresolved), its animation playing `backwards`
    /// or not.
    pub fn at(&self, local: Option<f64>, backwards: bool) -> Moment {
        self.moment(local, Some(backwards))
    }

    /// The effect at local time `local` with both ends of its active interval in that.
    pub fn committed(&self, local: Option<f64>) -> Moment {
        self.moment(local, None)
    }

    fn moment(&self, local: Option<f64>, backwards: Option<bool>) -> Moment {
        let Some(local) = local else {
            return Moment { phase: Phase::Idle, progress: None, iteration: None, before: false };
        };
        let (active, end) = (self.active_duration(), self.end());
        // §4.6.3 phases.
        let before = self.delay.min(end).max(0.0);
        let after = (self.delay + active).min(end).max(0.0);
        let phase = if local < before || (backwards == Some(true) && local == before) {
            Phase::Before
        } else if local > after || (backwards == Some(false) && local == after) {
            Phase::After
        } else {
            Phase::Active
        };
        let fills = |ways: [Fill; 2]| ways.contains(&self.fill);
        // §4.8.3.1 the active time.
        let time = match phase {
            Phase::Before if fills([Fill::Backwards, Fill::Both]) => (local - self.delay).max(0.0),
            Phase::Active => local - self.delay,
            Phase::After if fills([Fill::Forwards, Fill::Both]) => (local - self.delay).min(active).max(0.0),
            _ => return Moment { phase, progress: None, iteration: None, before: false },
        };
        // §4.8.3.2 the overall progress.
        let duration = self.duration.unwrap_or(0.0);
        let overall = self.iteration_start
            + if duration != 0.0 {
                time / duration
            } else if phase == Phase::Before {
                0.0
            } else {
                self.iterations
            };
        // §4.8.3.3 the simple iteration progress.
        let mut simple = if overall.is_infinite() { self.iteration_start % 1.0 } else { overall % 1.0 };
        if simple == 0.0
            && matches!(phase, Phase::Active | Phase::After)
            && time == active
            && self.iterations != 0.0
        {
            simple = 1.0;
        }
        // §4.8.4 the current iteration.
        let iteration = if phase == Phase::After && self.iterations.is_infinite() {
            f64::INFINITY
        } else if simple == 1.0 {
            overall.floor() - 1.0
        } else {
            overall.floor()
        };
        // §4.9.1 the directed progress.
        let forwards = match self.direction {
            Direction::Normal => true,
            Direction::Reverse => false,
            _ => {
                let d = iteration + f64::from(u8::from(self.direction == Direction::AlternateReverse));
                d.is_infinite() || d % 2.0 == 0.0
            }
        };
        let directed = if forwards { simple } else { 1.0 - simple };
        // §4.10.1 the transformed progress.
        let before = (forwards && phase == Phase::Before) || (!forwards && phase == Phase::After);
        Moment { phase, progress: Some(self.easing.at(directed, before)), iteration: Some(iteration), before }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing() -> Timing {
        Timing { duration: Some(100.0), ..Timing::default() }
    }

    fn progress(t: &Timing, at: f64) -> Option<f64> {
        t.at(Some(at), false).progress
    }

    #[test]
    fn phases_and_filling() {
        let t = Timing { delay: 50.0, end_delay: 10.0, ..timing() };
        assert_eq!((t.active_duration(), t.end()), (100.0, 160.0));
        let phase = |at, backwards| t.at(Some(at), backwards).phase;
        assert_eq!(phase(49.0, false), Phase::Before);
        assert_eq!(phase(50.0, false), Phase::Active);
        assert_eq!(phase(50.0, true), Phase::Before);
        assert_eq!(phase(150.0, false), Phase::After);
        assert_eq!(phase(150.0, true), Phase::Active);
        assert_eq!(t.at(None, false).phase, Phase::Idle);
        assert_eq!((progress(&t, 0.0), progress(&t, 100.0), progress(&t, 200.0)), (None, Some(0.5), None));
        let t = Timing { fill: Fill::Both, ..t };
        assert_eq!((progress(&t, 0.0), progress(&t, 200.0)), (Some(0.0), Some(1.0)));
    }

    #[test]
    fn iterations_and_directions() {
        let t = Timing { iterations: 2.5, fill: Fill::Forwards, ..timing() };
        assert_eq!(t.at(Some(150.0), false).iteration, Some(1.0));
        assert_eq!((progress(&t, 100.0), progress(&t, 250.0)), (Some(0.0), Some(0.5)));
        let t = Timing { iterations: 2.0, direction: Direction::Alternate, fill: Fill::Forwards, ..timing() };
        assert_eq!(
            (progress(&t, 25.0), progress(&t, 125.0), progress(&t, 200.0)),
            (Some(0.25), Some(0.75), Some(0.0))
        );
        let t = Timing { iterations: f64::INFINITY, duration: None, fill: Fill::Forwards, ..timing() };
        assert_eq!(t.at(Some(0.0), false).iteration, Some(f64::INFINITY));
    }
}
