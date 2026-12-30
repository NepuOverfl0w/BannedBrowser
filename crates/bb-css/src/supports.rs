//! `@supports` (CSS Conditional 3 §6) evaluation against what BannedBrowser
//! actually implements.

use crate::parser::Cv;
use crate::Token;

/// Properties (and value restrictions) we implement. Keep in sync with bb-style.
fn supports_declaration(name: &str, value: &[Cv]) -> bool {
    let v: Vec<String> = value.iter().filter_map(|c| c.ident().map(|s| s.to_ascii_lowercase())).collect();
    match name {
        "display" => !v.iter().any(|x| matches!(x.as_str(), "subgrid" | "ruby")),
        "color" | "background" | "background-color" | "margin" | "padding" | "border" | "width"
        | "height" | "font" | "font-size" | "font-family" | "font-weight" | "text-align" | "float"
        | "clear" | "line-height" | "max-width" | "min-width" | "box-sizing" | "border-radius"
        | "opacity" | "overflow" | "white-space" | "text-decoration" | "visibility" | "vertical-align"
        | "list-style" | "color-scheme" => true,
        "top" | "right" | "bottom" | "left" => insets(value, 1),
        "inset" => insets(value, 4),
        n if n.starts_with("inset-") => match crate::shorthands::longhands(n).len() {
            0 => crate::shorthands::physical(n) != n && insets(value, 1),
            of => insets(value, of),
        },
        "position" => match value.iter().filter(|c| !c.is_ws()).collect::<Vec<_>>()[..] {
            [Cv::Token(Token::Ident(w))] => {
                let known = ["static", "relative", "absolute", "fixed", "sticky", "-webkit-sticky"];
                let wide = crate::motion::WIDE;
                known.iter().chain(wide).any(|k| w.eq_ignore_ascii_case(k))
            }
            _ => false,
        },
        "z-index" => match value.iter().filter(|c| !c.is_ws()).collect::<Vec<_>>()[..] {
            [Cv::Token(Token::Number { int, .. })] => *int,
            [Cv::Token(Token::Ident(w))] => {
                ["auto"].iter().chain(crate::motion::WIDE).any(|k| w.eq_ignore_ascii_case(k))
            }
            _ => false,
        },
        "min-height" | "max-height" | "order" | "flex" | "flex-basis" | "flex-grow" | "flex-shrink"
        | "flex-direction" | "flex-wrap" | "flex-flow" => boxes(name, value),
        n if n.starts_with("--") => true,
        n if crate::checked::property(n).is_some() => {
            let n = crate::checked::property(n).unwrap_or(n);
            crate::parser::contains_var(value) || crate::checked::specified(n, value).is_some()
        }
        _ => false,
    }
}

/// Whether `value` is one to `most` values of inset properties (CSS Positioned Layout 3 §3.1), or a
/// keyword that all properties take.
fn insets(value: &[Cv], most: usize) -> bool {
    let all: Vec<&Cv> = value.iter().filter(|c| !c.is_ws()).collect();
    let wide = crate::motion::WIDE;
    let is = |c: &&Cv| c.is_ident("auto") || crate::transform::length_percentage(c, &|_| Some(0.0)).is_some();
    crate::parser::contains_var(value)
        || (1..=most).contains(&all.len()) && all.iter().all(is)
        || matches!(all[..], [one] if wide.iter().any(|w| one.is_ident(w)))
}

