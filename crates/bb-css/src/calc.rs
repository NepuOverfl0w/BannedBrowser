//! CSS Values 4 §10 math functions: `calc()`, `min()`, `max()`, `clamp()`.

use crate::parser::Cv;
use crate::tokenizer::Token;
use crate::values::{unit_from_str, Length};

/// A calc expression tree. Leaves are numbers, lengths or percentages.
#[derive(Debug, Clone, PartialEq)]
pub enum Calc {
    Number(f32),
    Length(Length),
    Percent(f32),
    /// An angle, in degrees.
    Angle(f32),
    Add(Box<Calc>, Box<Calc>),
    Sub(Box<Calc>, Box<Calc>),
    Mul(Box<Calc>, Box<Calc>),
    Div(Box<Calc>, Box<Calc>),
    Min(Vec<Calc>),
    Max(Vec<Calc>),
    Clamp(Box<Calc>, Box<Calc>, Box<Calc>),
    Abs(Box<Calc>),
    /// -1, 0 or 1.
    Sign(Box<Calc>),
    /// How far the first is from the second to the third, from 0 to 1 (CSS Values 5 §9.1).
    Progress(Box<[Calc; 3]>),
}

/// What an expression is, as far as it can be told without its context (CSS Values 4 §10.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Number,
    Length,
    Percent,
    /// Lengths and percentages.
    Mixed,
    Angle,
}

/// Context needed to resolve lengths inside calc().
pub trait LengthResolver {
    fn length_px(&self, l: &Length) -> f32;
}

impl Calc {
    /// Evaluate to px, with percentages resolved against `pct_base`.
    pub fn eval_px(&self, r: &dyn LengthResolver, pct_base: f32) -> f32 {
        match self {
            Calc::Number(n) => *n,
            Calc::Length(l) => r.length_px(l),
            Calc::Percent(p) => p / 100.0 * pct_base,
            Calc::Add(a, b) => a.eval_px(r, pct_base) + b.eval_px(r, pct_base),
            Calc::Sub(a, b) => a.eval_px(r, pct_base) - b.eval_px(r, pct_base),
            Calc::Mul(a, b) => a.eval_px(r, pct_base) * b.eval_px(r, pct_base),
            Calc::Div(a, b) => {
                let d = b.eval_px(r, pct_base);
                if d == 0.0 {
                    0.0
                } else {
                    a.eval_px(r, pct_base) / d
                }
            }
            Calc::Min(v) => v.iter().map(|c| c.eval_px(r, pct_base)).fold(f32::INFINITY, f32::min),
            Calc::Max(v) => v.iter().map(|c| c.eval_px(r, pct_base)).fold(f32::NEG_INFINITY, f32::max),
            Calc::Clamp(lo, v, hi) => {
                let lo = lo.eval_px(r, pct_base);
                let hi = hi.eval_px(r, pct_base);
                v.eval_px(r, pct_base).min(hi).max(lo)
            }
            Calc::Angle(a) => *a,
            Calc::Abs(v) => v.eval_px(r, pct_base).abs(),
            Calc::Sign(v) => match v.eval_px(r, pct_base) {
                v if v > 0.0 => 1.0,
                v if v < 0.0 => -1.0,
                v => v,
            },
            Calc::Progress(v) => {
                let [at, from, to] = [0, 1, 2].map(|i| v[i].eval_px(r, pct_base));
                if from == to {
                    f32::from(at > to)
                } else {
                    ((at - from) / (to - from)).clamp(0.0, 1.0)
                }
            }
        }
    }

    /// Evaluate a pure-number expression.
    pub fn eval_number(&self) -> Option<f32> {
        struct NoLen;
        impl LengthResolver for NoLen {
            fn length_px(&self, _: &Length) -> f32 {
                f32::NAN
            }
        }
        if self.kind() != Some(Kind::Number) || self.has_percent() {
            return None;
        }
        let v = self.eval_px(&NoLen, 0.0);
        if v.is_nan() {
            None
        } else {
            Some(v)
        }
    }

