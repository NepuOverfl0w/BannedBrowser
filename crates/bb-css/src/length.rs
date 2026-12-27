//! `<length-percentage>` as a computed value.

use std::rc::Rc;

use crate::calc::Calc;

/// `<length-percentage>` with lengths already resolved to px.
#[derive(Debug, Clone, PartialEq)]
pub enum LP {
    Px(f32),
    Pct(f32),
    /// calc() with length leaves resolved to px numbers.
    Calc(Rc<Calc>),
}

impl LP {
    pub const ZERO: LP = LP::Px(0.0);

    /// Resolve against a percentage basis.
    pub fn resolve(&self, base: f32) -> f32 {
        match self {
            LP::Px(v) => *v,
            LP::Pct(p) => p / 100.0 * base,
            LP::Calc(c) => c.eval_px(&PxOnly, base),
        }
    }

    pub fn is_zero(&self) -> bool {
        matches!(self, LP::Px(v) if *v == 0.0)
    }

    /// The px and the percentage it is the sum of, if it is one.
    pub fn parts(&self) -> Option<(Option<f32>, Option<f32>)> {
        fn sum(a: Option<f32>, b: Option<f32>, sign: f32) -> Option<f32> {
            match (a, b) {
                (None, None) => None,
                _ => Some(a.unwrap_or(0.0) + sign * b.unwrap_or(0.0)),
            }
        }
        fn of(c: &Calc) -> Option<(Option<f32>, Option<f32>)> {
            Some(match c {
                Calc::Number(n) => (Some(*n), None),
                Calc::Length(l) => (Some(l.to_px_static(16.0)?), None),
                Calc::Percent(p) => (None, Some(*p)),
                Calc::Add(a, b) | Calc::Sub(a, b) => {
                    let sign = if matches!(c, Calc::Add(..)) { 1.0 } else { -1.0 };
                    let (a, b) = (of(a)?, of(b)?);
                    (sum(a.0, b.0, sign), sum(a.1, b.1, sign))
                }
                Calc::Mul(a, b) | Calc::Div(a, b) => {
                    let (a, b) = (of(a)?, of(b)?);
                    let (v, by) = match (a, b) {
                        (v, (Some(n), None)) if matches!(c, Calc::Mul(..)) => (v, n),
                        (v, (Some(n), None)) if n != 0.0 => (v, 1.0 / n),
                        ((Some(n), None), v) if matches!(c, Calc::Mul(..)) => (v, n),
                        _ => return None,
                    };
                    (v.0.map(|x| x * by), v.1.map(|x| x * by))
                }
                _ => return None,
            })
        }
        match self {
            LP::Px(v) => Some((Some(*v), None)),
            LP::Pct(p) => Some((None, Some(*p))),
            LP::Calc(c) => of(c),
        }
    }

    pub fn from_parts(px: Option<f32>, pct: Option<f32>) -> LP {
        match (px, pct) {
            (Some(px), Some(pct)) if px != 0.0 => {
                LP::Calc(Rc::new(Calc::Add(Box::new(Calc::Percent(pct)), Box::new(Calc::Number(px)))))
            }
            (_, Some(pct)) => LP::Pct(pct),
            (px, None) => LP::Px(px.unwrap_or(0.0)),
        }
    }

    /// It as a calculation.
    pub fn calc(&self) -> Calc {
        match self {
            LP::Px(v) => Calc::Number(*v),
            LP::Pct(p) => Calc::Percent(*p),
            LP::Calc(c) => (**c).clone(),
        }
    }

    pub fn has_percent(&self) -> bool {
        match self {
            LP::Pct(_) => true,
            LP::Calc(c) => c.has_percent(),
            LP::Px(_) => false,
        }
    }
}

/// Lengths without the units that depend on where they are.
pub struct PxOnly;
impl crate::calc::LengthResolver for PxOnly {
    fn length_px(&self, l: &crate::Length) -> f32 {
        l.to_px_static(16.0).unwrap_or(0.0)
    }
}
