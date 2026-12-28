//! The CSS Object Model's view of style sheets (CSSOM): rules that keep what they need to
//! serialize (CSSOM §6.7 "serialize a CSS rule"), parsing a sheet or a single rule (CSS
//! Syntax §5.3.3, §5.3.5), and serializing identifiers, strings and selectors (CSSOM §2.1,
//! §6.6.1). Hosts turn edited rules back into style sheet text for the cascade.

use crate::parser::{parse_declarations_from, serialize_cvs, Cv, Declaration, RawRule};
use crate::selectors::{
    parse_selector_list_ns, AttrOp, Combinator, Namespaces, PseudoClass, PseudoElement, Selector,
    SelectorList, Simple,
};
use crate::tokenizer::Token;

/// A rule as the CSSOM sees it.
#[derive(Debug, Clone)]
pub enum CssomRule {
    /// CSSStyleRule.
    Style { selectors: SelectorList, declarations: Vec<Declaration> },
    /// CSSMediaRule: the media query list as written, and the rules inside.
    Media { media: String, rules: Vec<CssomRule> },
    /// CSSSupportsRule.
    Supports { condition: String, rules: Vec<CssomRule> },
    /// CSSImportRule.
    Import {
        href: String,
        media: String,
        /// The cascade layer: "" for an anonymous one (`layer`), a name for `layer(name)`.
        layer: Option<String>,
        /// The `supports()` condition, as written.
        supports: Option<String>,
    },
    /// CSSFontFaceRule.
    FontFace { declarations: Vec<Declaration> },
    /// CSSNamespaceRule: the prefix ("" for the default namespace) and the namespace.
    Namespace { prefix: String, uri: String },
    /// CSSPageRule (CSS Paged Media §4.1): the page selectors, serialized, and declarations.
    Page { selector: String, declarations: Vec<Declaration> },
    /// CSSKeyframesRule (CSS Animations §6.2): the animation's name and its keyframes.
    Keyframes { name: String, rules: Vec<CssomRule> },
    /// CSSKeyframeRule: the keyframe selectors, serialized ("from" as 0%, "to" as 100%),
    /// and its declarations.
    Keyframe { key_text: String, declarations: Vec<Declaration> },
    /// Another grouping at-rule (`@layer` with a block, `@container`, `@scope`,
    /// `@starting-style`): its name, prelude and the rules inside.
    Group { name: String, prelude: String, rules: Vec<CssomRule> },
    /// Another known at-rule (keyframes, page, namespace, a `@layer` statement, …), kept
    /// as written.
    Other { name: String, text: String },
}

impl CssomRule {
    /// The rule's CSSRule type constant (CSSOM §6.4.2), 0 for the ones without one.
    pub fn type_number(&self) -> u16 {
        match self {
            CssomRule::Style { .. } => 1,
            CssomRule::Import { .. } => 3,
            CssomRule::Media { .. } => 4,
            CssomRule::FontFace { .. } => 5,
            CssomRule::Supports { .. } => 12,
            CssomRule::Namespace { .. } => 10,
            CssomRule::Keyframes { .. } => 7,
            CssomRule::Page { .. } => 6,
            CssomRule::Keyframe { .. } => 8,
            CssomRule::Group { .. } => 0,
            CssomRule::Other { name, .. } => match name.as_str() {
                "page" => 6,
                "keyframes" => 7,
                "counter-style" => 11,
                "font-feature-values" => 14,
                _ => 0,
            },
        }
    }

    /// The child rules of a grouping rule.
    pub fn children(&self) -> Option<&Vec<CssomRule>> {
        match self {
            CssomRule::Media { rules, .. }
            | CssomRule::Supports { rules, .. }
            | CssomRule::Group { rules, .. }
            | CssomRule::Keyframes { rules, .. } => Some(rules),
            _ => None,
        }
    }

    pub fn children_mut(&mut self) -> Option<&mut Vec<CssomRule>> {
        match self {
            CssomRule::Media { rules, .. }
            | CssomRule::Supports { rules, .. }
            | CssomRule::Group { rules, .. }
            | CssomRule::Keyframes { rules, .. } => Some(rules),
            _ => None,
        }
    }

