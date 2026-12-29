//! The values of `aspect-ratio` (CSS Sizing 4 §5.1): `auto || <ratio>`.

use crate::calc::Kind;
use crate::matrix::plain;
use crate::transform::{calculated, text, Px};
use crate::{Cv, Token};

/// A computed `aspect-ratio`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AspectRatio {
    pub auto: bool,
    /// Width and height, neither of them negative.
    pub ratio: Option<(f64, f64)>,
}

impl Default for AspectRatio {
    fn default() -> Self {
        AspectRatio { auto: true, ratio: None }
    }
}

impl AspectRatio {
    /// The width of something that is 1 high, unless there is no ratio or it is "degenerate" (CSS
    /// Values 4 §5.7): as good as none.
    pub fn quotient(&self) -> Option<f64> {
        let (w, h) = self.ratio?;
        Some(w / h).filter(|r| r.is_finite() && *r > 0.0)
    }

    /// `a` and `b` combined, each with its weight: it is their logarithms that count (CSS Values 4
    /// §5.7 "Combination of <ratio>"; that leaves out adding them, which goes the same way in
    /// browsers). None if they don't combine.
    pub fn mix(a: &AspectRatio, b: &AspectRatio, (of_a, of_b): (f64, f64)) -> Option<AspectRatio> {
        if a.auto != b.auto {
            return None;
        }
        let (x, y) = (a.quotient()?.ln(), b.quotient()?.ln());
        let r = (x * of_a + y * of_b).exp();
        Some(AspectRatio { auto: a.auto, ratio: Some((r, 1.0)) })
    }
}

impl std::fmt::Display for AspectRatio {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let auto = if self.auto { "auto" } else { "" };
        match self.ratio {
            Some((w, h)) => {
                let space = if self.auto { " " } else { "" };
                write!(f, "{auto}{space}{} / {}", plain(w), plain(h))
            }
            None => f.write_str(auto),
        }
    }
}

/// The numbers of a `<ratio>` and whether `auto` is there too.
fn parts(v: &[Cv]) -> Option<(bool, Option<(&Cv, Option<&Cv>)>)> {
    let items: Vec<&Cv> = v.iter().filter(|c| !c.is_ws()).collect();
    let (auto, rest) = match items.as_slice() {
        [first, rest @ ..] if first.is_ident("auto") => (true, rest),
        [rest @ .., last] if last.is_ident("auto") => (true, rest),
        all => (false, all),
    };
    Some(match rest {
        [] if auto => (true, None),
        [w] => (auto, Some((w, None))),
        [w, Cv::Token(Token::Delim('/')), h] => (auto, Some((w, Some(h)))),
        _ => return None,
    })
}

/// A `<number [0,∞]>`.
fn number(c: &Cv, px: Px) -> Option<f64> {
    match c {
        Cv::Token(Token::Number { value, .. }) => value.to_string().parse().ok().filter(|v| *v >= 0.0),
        // (What is calculated is brought into the range.)
        c => calculated(c, &[Kind::Number], px).map(|v| if v.is_nan() { 0.0 } else { v.max(0.0) }),
    }
}

/// The value of declaration `aspect-ratio: v`; None if it is invalid.
pub fn parse(v: &[Cv], px: Px) -> Option<AspectRatio> {
    let (auto, ratio) = parts(v)?;
    let ratio = match ratio {
        Some((w, h)) => Some((number(w, px)?, h.map_or(Some(1.0), |h| number(h, px))?)),
        None => None,
    };
    Some(AspectRatio { auto, ratio })
}

/// Its specified value.
pub fn specified(v: &[Cv]) -> Option<String> {
    // (Any size does to tell whether a length is one.)
    parse(v, &|l| Some(l.value))?;
    let (auto, ratio) = parts(v)?;
    let mut out = if auto { "auto" } else { "" }.to_string();
    if let Some((w, h)) = ratio {
        let space = if auto { " " } else { "" };
        out += &format!("{space}{} / {}", text(w, ""), h.map_or("1".into(), |h| text(h, "")));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_component_values as cvs;

    fn of(v: &str) -> Option<String> {
        specified(&cvs(v))
    }

    fn value(v: &str) -> AspectRatio {
        parse(&cvs(v), &|l| l.to_px_static(16.0)).expect(v)
    }

    #[test]
    fn specified_values() {
        for (v, want) in [
            ("auto", "auto"),
            ("AUTO", "auto"),
            ("1", "1 / 1"),
            ("16/9", "16 / 9"),
            ("16 / 9 auto", "auto 16 / 9"),
            ("auto 0.5", "auto 0.5 / 1"),
            ("0 / 0", "0 / 0"),
            ("calc(1 + 2) / 4", "calc(3) / 4"),
        ] {
            assert_eq!(of(v).as_deref(), Some(want), "{v}");
        }
        for v in [
            "",
            "none",
            "auto auto",
            "auto / 5",
            "16 9",
            "16px / 9",
            "-1",
            "16 / -9",
            "16 /",
            "/ 9",
            "1 / 2 / 3",
            "auto 1 / 1 auto",
            "16 / auto",
            "50%",
            "calc(1px) / 2",
        ] {
            assert_eq!(of(v), None, "{v}");
        }
    }

    #[test]
    fn computed_values() {
        assert_eq!(value("calc(4 - 5) auto").to_string(), "auto 0 / 1");
        assert_eq!(value("16 / 9").quotient(), Some(16.0 / 9.0));
        for v in ["auto", "0", "1 / 0", "0 / 0", "calc(1 / 0)"] {
            assert_eq!(value(v).quotient(), None, "{v}");
        }
    }

    #[test]
    fn what_is_between() {
        let mix =
            |a: &str, b: &str, p| AspectRatio::mix(&value(a), &value(b), (1.0 - p, p)).map(|r| r.to_string());
        assert_eq!(mix("1 / 2", "2", 0.5).as_deref(), Some("1 / 1"));
        assert_eq!(mix("1 / 2", "2", -0.5).as_deref(), Some("0.25 / 1"));
        assert_eq!(mix("auto 1", "auto 4", 0.5).as_deref(), Some("auto 2 / 1"));
        assert_eq!(mix("auto 1", "4", 0.5), None);
        assert_eq!(mix("auto", "4", 0.5), None);
        assert_eq!(mix("1", "1 / 0", 0.5), None);
    }
}