/// Whether `value` is one of these properties of boxes and flex containers and items (CSS Sizing 3 §3,
/// CSS Flexbox 1 §5, §7) that is implemented.
fn boxes(name: &str, value: &[Cv]) -> bool {
    let all: Vec<&Cv> = value.iter().filter(|c| !c.is_ws()).collect();
    let wide = crate::motion::WIDE;
    if crate::parser::contains_var(value) || matches!(all[..], [one] if wide.iter().any(|w| one.is_ident(w)))
    {
        return true;
    }
    let is = |c: &Cv, words: &[&str]| words.iter().any(|w| c.is_ident(w));
    let size = |c: &Cv| match c {
        Cv::Token(Token::Dimension { value, .. } | Token::Percentage(value)) if *value < 0.0 => false,
        c => crate::transform::length_percentage(c, &|_| Some(0.0)).is_some(),
    };
    let factor =
        |c: &Cv| crate::easing::number(&[c]).is_some_and(|n| n >= 0.0 || matches!(c, Cv::Function(..)));
    let basis = |c: &Cv| is(c, &["auto", "content"]) || size(c);
    let direction = |c: &Cv| is(c, &["row", "row-reverse", "column", "column-reverse"]);
    let wrap = |c: &Cv| is(c, &["nowrap", "wrap", "wrap-reverse"]);
    match (name, &all[..]) {
        ("min-height", [c]) => is(c, &["auto"]) || size(c),
        ("max-height", [c]) => is(c, &["none"]) || size(c),
        ("order", [c]) => match c {
            Cv::Token(Token::Number { int, .. }) => *int,
            c => crate::easing::number(&[c]).is_some(),
        },
        ("flex-basis", [c]) => basis(c),
        ("flex-grow" | "flex-shrink", [c]) => factor(c),
        ("flex-direction", [c]) => direction(c),
        ("flex-wrap", [c]) => wrap(c),
        ("flex-flow", [c]) => direction(c) || wrap(c),
        ("flex-flow", [a, b]) => direction(a) && wrap(b) || wrap(a) && direction(b),
        ("flex", [c]) => is(c, &["none"]) || factor(c) || basis(c),
        ("flex", [a, b]) => factor(a) && (factor(b) || basis(b)) || basis(a) && factor(b),
        ("flex", [a, b, c]) => factor(b) && (factor(a) && basis(c) || basis(a) && factor(c)),
        _ => false,
    }
}

/// CSS Conditional §8.1 `CSS.supports(property, value)`: whether the declaration is one
/// this engine supports (a custom property's name is case-sensitive, others aren't).
pub fn supports_property(property: &str, value: &str) -> bool {
    let name = if property.starts_with("--") { property.to_string() } else { property.to_ascii_lowercase() };
    if name.is_empty() || name.trim() != name {
        return false;
    }
    let value = crate::parser::parse_component_values(value);
    if value.iter().all(|c| c.is_ws()) && !name.starts_with("--") {
        return false;
    }
    supports_declaration(&name, &value)
}

/// CSS Conditional §8.1 `CSS.supports(conditionText)`: the condition, or failing that the
/// condition in parentheses, evaluates true.
pub fn supports_condition(text: &str) -> bool {
    evaluate(&crate::parser::parse_component_values(text))
        || evaluate(&crate::parser::parse_component_values(&format!("({text})")))
}

/// Whether what is in the `supports()` of an `@import` rule holds: a condition, or a declaration without
/// parentheses (CSS Cascade 5 §2.1).
pub(crate) fn import_condition(inside: &[Cv]) -> bool {
    evaluate(inside) || evaluate(&[Cv::Block('(', inside.to_vec())])
}

pub(crate) fn evaluate(prelude: &[Cv]) -> bool {
    let items: Vec<&Cv> = prelude.iter().filter(|c| !c.is_ws()).collect();
    eval_items(&items)
}

fn eval_items(items: &[&Cv]) -> bool {
    if items.is_empty() {
        return false;
    }
    if items[0].is_ident("not") {
        return items.get(1).is_some_and(|c| !eval_one(c));
    }
    let mut result = eval_one(items[0]);
    let mut i = 1;
    while i + 1 < items.len() {
        let op = items[i].ident().unwrap_or("").to_ascii_lowercase();
        let rhs = eval_one(items[i + 1]);
        result = match op.as_str() {
            "and" => result && rhs,
            "or" => result || rhs,
            _ => return false,
        };
        i += 2;
    }
    result
}

