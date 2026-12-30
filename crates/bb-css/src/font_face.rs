//! `@font-face` rules (CSS Fonts 4 §4): what their descriptors say. Scripts' FontFace objects have
//! the same ones (CSS Font Loading §2).

use crate::parser::serialize_cvs;
use crate::tokenizer::{serialize_tokens, unicode_ranges};
use crate::{parse_component_values, Cv, Declaration, Token};

/// The descriptors that FontFace objects have, too: what they and rules call them, and their
/// initial values.
pub const DESCRIPTORS: [(&str, &str, &str); 11] = [
    ("style", "font-style", "normal"),
    ("weight", "font-weight", "normal"),
    ("width", "font-stretch", "normal"),
    ("unicodeRange", "unicode-range", "U+0-10FFFF"),
    ("featureSettings", "font-feature-settings", "normal"),
    ("variationSettings", "font-variation-settings", "normal"),
    ("display", "font-display", "auto"),
    ("ascentOverride", "ascent-override", "normal"),
    ("descentOverride", "descent-override", "normal"),
    ("lineGapOverride", "line-gap-override", "normal"),
    ("sizeAdjust", "size-adjust", "100%"),
];

/// Values for `DESCRIPTORS`.
pub type Values = [String; 11];

/// An item of the `src` descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Url(String),
    /// An installed font, by its full name or PostScript name.
    Local(String),
}

/// `font-display` (§4.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontDisplay {
    Block,
    Swap,
    Fallback,
    Optional,
}

impl FontDisplay {
    pub fn of(values: &Values) -> FontDisplay {
        match values[6].to_ascii_lowercase().as_str() {
            "swap" => FontDisplay::Swap,
            "fallback" => FontDisplay::Fallback,
            "optional" => FontDisplay::Optional,
            _ => FontDisplay::Block,
        }
    }

    /// How long its text is better not shown than shown in another font, in ms.
    pub fn block_period(self) -> f64 {
        if self == FontDisplay::Block {
            3000.0
        } else {
            100.0
        }
    }

    /// How long after its loading started the font may still replace another, in ms.
    pub fn deadline(self) -> f64 {
        match self {
            FontDisplay::Block | FontDisplay::Swap => f64::INFINITY,
            FontDisplay::Fallback => 3100.0,
            FontDisplay::Optional => 100.0,
        }
    }
}

/// An `@font-face` rule that defines a face.
#[derive(Clone, Debug, PartialEq)]
pub struct FontFace {
    pub family: String,
    pub sources: Vec<Source>,
    pub values: Values,
}

pub fn initial_values() -> Values {
    DESCRIPTORS.map(|d| d.2.to_string())
}

impl FontFace {
    /// The face that a rule with `declarations` defines. None: it lacks a family or a source that
    /// can be used (§4.1). Descriptors that aren't valid are left out.
    pub fn of(declarations: &[Declaration]) -> Option<FontFace> {
        let (mut family, mut sources, mut values) = (None, None, initial_values());
        for d in declarations {
            match d.name.as_str() {
                "font-family" => family = parse_family(&d.value).or(family),
                "src" => sources = parse_sources(&d.value).or(sources),
                name => {
                    let Some(i) = index(name) else { continue };
                    let text = serialize_cvs(&d.value);
                    if let Some(value) = parse_value(i, &text) {
                        values[i] = value;
                    }
                }
            }
        }
        Some(FontFace { family: family?, sources: sources?, values })
    }
}

/// The index in `DESCRIPTORS` of the one that rules call `name`, now (`font-width`) or as they once
/// did.
fn index(name: &str) -> Option<usize> {
    let name = if name == "font-width" { "font-stretch" } else { name };
    DESCRIPTORS.iter().position(|d| d.1 == name)
}

/// A part of `src` as it is serialized: names of `local()` as strings, keywords in lowercase.
fn source_part(c: Cv) -> Cv {
    let Cv::Function(f, args) = c else { return c };
    let f = f.to_ascii_lowercase();
    let lower = |c: Cv| match c {
        Cv::Token(Token::Ident(s)) => Cv::Token(Token::Ident(s.to_ascii_lowercase())),
        c => c,
    };
    let args = match (f.as_str(), parse_family(&args)) {
        ("local", Some(name)) => vec![Cv::Token(Token::String(name))],
        ("format" | "tech", _) => args.into_iter().map(lower).collect(),
        _ => args,
    };
    Cv::Function(f, args)
}