    /// The at-rule's name ("" for a style rule).
    pub fn name(&self) -> &str {
        match self {
            CssomRule::Style { .. } => "",
            CssomRule::Media { .. } => "media",
            CssomRule::Supports { .. } => "supports",
            CssomRule::Import { .. } => "import",
            CssomRule::FontFace { .. } => "font-face",
            CssomRule::Namespace { .. } => "namespace",
            CssomRule::Keyframes { .. } => "keyframes",
            CssomRule::Page { .. } => "page",
            CssomRule::Keyframe { .. } => "",
            CssomRule::Group { name, .. } | CssomRule::Other { name, .. } => name,
        }
    }
}

fn prelude_text(cvs: &[Cv]) -> String {
    serialize_cvs(cvs).split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

fn convert(raw: RawRule, depth: usize, ns: &Namespaces) -> Option<CssomRule> {
    if depth > 32 {
        return None;
    }
    Some(match raw {
        RawRule::Qualified { prelude, block } => {
            let selectors = parse_selector_list_ns(&prelude, ns)?;
            CssomRule::Style { selectors, declarations: parse_declarations_from(&block) }
        }
        RawRule::At { name, prelude, block } => match name.as_str() {
            "media" => CssomRule::Media {
                media: serialize_media(&prelude_text(&prelude)),
                rules: children(block?, depth, ns),
            },
            "supports" => {
                CssomRule::Supports { condition: prelude_text(&prelude), rules: children(block?, depth, ns) }
            }
            "font-face" => CssomRule::FontFace {
                declarations: crate::font_face::valid(parse_declarations_from(&block?)),
            },
            "import" => {
                if block.is_some() {
                    return None;
                }
                let mut it = prelude.iter().skip_while(|c| c.is_ws());
                let href = match it.next()? {
                    Cv::Token(Token::String(s)) | Cv::Token(Token::Url(s)) => s.clone(),
                    Cv::Function(f, args) if f.eq_ignore_ascii_case("url") => {
                        args.iter().find_map(|a| match a {
                            Cv::Token(Token::String(s)) => Some(s.clone()),
                            _ => None,
                        })?
                    }
                    _ => return None,
                };
                // CSS Cascade 5 §6.4.1: `[ layer | layer(<layer-name>) ]? supports(…)?
                // <media-query-list>?`. An invalid layer() stays in the media query list
                // (which makes that query "not all").
                let rest: Vec<Cv> = it.cloned().collect();
                let mut i = 0;
                let skip_ws = |i: &mut usize| {
                    while rest.get(*i).is_some_and(|c| c.is_ws()) {
                        *i += 1;
                    }
                };
                skip_ws(&mut i);
                let mut layer = None;
                match rest.get(i) {
                    Some(c) if c.is_ident("layer") => {
                        layer = Some(String::new());
                        i += 1;
                    }
                    Some(Cv::Function(f, args)) if f.eq_ignore_ascii_case("layer") => {
                        if let Some(name) = layer_name(args) {
                            layer = Some(name);
                            i += 1;
                        }
                    }
                    _ => {}
                }
                skip_ws(&mut i);
                let mut supports = None;
                if layer.is_some() || i == 0 || rest[..i].iter().all(|c| c.is_ws()) {
                    if let Some(Cv::Function(f, args)) = rest.get(i) {
                        if f.eq_ignore_ascii_case("supports") {
                            supports = Some(prelude_text(args));
                            i += 1;
                        }
                    }
                }
                let media = serialize_media(&prelude_text(&rest[i.min(rest.len())..]));
                CssomRule::Import { href, media, layer, supports }
            }
            // @charset is not a rule the CSSOM keeps (CSS Syntax §5.3.3).
            "charset" => return None,
            // CSS Namespaces §3: `@namespace <prefix>? [<string> | <url>];`
            "namespace" => {
                if block.is_some() {
                    return None;
                }
                let (prefix, uri) = crate::parser::namespace_rule(&prelude)?;
                CssomRule::Namespace { prefix, uri }
            }
            "starting-style" if !prelude.iter().all(|c| c.is_ws()) => return None,
            "layer" | "container" | "scope" | "starting-style" if block.is_some() => {
                CssomRule::Group { prelude: prelude_text(&prelude), rules: children(block?, depth, ns), name }
            }
            // CSS Animations §3: `@keyframes <keyframes-name> { <keyframe rules> }`.
            "keyframes" => {
                let block = block?;
                let name = keyframes_name(&prelude)?;
                let rules = crate::parser::raw_block_rules(&block).into_iter().filter_map(keyframe).collect();
                CssomRule::Keyframes { name, rules }
            }
            "page" => CssomRule::Page {
                selector: page_selectors(&prelude)?,
                declarations: parse_declarations_from(&block?),
            },
            "layer"
            | "counter-style"
            | "property"
            | "font-feature-values"
            | "font-palette-values"
            | "view-transition"
            | "position-try" => {
                let mut text = format!("@{name}");
                let p = prelude_text(&prelude);
                if !p.is_empty() {
                    text.push(' ');
                    text.push_str(&p);
                }
                match block {
                    Some(b) => {
                        let inner = serialize_cvs(&b);
                        let inner = inner.trim();
                        if inner.is_empty() {
                            text.push_str(" { }");
                        } else {
                            text.push_str(" { ");
                            text.push_str(inner);
                            text.push_str(" }");
                        }
                    }
                    None => text.push(';'),
                }
                CssomRule::Other { name, text }
            }
            // Unknown at-rules are invalid (CSS Syntax §9).
            _ => return None,
        },
    })
}

/// CSS Cascade 5 §6.4.1 `<layer-name>`: identifiers joined by "." with no whitespace.
fn layer_name(args: &[Cv]) -> Option<String> {
    let items: Vec<&Cv> = args.iter().collect();
    let start = items.iter().position(|c| !c.is_ws())?;
    let end = items.iter().rposition(|c| !c.is_ws())? + 1;
    let mut out = String::new();
    for (k, c) in items[start..end].iter().enumerate() {
        match c {
            Cv::Token(Token::Ident(n)) if k % 2 == 0 => out.push_str(&serialize_ident(n)),
            c if k % 2 == 1 && c.is_delim('.') => out.push('.'),
            _ => return None,
        }
    }
    (!out.is_empty() && !out.ends_with('.')).then_some(out)
}

/// The queries of a media query list's text, each serialized (CSSOM §4.2 "serialize a
/// media query" for the common forms: lowercase, single spaces, "(feature: value)", no
/// leading "all and"); an invalid query is "not all".
pub fn media_queries(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in text.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    out.push(cur);
    if out.len() == 1 && out[0].trim().is_empty() {
        return Vec::new();
    }
    out.into_iter().map(|q| serialize_query(&q)).collect()
}

/// One media query, serialized ("not all" when invalid).
pub fn serialize_query(q: &str) -> String {
    if !crate::media::query_is_valid(q) {
        return "not all".to_string();
    }
    let q = q.to_ascii_lowercase();
    let mut s = q.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
    for (a, b) in [("( ", "("), (" )", ")"), (" :", ":")] {
        while s.contains(a) {
            s = s.replace(a, b);
        }
    }
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == ':' && chars.peek() != Some(&' ') {
            out.push(' ');
        }
    }
    match out.strip_prefix("all and ") {
        Some(rest) => rest.to_string(),
        None => out,
    }
}

