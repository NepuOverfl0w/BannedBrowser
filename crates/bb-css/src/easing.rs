//! Easing functions (CSS Easing Functions 2): `linear`, `linear()`, the `ease` keywords,
//! `cubic-bezier()` and `steps()`.

use crate::calc::parse_math_function;
use crate::parser::{parse_component_values, Cv};
use crate::tokenizer::Token;

/// An `<easing-function>`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Easing {
    #[default]
    Linear,
    /// `linear()`: its control points (input, output), at least two, with inputs in order.
    Points(Vec<(f64, f64)>),
    Cubic {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        /// The keyword it was given as.
        keyword: Option<&'static str>,
    },
    Steps(u32, Jump),
}

/// `<step-position>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jump {
    /// `start`, which `jump-start` means too.
    Start,
    JumpStart,
    /// `end`, which `jump-end` means too.
    End,
    None,
    Both,
}

const KEYWORDS: [(&str, [f64; 4]); 4] = [
    ("ease", [0.25, 0.1, 0.25, 1.0]),
    ("ease-in", [0.42, 0.0, 1.0, 1.0]),
    ("ease-out", [0.0, 0.0, 0.58, 1.0]),
    ("ease-in-out", [0.42, 0.0, 0.58, 1.0]),
];

/// A `<number>`, plain or from a math function.
pub fn number(cvs: &[&Cv]) -> Option<f64> {
    match cvs {
        // (Token values are single precision: 0.42 is meant to be 0.42.)
        [Cv::Token(Token::Number { value, .. })] => value.to_string().parse().ok(),
        [Cv::Function(f, args)] => parse_math_function(f, args)?.eval_number().map(f64::from),
        _ => None,
    }
}

fn percentage(cv: &Cv) -> Option<f64> {
    match cv {
        Cv::Token(Token::Percentage(p)) => p.to_string().parse::<f64>().ok().map(|p| p / 100.0),
        _ => None,
    }
}

impl Easing {
    /// One `<easing-function>`, with nothing around it but whitespace.
    pub fn parse(css: &str) -> Option<Easing> {
        let cvs = parse_component_values(css);
        let items: Vec<&Cv> = cvs.iter().filter(|c| !c.is_ws()).collect();
        let [one] = items.as_slice() else { return None };
        Easing::from_cv(one)
    }

    /// The `<easing-function>` that a component value is.
    pub fn from_cv(one: &Cv) -> Option<Easing> {
        if let Some(word) = one.ident() {
            let word = word.to_ascii_lowercase();
            if let Some((keyword, [x1, y1, x2, y2])) = KEYWORDS.iter().find(|(k, _)| *k == word) {
                return Some(Easing::Cubic { x1: *x1, y1: *y1, x2: *x2, y2: *y2, keyword: Some(keyword) });
            }
            return match word.as_str() {
                "linear" => Some(Easing::Linear),
                "step-start" => Some(Easing::Steps(1, Jump::Start)),
                "step-end" => Some(Easing::Steps(1, Jump::End)),
                _ => None,
            };
        }
        let Cv::Function(name, args) = one else { return None };
        let args: Vec<Vec<&Cv>> =
            args.split(|c| c.is_comma()).map(|a| a.iter().filter(|c| !c.is_ws()).collect()).collect();
        match name.to_ascii_lowercase().as_str() {
            "cubic-bezier" => {
                let v: Vec<f64> = args.iter().map(|a| number(a)).collect::<Option<_>>()?;
                let [x1, y1, x2, y2] = *v.as_slice() else { return None };
                let unit = 0.0..=1.0;
                (unit.contains(&x1) && unit.contains(&x2) && y1.is_finite() && y2.is_finite())
                    .then_some(Easing::Cubic { x1, y1, x2, y2, keyword: None })
            }
            "steps" => {
                let (count, jump) = match args.as_slice() {
                    [n] => (n, Jump::End),
                    [n, j] => {
                        let [j] = j.as_slice() else { return None };
                        let jump = match j.ident()?.to_ascii_lowercase().as_str() {
                            "start" => Jump::Start,
                            "jump-start" => Jump::JumpStart,
                            "end" | "jump-end" => Jump::End,
                            "jump-none" => Jump::None,
                            "jump-both" => Jump::Both,
                            _ => return None,
                        };
                        (n, jump)
                    }
                    _ => return None,
                };
                let n = number(count)?;
                let least = if jump == Jump::None { 2.0 } else { 1.0 };
                (n.fract() == 0.0 && (least..=f64::from(i32::MAX)).contains(&n))
                    .then_some(Easing::Steps(n as u32, jump))
            }
            "linear" => linear(&args),
            _ => None,
        }
    }