    pub fn has_percent(&self) -> bool {
        match self {
            Calc::Percent(_) => true,
            Calc::Number(_) | Calc::Length(_) | Calc::Angle(_) => false,
            Calc::Abs(v) | Calc::Sign(v) => v.has_percent(),
            Calc::Add(a, b) | Calc::Sub(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => {
                a.has_percent() || b.has_percent()
            }
            Calc::Min(v) | Calc::Max(v) => v.iter().any(Calc::has_percent),
            Calc::Progress(v) => v.iter().any(Calc::has_percent),
            Calc::Clamp(a, b, c) => a.has_percent() || b.has_percent() || c.has_percent(),
        }
    }

    /// The same with its lengths as numbers of px, which `px` says; None if it doesn't.
    pub fn resolved(&self, px: &dyn Fn(&Length) -> Option<f32>) -> Option<Calc> {
        let r = |c: &Calc| c.resolved(px).map(Box::new);
        let all = |v: &[Calc]| v.iter().map(|c| c.resolved(px)).collect::<Option<Vec<_>>>();
        Some(match self {
            Calc::Length(l) => Calc::Number(px(l)?),
            Calc::Number(_) | Calc::Percent(_) | Calc::Angle(_) => self.clone(),
            Calc::Add(a, b) => Calc::Add(r(a)?, r(b)?),
            Calc::Sub(a, b) => Calc::Sub(r(a)?, r(b)?),
            Calc::Mul(a, b) => Calc::Mul(r(a)?, r(b)?),
            Calc::Div(a, b) => Calc::Div(r(a)?, r(b)?),
            Calc::Min(v) => Calc::Min(all(v)?),
            Calc::Max(v) => Calc::Max(all(v)?),
            Calc::Clamp(a, b, c) => Calc::Clamp(r(a)?, r(b)?, r(c)?),
            Calc::Abs(v) => Calc::Abs(r(v)?),
            Calc::Sign(v) => Calc::Sign(r(v)?),
            Calc::Progress(v) => {
                Calc::Progress(Box::new([v[0].resolved(px)?, v[1].resolved(px)?, v[2].resolved(px)?]))
            }
        })
    }

    /// The type of the expression; None if it has none (`1px + 1`).
    pub fn kind(&self) -> Option<Kind> {
        fn both(a: Kind, b: Kind) -> Option<Kind> {
            use Kind::*;
            match (a, b) {
                _ if a == b => Some(a),
                (Length | Percent | Mixed, Length | Percent | Mixed) => Some(Mixed),
                _ => None,
            }
        }
        let same = |v: &[Calc]| {
            let first = v.first()?.kind()?;
            v.iter().try_fold(first, |k, c| both(k, c.kind()?))
        };
        Some(match self {
            Calc::Number(_) => Kind::Number,
            Calc::Length(_) => Kind::Length,
            Calc::Percent(_) => Kind::Percent,
            Calc::Angle(_) => Kind::Angle,
            Calc::Add(a, b) | Calc::Sub(a, b) => both(a.kind()?, b.kind()?)?,
            Calc::Mul(a, b) => match (a.kind()?, b.kind()?) {
                (Kind::Number, k) | (k, Kind::Number) => k,
                _ => return None,
            },
            Calc::Div(a, b) => a.kind().filter(|_| b.kind() == Some(Kind::Number))?,
            Calc::Min(v) | Calc::Max(v) => same(v)?,
            Calc::Clamp(a, b, c) => both(both(a.kind()?, b.kind()?)?, c.kind()?)?,
            Calc::Abs(v) => v.kind()?,
            Calc::Sign(v) => v.kind().map(|_| Kind::Number)?,
            Calc::Progress(v) => same(&v[..]).map(|_| Kind::Number)?,
        })
    }

    /// The sum it is, of numbers, percentages, degrees and lengths in units, if it is one: each
    /// unit once, in the order that they are serialized in (CSS Values 4 §10.13).
    pub fn sum(&self) -> Option<Vec<(f64, &'static str)>> {
        // (Values are single precision: 0.1 is meant to be 0.1.)
        let exact = |v: f32| v.to_string().parse::<f64>().ok();
        let scaled = |v: Vec<(f64, &'static str)>, by: f64| v.into_iter().map(|(x, u)| (x * by, u)).collect();
        let mut out: Vec<(f64, &'static str)> = match self {
            Calc::Number(n) => vec![(exact(*n)?, "")],
            Calc::Percent(p) => vec![(exact(*p)?, "%")],
            Calc::Angle(a) => vec![(exact(*a)?, "deg")],
            Calc::Length(l) => vec![(exact(l.value)?, l.unit.name())],
            Calc::Add(a, b) | Calc::Sub(a, b) => {
                let sign = if matches!(self, Calc::Add(..)) { 1.0 } else { -1.0 };
                let mut v = a.sum()?;
                for (x, unit) in b.sum()? {
                    match v.iter_mut().find(|t| t.1 == unit) {
                        Some(t) => t.0 += sign * x,
                        None => v.push((sign * x, unit)),
                    }
                }
                v
            }
            Calc::Mul(a, b) => match (&a.sum()?[..], &b.sum()?[..]) {
                ([(n, "")], v) | (v, [(n, "")]) => scaled(v.to_vec(), *n),
                _ => return None,
            },
            Calc::Div(a, b) => match b.sum()?[..] {
                [(n, "")] if n != 0.0 => scaled(a.sum()?, 1.0 / n),
                _ => return None,
            },
            _ => return None,
        };
        out.sort_by_key(|(_, u)| (!u.is_empty(), *u != "%", *u));
        Some(out)
    }
}

/// Parse the arguments of a `calc()` function.
pub fn parse_calc(args: &[Cv]) -> Option<Calc> {
    let items: Vec<&Cv> = args.iter().collect();
    let mut pos = 0;
    let r = parse_sum(&items, &mut pos)?;
    skip_ws(&items, &mut pos);
    if pos != items.len() {
        return None;
    }
    Some(r)
}

/// Parse a math function (`calc`, `min`, `max`, `clamp`, `abs`, `sign`,
/// `progress`) given its name and args.
pub fn parse_math_function(name: &str, args: &[Cv]) -> Option<Calc> {
    match name {
        "calc" | "-webkit-calc" | "-moz-calc" => parse_calc(args),
        "min" | "max" => {
            let parts: Vec<Calc> = args.split(|c| c.is_comma()).map(parse_calc).collect::<Option<_>>()?;
            if parts.is_empty() {
                return None;
            }
            Some(if name == "min" { Calc::Min(parts) } else { Calc::Max(parts) })
        }
        "clamp" => {
            let parts: Vec<Calc> = args.split(|c| c.is_comma()).map(parse_calc).collect::<Option<_>>()?;
            if parts.len() != 3 {
                return None;
            }
            let mut it = parts.into_iter();
            Some(Calc::Clamp(Box::new(it.next()?), Box::new(it.next()?), Box::new(it.next()?)))
        }
        "abs" => Some(Calc::Abs(Box::new(parse_calc(args)?))),
        "progress" => {
            let parts: Vec<Calc> = args.split(|c| c.is_comma()).map(parse_calc).collect::<Option<_>>()?;
            Some(Calc::Progress(Box::new(parts.try_into().ok()?)))
        }
        "sign" => Some(Calc::Sign(Box::new(parse_calc(args)?))),
        _ => None,
    }
}

fn skip_ws(items: &[&Cv], pos: &mut usize) {
    while items.get(*pos).is_some_and(|c| c.is_ws()) {
        *pos += 1;
    }
}

fn parse_sum(items: &[&Cv], pos: &mut usize) -> Option<Calc> {
    let mut left = parse_product(items, pos)?;
    loop {
        skip_ws(items, pos);
        match items.get(*pos) {
            Some(c) if c.is_delim('+') => {
                *pos += 1;
                let right = parse_product(items, pos)?;
                left = Calc::Add(Box::new(left), Box::new(right));
            }
            Some(c) if c.is_delim('-') => {
                *pos += 1;
                let right = parse_product(items, pos)?;
                left = Calc::Sub(Box::new(left), Box::new(right));
            }
            // "a -1px" tokenizes as a negative number: treat as subtraction.
            Some(Cv::Token(Token::Number { value, .. })) if *value < 0.0 => {
                let right = parse_product(items, pos)?;
                left = Calc::Add(Box::new(left), Box::new(right));
            }
            Some(Cv::Token(Token::Dimension { value, .. })) if *value < 0.0 => {
                let right = parse_product(items, pos)?;
                left = Calc::Add(Box::new(left), Box::new(right));
            }
            _ => return Some(left),
        }
    }
}

fn parse_product(items: &[&Cv], pos: &mut usize) -> Option<Calc> {
    let mut left = parse_value(items, pos)?;
    loop {
        skip_ws(items, pos);
        match items.get(*pos) {
            Some(c) if c.is_delim('*') => {
                *pos += 1;
                let right = parse_value(items, pos)?;
                left = Calc::Mul(Box::new(left), Box::new(right));
            }
            Some(c) if c.is_delim('/') => {
                *pos += 1;
                let right = parse_value(items, pos)?;
                left = Calc::Div(Box::new(left), Box::new(right));
            }
            _ => return Some(left),
        }
    }
}

fn parse_value(items: &[&Cv], pos: &mut usize) -> Option<Calc> {
    skip_ws(items, pos);
    let cv = *items.get(*pos)?;
    *pos += 1;
    Some(match cv {
        Cv::Token(Token::Number { value, .. }) => Calc::Number(*value),
        Cv::Token(Token::Percentage(p)) => Calc::Percent(*p),
        Cv::Token(Token::Dimension { value, unit }) => match unit_from_str(unit) {
            Some(unit) => Calc::Length(Length { value: *value, unit }),
            None => Calc::Angle(crate::transform::angle(cv)? as f32),
        },
        Cv::Block('(', inner) => parse_calc(inner)?,
        Cv::Function(name, args) => parse_math_function(name, args)?,
        Cv::Token(Token::Ident(i)) => match i.to_ascii_lowercase().as_str() {
            "pi" => Calc::Number(std::f32::consts::PI),
            "e" => Calc::Number(std::f32::consts::E),
            _ => return None,
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    struct R;
    impl LengthResolver for R {
        fn length_px(&self, l: &Length) -> f32 {
            l.to_px_static(10.0).unwrap_or(0.0)
        }
    }

    fn calc(s: &str) -> Calc {
        let cvs = parse_component_values(s);
        match &cvs[0] {
            Cv::Function(n, a) => parse_math_function(n, a).unwrap(),
            _ => panic!(),
        }
    }

    #[test]
    fn evaluate() {
        assert_eq!(calc("calc(100% - 20px)").eval_px(&R, 200.0), 180.0);
        assert_eq!(calc("calc(2em + 3px * 2)").eval_px(&R, 0.0), 26.0);
        assert_eq!(calc("calc((1px + 2px) * 3)").eval_px(&R, 0.0), 9.0);
        assert_eq!(calc("min(10px, 5%)").eval_px(&R, 100.0), 5.0);
        assert_eq!(calc("clamp(10px, 50%, 30px)").eval_px(&R, 100.0), 30.0);
        assert_eq!(calc("calc(progress(3em, 20px, 40px) * 8)").eval_number(), None);
        assert_eq!(calc("calc(progress(3em, 20px, 40px) * 8)").eval_px(&R, 0.0), 4.0);
        assert_eq!(calc("progress(5, 1, 3)").eval_number(), Some(1.0));
        assert_eq!(calc("calc(10px / 0)").eval_px(&R, 0.0), 0.0);
    }
}