/// A media query list's text, serialized (CSSOM §4.2).
pub fn serialize_media(text: &str) -> String {
    media_queries(text).join(", ")
}

/// A keyframe rule inside `@keyframes` (CSS Animations §3.1).
fn keyframe(raw: RawRule) -> Option<CssomRule> {
    match raw {
        RawRule::Qualified { prelude, block } => Some(CssomRule::Keyframe {
            key_text: key_selectors(&prelude)?,
            declarations: keyframe_declarations(&block),
        }),
        RawRule::At { .. } => None,
    }
}

/// `<keyframes-name>` (CSS Animations §3): a string or custom identifier.
pub(crate) fn keyframes_name(prelude: &[Cv]) -> Option<String> {
    let items: Vec<&Cv> = prelude.iter().filter(|c| !c.is_ws()).collect();
    match items.as_slice() {
        [Cv::Token(Token::Ident(n))]
            if !matches!(
                n.to_ascii_lowercase().as_str(),
                "none" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default"
            ) =>
        {
            Some(n.clone())
        }
        [Cv::Token(Token::String(s))] if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// The declarations of a keyframe rule: none are important, and those of animations are only the
/// ones that are about keyframes (CSS Animations 2 §3).
pub(crate) fn keyframe_declarations(block: &[Cv]) -> Vec<Declaration> {
    let mut all = parse_declarations_from(block);
    all.retain(|d| {
        let name = d.name.strip_prefix("-webkit-").unwrap_or(&d.name);
        let own = ["animation-timing-function", "animation-composition"].contains(&name);
        !d.important && (own || !name.starts_with("animation"))
    });
    all
}

/// CSS Animations §3.1 `<keyframe-selector>#`, in percent.
fn key_percentages(cvs: &[Cv]) -> Option<Vec<f32>> {
    cvs.split(|c| c.is_comma())
        .map(|part| {
            let items: Vec<&Cv> = part.iter().filter(|c| !c.is_ws()).collect();
            match items.as_slice() {
                [Cv::Token(Token::Ident(i))] if i.eq_ignore_ascii_case("from") => Some(0.0),
                [Cv::Token(Token::Ident(i))] if i.eq_ignore_ascii_case("to") => Some(100.0),
                [Cv::Token(Token::Percentage(p))] if (0.0..=100.0).contains(p) => Some(*p),
                _ => None,
            }
        })
        .collect()
}

/// The same as offsets, from 0 to 1.
pub(crate) fn key_offsets(cvs: &[Cv]) -> Option<Vec<f64>> {
    // (Token values are single precision: 0.42 is meant to be 0.42.)
    let exact = |p: f32| p.to_string().parse::<f64>().unwrap_or(p.into()) / 100.0;
    Some(key_percentages(cvs)?.into_iter().map(exact).collect())
}

/// The same serialized: "from" is 0% and "to" 100%.
fn key_selectors(cvs: &[Cv]) -> Option<String> {
    let all = key_percentages(cvs)?;
    Some(all.into_iter().map(|p| format!("{}%", crate::tokenizer::fmt_num(p))).collect::<Vec<_>>().join(", "))
}

/// CSS Paged Media §4.1 `<page-selector-list>`, serialized: each selector is an optional
/// page name and pseudo-pages (`:left`, `:right`, `:first`, `:blank`, lowercased) with no
/// whitespace between them.
fn page_selectors(cvs: &[Cv]) -> Option<String> {
    if cvs.iter().all(|c| c.is_ws()) {
        return Some(String::new());
    }
    let mut out = Vec::new();
    for part in cvs.split(|c| c.is_comma()) {
        let start = part.iter().position(|c| !c.is_ws())?;
        let end = part.iter().rposition(|c| !c.is_ws())? + 1;
        let items = &part[start..end];
        let mut s = String::new();
        let mut i = 0;
        if let Some(Cv::Token(Token::Ident(name))) = items.first() {
            s.push_str(&serialize_ident(name));
            i = 1;
        }
        while i < items.len() {
            let (Cv::Token(Token::Colon), Some(Cv::Token(Token::Ident(p)))) = (&items[i], items.get(i + 1))
            else {
                return None;
            };
            let p = p.to_ascii_lowercase();
            if !matches!(p.as_str(), "left" | "right" | "first" | "blank") {
                return None;
            }
            s.push(':');
            s.push_str(&p);
            i += 2;
        }
        if s.is_empty() {
            return None;
        }
        out.push(s);
    }
    Some(out.join(", "))
}

/// A page selector list's text, serialized, or None when it's invalid.
pub fn parse_page_selectors(text: &str) -> Option<String> {
    page_selectors(&crate::parser::parse_component_values(text))
}

/// A keyframe selector list's text, serialized, or None when it's invalid.
pub fn parse_key_text(text: &str) -> Option<String> {
    key_selectors(&crate::parser::parse_component_values(text))
}

/// CSS Animations §6.2 appendRule(): one keyframe rule.
pub fn parse_keyframe(text: &str) -> Option<CssomRule> {
    keyframe(crate::parser::raw_single_rule(text)?)
}

fn children(block: Vec<Cv>, depth: usize, ns: &Namespaces) -> Vec<CssomRule> {
    crate::parser::raw_block_rules(&block).into_iter().filter_map(|r| convert(r, depth + 1, ns)).collect()
}

/// CSS Syntax §5.3.3 "parse a stylesheet", as the CSSOM's rules (invalid rules dropped).
pub fn parse_sheet(css: &str) -> Vec<CssomRule> {
    let raw = crate::parser::raw_rules(css, true);
    let ns = crate::parser::sheet_namespaces(&raw);
    raw.into_iter().filter_map(|r| convert(r, 0, &ns)).collect()
}

/// The namespaces a sheet's rules declare (its @namespace rules, which come first).
pub fn namespaces_of(rules: &[CssomRule]) -> Namespaces {
    let mut ns = Namespaces::default();
    for r in rules {
        if let CssomRule::Namespace { prefix, uri } = r {
            ns.declare(prefix.clone(), uri.clone());
        }
    }
    ns
}

/// A selector list's text in a sheet that declares `ns`, or None when it's invalid.
pub fn parse_selectors(text: &str, ns: &Namespaces) -> Option<SelectorList> {
    parse_selector_list_ns(&crate::parser::parse_component_values(text), ns)
}

/// CSSOM §6.3 "parse a CSS rule" (CSS Syntax §5.3.5 "parse a rule"): exactly one valid rule,
/// with only whitespace around it.
pub fn parse_rule(text: &str) -> Option<CssomRule> {
    parse_rule_ns(text, &Namespaces::default())
}

/// `parse_rule` in a sheet that declares `ns`.
pub fn parse_rule_ns(text: &str, ns: &Namespaces) -> Option<CssomRule> {
    convert(crate::parser::raw_single_rule(text)?, 0, ns)
}

/// CSSOM §6.6.1 "serialize a CSS declaration block".
pub fn serialize_declarations(ds: &[Declaration]) -> String {
    ds.iter()
        .map(|d| {
            let v = serialize_cvs(&d.value);
            if d.important {
                format!("{}: {} !important;", d.name, v)
            } else {
                format!("{}: {};", d.name, v)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// CSSOM §6.7 "serialize a CSS rule".
pub fn serialize_rule(rule: &CssomRule) -> String {
    match rule {
        CssomRule::Style { selectors, declarations } => {
            let block = serialize_declarations(declarations);
            if block.is_empty() {
                format!("{} {{ }}", serialize_selector_list(selectors))
            } else {
                format!("{} {{ {block} }}", serialize_selector_list(selectors))
            }
        }
        CssomRule::Media { media, rules } => grouping(&format!("@media {media}"), rules),
        CssomRule::Supports { condition, rules } => grouping(&format!("@supports {condition}"), rules),
        CssomRule::Page { selector, declarations } => {
            let block = serialize_declarations(declarations);
            let head = if selector.is_empty() { "@page".to_string() } else { format!("@page {selector}") };
            if block.is_empty() {
                format!("{head} {{ }}")
            } else {
                format!("{head} {{ {block} }}")
            }
        }
        CssomRule::Keyframes { name, rules } => {
            let name = if name.is_empty() { "\"\"".to_string() } else { serialize_ident(name) };
            grouping(&format!("@keyframes {name}"), rules)
        }
        CssomRule::Keyframe { key_text, declarations } => {
            let block = serialize_declarations(declarations);
            if block.is_empty() {
                format!("{key_text} {{ }}")
            } else {
                format!("{key_text} {{ {block} }}")
            }
        }
        CssomRule::Group { name, prelude, rules } if prelude.is_empty() => {
            grouping(&format!("@{name}"), rules)
        }
        CssomRule::Group { name, prelude, rules } => grouping(&format!("@{name} {prelude}"), rules),
        CssomRule::Import { href, media, layer, supports } => {
            let mut s = format!("@import url({})", serialize_string(href));
            match layer.as_deref() {
                Some("") => s.push_str(" layer"),
                Some(name) => s.push_str(&format!(" layer({name})")),
                None => {}
            }
            if let Some(cond) = supports {
                s.push_str(&format!(" supports({cond})"));
            }
            if !media.is_empty() {
                s.push(' ');
                s.push_str(media);
            }
            s.push(';');
            s
        }
        CssomRule::FontFace { declarations } => {
            let block = serialize_declarations(declarations);
            if block.is_empty() {
                "@font-face { }".to_string()
            } else {
                format!("@font-face {{ {block} }}")
            }
        }
        CssomRule::Namespace { prefix, uri } if prefix.is_empty() => {
            format!("@namespace url({});", serialize_string(uri))
        }
        CssomRule::Namespace { prefix, uri } => {
            format!("@namespace {} url({});", serialize_ident(prefix), serialize_string(uri))
        }
        CssomRule::Other { text, .. } => text.clone(),
    }
}

fn grouping(head: &str, rules: &[CssomRule]) -> String {
    let mut s = format!("{head} {{\n");
    for r in rules {
        s.push_str("  ");
        s.push_str(&serialize_rule(r));
        s.push('\n');
    }
    s.push('}');
    s
}

/// `css` with each `url()` made absolute by `resolve` (for a sheet whose base URL isn't its
/// document's, such as a constructed sheet's: CSSOM §6.1.2 `baseURL`).
pub fn absolutize_urls(css: &str, resolve: &dyn Fn(&str) -> Option<String>) -> String {
    let mut tokens = crate::tokenizer::Tokenizer::new(css).tokenize();
    absolutize(&mut tokens, resolve);
    crate::tokenizer::serialize_tokens(&tokens)
}

/// `absolutize_urls` for tokens.
pub(crate) fn absolutize(tokens: &mut [Token], resolve: &dyn Fn(&str) -> Option<String>) {
    for i in 0..tokens.len() {
        match &tokens[i] {
            Token::Url(u) => {
                if let Some(r) = resolve(u) {
                    tokens[i] = Token::Url(r);
                }
            }
            Token::Function(f) if f.eq_ignore_ascii_case("url") => {
                let mut j = i + 1;
                while matches!(tokens.get(j), Some(Token::Whitespace)) {
                    j += 1;
                }
                if let Some(Token::String(s)) = tokens.get(j) {
                    if let Some(r) = resolve(s) {
                        tokens[j] = Token::String(r);
                    }
                }
            }
            _ => {}
        }
    }
}

/// A whole sheet's text, for the cascade.
pub fn serialize_sheet(rules: &[CssomRule]) -> String {
    rules.iter().map(serialize_rule).collect::<Vec<_>>().join("\n")
}

/// CSSOM §2.1 "serialize an identifier".
pub fn serialize_ident(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let code = c as u32;
        if c == '\0' {
            out.push('\u{FFFD}');
        } else if (1..=0x1F).contains(&code)
            || code == 0x7F
            || (i == 0 && c.is_ascii_digit())
            || (i == 1 && c.is_ascii_digit() && chars[0] == '-')
        {
            out.push_str(&format!("\\{code:x} "));
        } else if i == 0 && c == '-' && chars.len() == 1 {
            out.push_str("\\-");
        } else if code >= 0x80 || c == '-' || c == '_' || c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    out
}

/// CSSOM §2.1 "serialize a string".
pub fn serialize_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        let code = c as u32;
        if c == '\0' {
            out.push('\u{FFFD}');
        } else if (1..=0x1F).contains(&code) || code == 0x7F {
            out.push_str(&format!("\\{code:x} "));
        } else if c == '"' || c == '\\' {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out.push('"');
    out
}

/// CSSOM §6.6.1 "serialize a group of selectors".
pub fn serialize_selector_list(list: &SelectorList) -> String {
    list.iter().map(serialize_selector).collect::<Vec<_>>().join(", ")
}

fn serialize_selector(sel: &Selector) -> String {
    // Stored right to left; a relative selector (in :has()) ends with an empty compound.
    let mut out = String::new();
    let n = sel.compounds.len();
    for i in (0..n).rev() {
        let compound = &sel.compounds[i];
        if compound.is_empty() && i == n - 1 {
            // The relative anchor: only a child combinator shows.
            if let Some(Combinator::Child) = sel.combinators.get(i - 1) {
                out.push_str("> ");
            }
            continue;
        }
        if i < n - 1 && !(sel.compounds[n - 1].is_empty() && i == n - 2) {
            match sel.combinators[i] {
                Combinator::Descendant => out.push(' '),
                Combinator::Child => out.push_str(" > "),
                Combinator::NextSibling => out.push_str(" + "),
                Combinator::SubsequentSibling => out.push_str(" ~ "),
                Combinator::Slotted => {
                    out.push_str("::slotted(");
                    out.push_str(&serialize_compound(compound));
                    out.push(')');
                    continue;
                }
            }
        }
        // An implicit `*` before a pseudo-element stays out.
        if i == 0
            && sel.pseudo_element.is_some()
            && compound.iter().all(|s| matches!(s, Simple::Universal | Simple::DefaultNamespace(_)))
        {
            continue;
        }
        out.push_str(&serialize_compound(compound));
    }
    if let Some(pe) = &sel.pseudo_element {
        out.push_str(match pe {
            PseudoElement::Before => "::before",
            PseudoElement::After => "::after",
            PseudoElement::Marker => "::marker",
            PseudoElement::FirstLine => "::first-line",
            PseudoElement::FirstLetter => "::first-letter",
            PseudoElement::Selection => "::selection",
            PseudoElement::Placeholder => "::placeholder",
        });
    }
    out
}

fn serialize_compound(c: &[Simple]) -> String {
    let mut out = String::new();
    // An explicit namespace prefix (CSSOM §6.6.1 "serialize a simple selector").
    let prefix = c.iter().find_map(|s| match s {
        Simple::NoNamespace => Some(String::new()),
        Simple::Namespace(p, _) => Some(serialize_ident(p)),
        Simple::AnyNamespace => Some("*".to_string()),
        _ => None,
    });
    let alone = c.iter().filter(|s| !matches!(s, Simple::DefaultNamespace(_))).count() == 1;
    for s in c {
        match s {
            Simple::Universal => {
                // An implicit universal selector before other simple selectors stays out.
                if let Some(p) = &prefix {
                    out.push_str(p);
                    out.push('|');
                }
                if alone || prefix.is_some() {
                    out.push('*');
                }
            }
            Simple::NoNamespace
            | Simple::Namespace(..)
            | Simple::AnyNamespace
            | Simple::DefaultNamespace(_) => {}
            Simple::Type(t) => {
                if let Some(p) = &prefix {
                    out.push_str(p);
                    out.push('|');
                }
                out.push_str(&serialize_ident(t));
            }
            Simple::Id(id) => {
                out.push('#');
                out.push_str(&serialize_ident(id));
            }
            Simple::Class(cl) => {
                out.push('.');
                out.push_str(&serialize_ident(cl));
            }
            Simple::Attr { name, op, value, case_insensitive } => {
                out.push('[');
                out.push_str(&serialize_ident(name));
                let op = match op {
                    AttrOp::Exists => None,
                    AttrOp::Eq => Some("="),
                    AttrOp::Includes => Some("~="),
                    AttrOp::Dash => Some("|="),
                    AttrOp::Prefix => Some("^="),
                    AttrOp::Suffix => Some("$="),
                    AttrOp::Substring => Some("*="),
                };
                if let Some(op) = op {
                    out.push_str(op);
                    out.push_str(&serialize_string(value));
                    match case_insensitive {
                        Some(true) => out.push_str(" i"),
                        Some(false) => out.push_str(" s"),
                        None => {}
                    }
                }
                out.push(']');
            }
            Simple::Pseudo(p) => out.push_str(&serialize_pseudo(p)),
        }
    }
    out
}

/// CSSOM §6.6.1 "serialize the <an+b> notation" inside a pseudo-class.
fn anb(a: i32, b: i32) -> String {
    if a == 0 {
        return b.to_string();
    }
    let mut s = match a {
        1 => "n".to_string(),
        -1 => "-n".to_string(),
        _ => format!("{a}n"),
    };
    if b > 0 {
        s.push_str(&format!("+{b}"));
    } else if b < 0 {
        s.push_str(&b.to_string());
    }
    s
}

fn serialize_pseudo(p: &PseudoClass) -> String {
    use PseudoClass as P;
    let plain = |s: &str| format!(":{s}");
    match p {
        P::Root => plain("root"),
        P::Empty => plain("empty"),
        P::FirstChild => plain("first-child"),
        P::LastChild => plain("last-child"),
        P::OnlyChild => plain("only-child"),
        P::FirstOfType => plain("first-of-type"),
        P::LastOfType => plain("last-of-type"),
        P::OnlyOfType => plain("only-of-type"),
        P::NthChild(a, b) => format!(":nth-child({})", anb(*a, *b)),
        P::NthLastChild(a, b) => format!(":nth-last-child({})", anb(*a, *b)),
        P::NthOfType(a, b) => format!(":nth-of-type({})", anb(*a, *b)),
        P::NthLastOfType(a, b) => format!(":nth-last-of-type({})", anb(*a, *b)),
        P::Not(l) => format!(":not({})", serialize_selector_list(l)),
        P::Is(l) => format!(":is({})", serialize_selector_list(l)),
        P::Where(l) => format!(":where({})", serialize_selector_list(l)),
        P::Has(l) => format!(":has({})", serialize_selector_list(l)),
        P::Lang(l) => format!(":lang({})", serialize_ident(l)),
        P::Dir(d) => format!(
            ":dir({})",
            match d {
                Some(true) => "rtl",
                Some(false) => "ltr",
                None => "auto",
            }
        ),
        P::Heading(levels) if levels.is_empty() => plain("heading"),
        P::Heading(levels) => {
            format!(":heading({})", levels.iter().map(u32::to_string).collect::<Vec<_>>().join(", "))
        }
        P::Link => plain("link"),
        P::AnyLink => plain("any-link"),
        P::Visited => plain("visited"),
        P::Hover => plain("hover"),
        P::Active => plain("active"),
        P::Focus => plain("focus"),
        P::FocusVisible => plain("focus-visible"),
        P::FocusWithin => plain("focus-within"),
        P::Fullscreen => plain("fullscreen"),
        P::PopoverOpen => plain("popover-open"),
        P::Modal => plain("modal"),
        P::Target => plain("target"),
        P::Checked => plain("checked"),
        P::Disabled => plain("disabled"),
        P::Enabled => plain("enabled"),
        P::Required => plain("required"),
        P::Optional => plain("optional"),
        P::ReadOnly => plain("read-only"),
        P::ReadWrite => plain("read-write"),
        P::PlaceholderShown => plain("placeholder-shown"),
        P::Default => plain("default"),
        P::Indeterminate => plain("indeterminate"),
        P::Defined => plain("defined"),
        P::Scope => plain("scope"),
        P::Valid => plain("valid"),
        P::Invalid => plain("invalid"),
        P::InRange => plain("in-range"),
        P::OutOfRange => plain("out-of-range"),
        P::Host(None) => plain("host"),
        P::Host(Some(l)) => format!(":host({})", serialize_selector_list(l)),
        P::HostContext(l) => format!(":host-context({})", serialize_selector_list(l)),
        P::State(s) => format!(":state({})", serialize_ident(s)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(css: &str) -> String {
        serialize_sheet(&parse_sheet(css))
    }

    #[test]
    fn rules_serialize() {
        assert_eq!(
            round("div>p.a , #x  ~ span{color:red;margin:0 !important}"),
            "div > p.a, #x ~ span { color: red; margin: 0 !important; }"
        );
        assert_eq!(round("@media screen {a{}}"), "@media screen {\n  a { }\n}");
        assert_eq!(round("@import 'x.css' print;"), "@import url(\"x.css\") print;");
        assert_eq!(
            round("[data-x=\"a b\" i]:nth-child(2n+1)::before{}"),
            "[data-x=\"a b\" i]:nth-child(2n+1)::before { }"
        );
        assert_eq!(round("li:not(.a, .b){}"), "li:not(.a, .b) { }");
        assert!(parse_rule("a {} b {}").is_none());
        assert!(parse_rule("  p { color: blue } ").is_some());
        assert_eq!(serialize_ident("1a"), "\\31 a");
        assert_eq!(
            round("@keyframes spin { FROM { color: red } 50%, to { color: blue } bad {} }"),
            "@keyframes spin {\n  0% { color: red; }\n  50%, 100% { color: blue; }\n}"
        );
        assert!(parse_rule("@keyframes none {}").is_none());
        assert_eq!(round("@page {}"), "@page { }");
        assert_eq!(round("@import 'a' layer;"), "@import url(\"a\") layer;");
        assert_eq!(
            round("@import 'a' layer(x.y) supports(display: grid) screen;"),
            "@import url(\"a\") layer(x.y) supports(display: grid) screen;"
        );
        assert_eq!(round("@import 'a' layer(x y) screen, print;"), "@import url(\"a\") not all, print;");
        assert_eq!(
            round("@namespace s url(svg); s|a, *|b, |c, s|* {}"),
            "@namespace s url(\"svg\");\ns|a, b, |c, s|* { }"
        );
        assert_eq!(
            round("@namespace url(d); @namespace dd url(d); dd|e, *|e, *|*, e {}"),
            "@namespace url(\"d\");\n@namespace dd url(\"d\");\ne, *|e, *|*, e { }"
        );
        // An undeclared prefix, or @namespace after a style rule, makes the selector invalid.
        assert_eq!(round("x|a {} b {}"), "b { }");
        assert_eq!(
            round("@page Named:First , :left { margin: 1in }"),
            "@page Named:first, :left { margin: 1in; }"
        );
        assert!(parse_page_selectors("named :first").is_none());
        assert!(parse_page_selectors(":nope").is_none());
        let abs = |u: &str| Some(format!("https://x.test/{u}"));
        assert_eq!(
            absolutize_urls("a { b: url(p.png) url( \"q.png\") }", &abs),
            "a { b: url(\"https://x.test/p.png\") url( \"https://x.test/q.png\") }"
        );
    }
}