    /// The output progress for the input progress `x`. `before` is the "before flag", which
    /// step functions look at where they jump (§2.3).
    pub fn at(&self, x: f64, before: bool) -> f64 {
        match self {
            Easing::Linear => x,
            Easing::Points(points) => piecewise(points, x),
            Easing::Cubic { x1, y1, x2, y2, .. } => bezier([*x1, *y1, *x2, *y2], x),
            Easing::Steps(count, jump) => {
                let n = f64::from(*count);
                let mut step = (x * n).floor();
                if matches!(jump, Jump::Start | Jump::JumpStart | Jump::Both) {
                    step += 1.0;
                }
                if before && (x * n).fract() == 0.0 {
                    step -= 1.0;
                }
                if x >= 0.0 && step < 0.0 {
                    step = 0.0;
                }
                let jumps = match jump {
                    Jump::None => n - 1.0,
                    Jump::Both => n + 1.0,
                    _ => n,
                };
                if x <= 1.0 && step > jumps {
                    step = jumps;
                }
                step / jumps
            }
        }
    }
}

/// `linear()` (§2.2): its stops' inputs filled in.
fn linear(args: &[Vec<&Cv>]) -> Option<Easing> {
    let mut points: Vec<(Option<f64>, f64)> = Vec::new();
    let mut largest = f64::NEG_INFINITY;
    for stop in args {
        let inputs: Vec<f64> = stop.iter().filter_map(|c| percentage(c)).collect();
        let is_input = |c: &&&Cv| percentage(c).is_some();
        // The number comes before or after its percentages, not between them.
        let at = stop.iter().position(|c| !is_input(&c))?;
        if stop.len() != inputs.len() + 1 || inputs.len() > 2 || (at != 0 && at != stop.len() - 1) {
            return None;
        }
        let output = number(&stop[at..=at])?;
        if inputs.is_empty() {
            points.push((None, output));
        }
        for i in inputs {
            largest = largest.max(i);
            points.push((Some(largest), output));
        }
    }
    if points.len() < 2 {
        return None;
    }
    points[0].0.get_or_insert(0.0);
    let end = points.len() - 1;
    if points[end].0.is_none() {
        points[end].0 = Some(largest.max(1.0));
    }
    // Runs without inputs are spread evenly between their neighbours.
    let mut i = 1;
    while i < points.len() {
        if points[i].0.is_some() {
            i += 1;
            continue;
        }
        let next = (i..points.len()).find(|&j| points[j].0.is_some())?;
        let (from, to) = (points[i - 1].0?, points[next].0?);
        for j in i..next {
            points[j].0 = Some(from + (to - from) * (j + 1 - i) as f64 / (next + 1 - i) as f64);
        }
        i = next;
    }
    points.into_iter().map(|(i, o)| Some((i?, o))).collect::<Option<_>>().map(Easing::Points)
}

/// §2.2.2 the output of a `linear()` function.
fn piecewise(points: &[(f64, f64)], x: f64) -> f64 {
    let [first, .., last] = points else { return x };
    // Two points on the same line of input progress beside the ends say where it goes on.
    let mut a = points.iter().rposition(|p| p.0 <= x).unwrap_or(0);
    if a == points.len() - 1 {
        a -= 1;
    }
    let (a, b) = (points[a], points[a + 1]);
    if a.0 == b.0 {
        return if x < a.0 {
            first.1
        } else if x > a.0 {
            last.1
        } else {
            b.1
        };
    }
    a.1 + (x - a.0) / (b.0 - a.0) * (b.1 - a.1)
}