/// Those of a rule's `declarations` that are valid descriptors, as they are serialized.
pub fn valid(declarations: Vec<Declaration>) -> Vec<Declaration> {
    let check = |d: Declaration| match d.name.as_str() {
        "font-family" => parse_family(&d.value).is_some().then_some(d),
        "src" => {
            parse_sources(&d.value)?;
            Some(Declaration { value: d.value.into_iter().map(source_part).collect(), ..d })
        }
        name => {
            let i = index(name)?;
            let value = parse_component_values(&parse_value(i, &serialize_cvs(&d.value))?);
            Some(Declaration { name: DESCRIPTORS[i].1.into(), value, ..d })
        }
    };
    declarations.into_iter().filter_map(check).collect()
}

/// `font-style`, without its angle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Slope {
    #[default]
    Normal,
    Oblique,
    Italic,
}

fn number(s: &str) -> Option<f32> {
    if s.is_empty() || s.ends_with('.') || !s.contains(|c: char| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// A percentage that isn't negative, as a fraction.
pub fn percentage(s: &str) -> Option<f32> {
    number(s.trim().strip_suffix('%')?).filter(|v| *v >= 0.0).map(|v| v / 100.0)
}

/// `font-weight`: a range.
pub fn weight(s: &str) -> Option<(u16, u16)> {
    let one = |w: &str| match w {
        "normal" => Some(400),
        "bold" => Some(700),
        w => number(w).filter(|n| (1.0..=1000.0).contains(n)).map(|n| n.round() as u16),
    };
    range(s, one)
}

/// `font-width`: a range, in percent.
pub fn stretch(s: &str) -> Option<(f32, f32)> {
    let one = |w: &str| {
        Some(match w {
            "ultra-condensed" => 50.0,
            "extra-condensed" => 62.5,
            "condensed" => 75.0,
            "semi-condensed" => 87.5,
            "normal" => 100.0,
            "semi-expanded" => 112.5,
            "expanded" => 125.0,
            "extra-expanded" => 150.0,
            "ultra-expanded" => 200.0,
            w => percentage(w)? * 100.0,
        })
    };
    range(s, one)
}

/// One value, or two that a range is between, in either order (§4.4).
fn range<T: PartialOrd + Copy>(s: &str, one: impl Fn(&str) -> Option<T>) -> Option<(T, T)> {
    let words: Vec<&str> = s.split_ascii_whitespace().collect();
    match words[..] {
        ["auto"] => one("normal").map(|v| (v, v)),
        [w] => one(w).map(|v| (v, v)),
        [a, b] => {
            let (a, b) = (one(a)?, one(b)?);
            Some(if a <= b { (a, b) } else { (b, a) })
        }
        _ => None,
    }
}

/// `font-style`.
pub fn slope(s: &str) -> Option<Slope> {
    let words: Vec<&str> = s.split_ascii_whitespace().collect();
    let angle =
        |a: &&str| a.strip_suffix("deg").and_then(number).is_some_and(|d| (-90.0..=90.0).contains(&d));
    match words[..] {
        ["auto" | "normal"] => Some(Slope::Normal),
        ["italic"] => Some(Slope::Italic),
        ["oblique", ref angles @ ..] if angles.len() <= 2 && angles.iter().all(angle) => Some(Slope::Oblique),
        _ => None,
    }
}

/// `font-feature-settings` or `font-variation-settings`: `normal`, or a list of tags and values.
fn settings(s: &str, features: bool) -> Option<String> {
    if s.trim().eq_ignore_ascii_case("normal") {
        return Some("normal".into());
    }
    let setting = |item: &[Cv]| {
        let mut item = item.iter().filter(|c| !c.is_ws());
        let Some(Cv::Token(Token::String(tag))) = item.next() else { return None };
        if tag.len() != 4 || !tag.bytes().all(|b| (b' '..=b'~').contains(&b)) {
            return None;
        }
        let value = match item.next() {
            None if features => 1.0,
            Some(c) if features && c.is_ident("on") => 1.0,
            Some(c) if features && c.is_ident("off") => 0.0,
            Some(Cv::Token(Token::Number { value, int })) => {
                Some(*value).filter(|v| !features || (*int && *v >= 0.0))?
            }
            _ => return None,
        };
        let tag = crate::cssom::serialize_string(tag);
        let text = if features && value == 1.0 { tag } else { format!("{tag} {value}") };
        item.next().is_none().then_some(text)
    };
    let list: Option<Vec<String>> = parse_component_values(s).split(|c| c.is_comma()).map(setting).collect();
    list.map(|l| l.join(", "))
}

/// The value `text` of descriptor `i` of `DESCRIPTORS`, as it is serialized. None if it isn't one.
pub fn parse_value(i: usize, text: &str) -> Option<String> {
    let v = text.split_ascii_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    let valid = match DESCRIPTORS[i].0 {
        // (§4.4: an angle of 0 is none.)
        "style" if v == "oblique 0deg" => return Some("normal".into()),
        "style" => slope(&v).is_some(),
        "weight" => weight(&v).is_some(),
        "width" => stretch(&v).is_some(),
        "unicodeRange" => {
            let ranges = unicode_ranges(&v)?;
            let tokens = ranges.iter().map(|&(a, b)| serialize_tokens(&[Token::UnicodeRange(a, b)]));
            return Some(tokens.collect::<Vec<_>>().join(", "));
        }
        "display" => matches!(v.as_str(), "auto" | "block" | "swap" | "fallback" | "optional"),
        "featureSettings" => return settings(text, true),
        "variationSettings" => return settings(text, false),
        "sizeAdjust" => percentage(&v).is_some(),
        _ => v == "normal" || percentage(&v).is_some(),
    };
    valid.then_some(v)
}

/// A `<family-name>`: a string, or identifiers that aren't together a CSS-wide keyword or generic
/// family.
pub fn parse_family(value: &[Cv]) -> Option<String> {
    let parts: Vec<&Cv> = value.iter().filter(|c| !c.is_ws()).collect();
    if let [Cv::Token(Token::String(s))] = parts[..] {
        return Some(s.clone());
    }
    let words: Vec<&str> = parts.iter().map(|c| c.ident()).collect::<Option<_>>()?;
    let reserved = [
        "inherit",
        "initial",
        "unset",
        "default",
        "revert",
        "revert-layer",
        "revert-rule",
        "serif",
        "sans-serif",
        "monospace",
        "cursive",
        "fantasy",
        "system-ui",
        "math",
        "ui-serif",
        "ui-sans-serif",
        "ui-monospace",
        "ui-rounded",
    ];
    if let [word] = words[..] {
        if reserved.iter().any(|r| word.eq_ignore_ascii_case(r)) {
            return None;
        }
    }
    (!words.is_empty()).then(|| words.join(" "))
}

/// The items of a `src` descriptor that can be used here (§4.3.1). None if there are none.
pub fn parse_sources(value: &[Cv]) -> Option<Vec<Source>> {
    let sources: Vec<Source> = value.split(|c| c.is_comma()).filter_map(source).collect();
    (!sources.is_empty()).then_some(sources)
}

fn source(item: &[Cv]) -> Option<Source> {
    let mut parts = item.iter().filter(|c| !c.is_ws());
    let url = match parts.next()? {
        Cv::Token(Token::Url(u)) => u.clone(),
        Cv::Function(f, args) if f.eq_ignore_ascii_case("url") => match args.iter().find(|c| !c.is_ws())? {
            Cv::Token(Token::String(s)) => s.clone(),
            _ => return None,
        },
        Cv::Function(f, args) if f.eq_ignore_ascii_case("local") && parts.next().is_none() => {
            return parse_family(args).map(Source::Local);
        }
        _ => return None,
    };
    let mut parts = parts.peekable();
    let function = |c: Option<&&Cv>, name: &str| match c {
        Some(Cv::Function(f, args)) if f.eq_ignore_ascii_case(name) => Some(args.clone()),
        _ => None,
    };
    if let Some(args) = function(parts.peek(), "format") {
        parts.next();
        let args: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
        let format = match args[..] {
            [Cv::Token(Token::String(s))] => {
                // (These strings also say that the font has variations.)
                let s = s.to_ascii_lowercase();
                s.strip_suffix("-variations").filter(|f| *f != "collection").unwrap_or(&s).to_string()
            }
            [Cv::Token(Token::Ident(s))] => s.to_ascii_lowercase(),
            _ => return None,
        };
        // TODO(css-fonts-4 §4.3.2): the font of a collection that a fragment names.
        if !FORMATS.contains(&format.as_str()) {
            return None;
        }
    }
    if let Some(args) = function(parts.peek(), "tech") {
        parts.next();
        if !args.split(|c| c.is_comma()).all(|tech| is_one_of(tech, TECHS)) {
            return None;
        }
    }
    parts.next().is_none().then_some(Source::Url(url))
}

/// The font formats and technologies that there is support for.
const FORMATS: &[&str] = &["woff2", "woff", "truetype", "opentype", "collection"];
const TECHS: &[&str] = &["variations", "features-opentype", "features-aat", "color-sbix", "color-cbdt"];

/// Whether `v` is one of these identifiers.
pub(crate) fn is_one_of(v: &[Cv], known: &[&str]) -> bool {
    let mut words = v.iter().filter(|c| !c.is_ws());
    words.next().is_some_and(|w| known.iter().any(|k| w.is_ident(k))) && words.next().is_none()
}

/// `font-format()` and `font-tech()` in `@supports` (CSS Conditional 4 §2).
pub(crate) fn supports(function: &str, args: &[Cv]) -> bool {
    is_one_of(args, if function == "font-format" { FORMATS } else { TECHS })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(css: &str) -> Option<FontFace> {
        FontFace::of(&crate::parse_declaration_list(css))
    }

    #[test]
    fn descriptors_say_what_a_face_is() {
        let f = face(
            "font-family: My Font; src: url(a.woff2); font-weight: 900 100; font-style: oblique 5deg 10deg;
             unicode-range: U+1E00-1EFF, U+4??; ascent-override: 90%; size-adjust: 110.5%; font-width: condensed;
             font-display: swap; line-gap-override: -1%",
        )
        .unwrap();
        assert_eq!((f.family.as_str(), &f.sources[..]), ("My Font", &[Source::Url("a.woff2".into())][..]));
        let value = |i: usize| f.values[i].as_str();
        assert_eq!((weight(value(1)), slope(value(0))), (Some((100, 900)), Some(Slope::Oblique)));
        assert_eq!((stretch(value(2)), value(3)), (Some((75.0, 75.0)), "U+1E00-1EFF, U+400-4FF"));
        assert_eq!((value(7), value(9), value(10)), ("90%", "normal", "110.5%"));
        assert_eq!(FontDisplay::of(&f.values), FontDisplay::Swap);
        // Values that aren't valid leave what was there.
        let f =
            face("font-family: 'A'; src: local(b); font-weight: bold; font-weight: 0; unicode-range: U+5-1");
        let mut values = initial_values();
        values[1] = "bold".into();
        assert_eq!(f.map(|f| f.values), Some(values));
        // §4.1: both of these are needed.
        assert_eq!(face("font-family: A"), None);
        assert_eq!(face("src: url(a)"), None);
        assert_eq!(face("src: url(a); font-family: serif"), None);
    }

    #[test]
    fn rules_keep_their_valid_descriptors() {
        let valid = |css: &str| {
            let list = valid(crate::parse_declaration_list(css));
            list.iter().map(|d| format!("{}: {};", d.name, serialize_cvs(&d.value))).collect::<String>()
        };
        assert_eq!(
            valid("src: local(My Font), url(a) format(WOFF) tech(Variations), url(b) format(c)"),
            "src: local(\"My Font\"), url(\"a\") format(woff) tech(variations), url(\"b\") format(c);"
        );
        assert_eq!(
            valid(
                "font-width: 125%; font-stretch: -1%; font-feature-settings: 'liga' on, 'smcp' off; color: red;
                 font-variation-settings: 'wght' 1.5; src: url(a) format(nothing); font-style: oblique 0deg"
            ),
            "font-stretch: 125%;font-feature-settings: \"liga\", \"smcp\" 0;\
             font-variation-settings: \"wght\" 1.5;font-style: normal;"
        );
    }

    #[test]
    fn sources_that_cannot_be_used_are_left_out() {
        let sources = |s: &str| parse_sources(&parse_component_values(s));
        let url = |u: &str| Source::Url(u.into());
        assert_eq!(
            sources(
                "url('a.eot?#iefix') format('embedded-opentype'), url(b) format('woff2'), url(c)format(woff) \
                 tech(variations), url(d) format('truetype-variations'), url(e.svg#x) format('svg'), 7,
                 url(f) tech(color-COLRv1), local('G H'), local(I  J), url(k) nonsense"
            ),
            Some(vec![url("b"), url("c"), url("d"), Source::Local("G H".into()), Source::Local("I J".into())])
        );
        assert_eq!(sources("url(x) format('eot')"), None);
        assert_eq!(sources(""), None);
    }
}