fn eval_one(cv: &Cv) -> bool {
    match cv {
        Cv::Block('(', inner) => {
            let items: Vec<&Cv> = inner.iter().filter(|c| !c.is_ws()).collect();
            if let (
                Some(Cv::Token(crate::tokenizer::Token::Ident(name))),
                Some(Cv::Token(crate::tokenizer::Token::Colon)),
            ) = (items.first(), items.get(1))
            {
                let value: Vec<Cv> = items[2..].iter().map(|c| (*c).clone()).collect();
                return supports_declaration(&name.to_ascii_lowercase(), &value);
            }
            eval_items(&items)
        }
        Cv::Function(f, args) if f == "selector" => crate::selectors::parse_selector_list(args).is_some(),
        Cv::Function(f, args) if f == "font-format" || f == "font-tech" => {
            crate::font_face::supports(f, args)
        }
        // CSS Conditional 5 §2 `at-rule()`.
        Cv::Function(f, args) if f == "at-rule" => {
            let mut args = args.iter().filter(|c| !c.is_ws());
            let known = [
                "import",
                "media",
                "supports",
                "layer",
                "font-face",
                "keyframes",
                "-webkit-keyframes",
                "namespace",
                "starting-style",
            ];
            let is = |a: &Cv| matches!(a, Cv::Token(Token::AtKeyword(n)) if known.iter().any(|k| n.eq_ignore_ascii_case(k)));
            args.next().is_some_and(is) && args.next().is_none()
        }
        // CSS Conditional 5 §2 `named-feature()`.
        Cv::Function(f, args) if f == "named-feature" => {
            let mut args = args.iter().filter(|c| !c.is_ws());
            let known = args.next().is_some_and(|a| a.is_ident("single-axis-scroll-container"));
            known && args.next().is_none()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_flex_items() {
        for (text, supported) in [
            ("min-height: auto", true),
            ("min-height: 10%", true),
            ("min-height: -1px", false),
            ("min-height: none", false),
            ("max-height: none", true),
            ("max-height: calc(1px + 2%)", true),
            ("order: -3", true),
            ("order: 1.5", false),
            ("flex: none", true),
            ("flex: 1 1 0", true),
            ("flex: 2 10em", true),
            ("flex: 1 2 3 4", false),
            ("flex: -1", false),
            ("flex-basis: content", true),
            ("flex-grow: 0.5", true),
            ("flex-grow: 1px", false),
            ("flex-flow: wrap column", true),
            ("flex-flow: wrap nowrap", false),
            ("aspect-ratio: 16 / 9 auto", true),
            ("aspect-ratio: 16 9", false),
        ] {
            assert_eq!(supports_condition(text), supported, "{text}");
        }
    }

    #[test]
    fn sticky_positions_and_named_features() {
        for (text, supported) in [
            ("position: sticky", true),
            ("position: -webkit-sticky", true),
            ("position: fixed", true),
            ("position: stuck", false),
            ("position: sticky fixed", false),
            ("position: 1px", false),
            ("top: 10px", true),
            ("left: calc(1em + 5%)", true),
            ("bottom: auto", true),
            ("right: inherit", true),
            ("top: var(--x)", true),
            ("top: 60", false),
            ("top: 1px 2px", false),
            ("top: min-content", false),
            ("inset: 0", true),
            ("inset: 1px auto 3% 4px", true),
            ("inset: 1px 2px 3px 4px 5px", false),
            ("inset: auto inherit", false),
            ("inset-inline: 1px 2px", true),
            ("inset-inline: 1px 2px 3px", false),
            ("inset-block-start: 1px", true),
            ("inset-block-start: 1px 2px", false),
            ("inset-corner: 1px", false),
            ("named-feature(single-axis-scroll-container)", true),
            ("named-feature(single-axis-scroll-container x)", false),
            ("named-feature(anything)", false),
            ("named-feature()", false),
        ] {
            assert_eq!(supports_condition(text), supported, "{text}");
        }
    }
}