/// §2.1 the output of `cubic-bezier(x1, y1, x2, y2)`, whose tangents go on outside [0, 1].
fn bezier([x1, y1, x2, y2]: [f64; 4], x: f64) -> f64 {
    if x <= 0.0 {
        let slope = if x1 > 0.0 {
            y1 / x1
        } else if y1 == 0.0 && x2 > 0.0 {
            y2 / x2
        } else if y1 == 0.0 && y2 == 0.0 {
            1.0
        } else {
            0.0
        };
        return slope * x;
    }
    if x >= 1.0 {
        let slope = if x2 < 1.0 {
            (y2 - 1.0) / (x2 - 1.0)
        } else if y2 == 1.0 && x1 < 1.0 {
            (y1 - 1.0) / (x1 - 1.0)
        } else if y2 == 1.0 && y1 == 1.0 {
            1.0
        } else {
            0.0
        };
        return 1.0 + slope * (x - 1.0);
    }
    let curve = |t: f64, a: f64, b: f64| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // Its x grows with t: halve the interval that t is in.
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..52 {
        let t = (low + high) / 2.0;
        if curve(t, x1, x2) < x {
            low = t;
        } else {
            high = t;
        }
    }
    curve((low + high) / 2.0, y1, y2)
}

impl std::fmt::Display for Easing {
    /// §3.1 "serialize an easing function".
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rounded = |v: f64| (v * 1e6).round() / 1e6;
        match self {
            Easing::Linear => f.write_str("linear"),
            Easing::Points(points) => {
                let stops: Vec<String> =
                    points.iter().map(|(i, o)| format!("{} {}%", rounded(*o), rounded(i * 100.0))).collect();
                write!(f, "linear({})", stops.join(", "))
            }
            Easing::Cubic { keyword: Some(k), .. } => f.write_str(k),
            Easing::Cubic { x1, y1, x2, y2, .. } => write!(f, "cubic-bezier({x1}, {y1}, {x2}, {y2})"),
            Easing::Steps(n, jump) => match jump {
                Jump::End => write!(f, "steps({n})"),
                Jump::Start => write!(f, "steps({n}, start)"),
                Jump::JumpStart => write!(f, "steps({n}, jump-start)"),
                Jump::None => write!(f, "steps({n}, jump-none)"),
                Jump::Both => write!(f, "steps({n}, jump-both)"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(css: &str, x: f64) -> f64 {
        Easing::parse(css).expect(css).at(x, false)
    }

    #[test]
    fn parses_and_serializes() {
        for (css, out) in [
            ("ease", "ease"),
            (" EASE-IN ", "ease-in"),
            ("step-end", "steps(1)"),
            ("step-start", "steps(1, start)"),
            ("steps(3, jump-end)", "steps(3)"),
            ("cubic-bezier(0.42, 0, 1, 1)", "cubic-bezier(0.42, 0, 1, 1)"),
            ("linear(0, 0.5, 1)", "linear(0 0%, 0.5 50%, 1 100%)"),
            ("linear(0, 1 20% 40%, 0)", "linear(0 0%, 1 20%, 1 40%, 0 100%)"),
        ] {
            assert_eq!(Easing::parse(css).map(|e| e.to_string()).as_deref(), Some(out), "{css}");
        }
        for bad in [
            "",
            "inherit",
            "ease-in, ease-out",
            "steps(0)",
            "steps(1, jump-none)",
            "steps(1.5)",
            "cubic-bezier(1.1, 0, 1, 1)",
            "cubic-bezier(0, 0, 1)",
            "linear()",
            "linear(0)",
            "linear(0% 0 50%, 1)",
            "var(--x)",
        ] {
            assert_eq!(Easing::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn eases() {
        assert_eq!(at("steps(2)", 0.49), 0.0);
        assert_eq!(at("steps(2)", 0.5), 0.5);
        assert_eq!(at("steps(2, start)", 0.0), 0.5);
        assert_eq!(at("steps(3, jump-none)", 1.0), 1.0);
        assert_eq!(at("steps(1, jump-both)", 0.5), 0.5);
        assert_eq!(Easing::Steps(2, Jump::End).at(0.5, true), 0.0);
        assert!((at("ease", 0.5) - 0.8024).abs() < 1e-4);
        assert!((at("cubic-bezier(0, 1.5, 1, 1.5)", 0.5) - 1.25).abs() < 1e-9);
        assert_eq!(at("linear(0, 1 25%, 0.5)", 0.25), 1.0);
        assert_eq!(at("linear(0, 1 25%, 0.5)", 0.125), 0.5);
        assert_eq!(at("linear(0 0%, 0 50%, 1 50%, 1 100%)", 0.5), 1.0);
    }
}
