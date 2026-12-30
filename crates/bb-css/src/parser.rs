//! CSS Syntax Level 3 §5 parsing: component values, rules, declarations,
//! and BannedBrowser's stylesheet object model.

use std::rc::Rc;

use crate::media::MediaQueryList;
use crate::selectors::{
    parse_nested_selector_list, parse_selector_list_ns, Namespaces, Parent, SelectorList,
};
use crate::tokenizer::{Token, Tokenizer};

/// A component value (CSS Syntax §5.?): a preserved token, a function or a block.
#[derive(Debug, Clone, PartialEq)]
pub enum Cv {
    Token(Token),
    Function(String, Vec<Cv>),
    /// A simple block; `char` is the opening bracket (`[`, `(`, `{`).
    Block(char, Vec<Cv>),
}

impl Cv {
    pub fn is_ws(&self) -> bool {
        matches!(self, Cv::Token(Token::Whitespace))
    }
    pub fn ident(&self) -> Option<&str> {
        match self {
            Cv::Token(Token::Ident(s)) => Some(s),
            _ => None,
        }
    }
    pub fn is_ident(&self, s: &str) -> bool {
        self.ident().is_some_and(|i| i.eq_ignore_ascii_case(s))
    }
    pub fn is_comma(&self) -> bool {
        matches!(self, Cv::Token(Token::Comma))
    }
    pub fn is_delim(&self, c: char) -> bool {
        matches!(self, Cv::Token(Token::Delim(d)) if *d == c)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    /// Lowercased property name (custom properties keep their case).
    pub name: String,
    pub value: Vec<Cv>,
    pub important: bool,
}

#[derive(Debug, Clone)]
pub struct StyleRule {
    pub selectors: SelectorList,
    /// Those before any rule in it.
    pub declarations: Vec<Declaration>,
    /// The rules in it (CSS Nesting §3), whose `&`s mean `selectors`.
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone)]
pub enum Rule {
    Style(StyleRule),
    /// Declarations in a style rule after a rule, or in a group rule in it: for just what the style
    /// rule is for (CSS Nesting §3.5 "nested declarations rules").
    Declarations(Vec<Declaration>),
    Media {
        query: MediaQueryList,
        rules: Vec<Rule>,
    },
    Supports {
        supported: bool,
        rules: Vec<Rule>,
    },
    Import {
        url: String,
        media: MediaQueryList,
        /// The cascade layer that what it imports is in, if any: none of the names for an anonymous one.
        layer: Option<LayerName>,
        /// Its `supports()` condition holds, if it has one.
        supported: bool,
    },
    FontFace(Vec<Declaration>),
    /// An `@layer` block (CSS Cascade 5 §6.4.4.1): with none of the names, of an anonymous layer.
    Layer {
        name: LayerName,
        rules: Vec<Rule>,
    },
    /// An `@layer` statement, which only declares layers (§6.4.4.2).
    Layers(Vec<LayerName>),
    Keyframes(Rc<Keyframes>),
    /// `@starting-style` (CSS Transitions 2 §3.3).
    StartingStyle(Vec<Rule>),
}

/// The names of a cascade layer and those around it, as far as a rule names them, the outermost first
/// (CSS Cascade 5 §6.4.2 `<layer-name>`).
pub type LayerName = Vec<String>;

/// An `@keyframes` rule (CSS Animations §3).
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframes {
    pub name: String,
    pub frames: Vec<KeyframeRule>,
}

/// A rule in `@keyframes`.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframeRule {
    /// What it is for, from 0 to 1.
    pub offsets: Vec<f64>,
    pub declarations: Vec<Declaration>,
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    /// Scripts may not know what is in it: it isn't origin-clean (CSSOM §6.1).
    pub hidden: bool,
}

impl Stylesheet {
    pub fn parse(css: &str) -> Stylesheet {
        Self::from_tokens(Tokenizer::new(css).tokenize())
    }

    /// The sheet `css`, whose `url()`s `resolve` makes absolute: they are relative to the sheet, not
    /// to the documents that use it (CSS Values 4 §4.5).
    pub fn parse_at(css: &str, resolve: &dyn Fn(&str) -> Option<String>) -> Stylesheet {
        let mut tokens = Tokenizer::new(css).tokenize();
        crate::cssom::absolutize(&mut tokens, resolve);
        Self::from_tokens(tokens)
    }

    fn from_tokens(tokens: Vec<Token>) -> Stylesheet {
        let mut p = Parser { tokens, pos: 0, depth: 0 };
        let rules = p.consume_rule_list(true);
        let ns = sheet_namespaces(&rules);
        Stylesheet { rules: convert_rules(rules, &Place { ns: &ns, parent: None, depth: 0 }), hidden: false }
    }

    /// Number of style rules (recursively), for diagnostics.
    pub fn style_rule_count(&self) -> usize {
        fn count(r: &[Rule]) -> usize {
            r.iter()
                .map(|r| match r {
                    Rule::Style(r) => 1 + count(&r.rules),
                    Rule::Media { rules, .. }
                    | Rule::Supports { rules, .. }
                    | Rule::Layer { rules, .. }
                    | Rule::StartingStyle(rules) => count(rules),
                    _ => 0,
                })
                .sum()
        }
        count(&self.rules)
    }
}

/// Serialize component values back to CSS text (CSSOM §6.7.2 "serialize a CSS value",
/// for declared values as written), trimmed.
pub fn serialize_cvs(cvs: &[Cv]) -> String {
    fn go(cvs: &[Cv], out: &mut String) {
        for cv in cvs {
            match cv {
                Cv::Token(t) => out.push_str(&crate::tokenizer::serialize_tokens(std::slice::from_ref(t))),
                Cv::Function(name, args) => {
                    out.push_str(name);
                    out.push('(');
                    go(args, out);
                    out.push(')');
                }
                Cv::Block(open, inner) => {
                    out.push(*open);
                    go(inner, out);
                    out.push(match open {
                        '[' => ']',
                        '(' => ')',
                        _ => '}',
                    });
                }
            }
        }
    }
    let mut s = String::new();
    go(cvs, &mut s);
    s.trim().to_string()
}

/// Parse a declaration list, e.g. a `style=""` attribute. There are no rules in one: what isn't a
/// declaration goes on to the semicolon, but for at-rules.
pub fn parse_declaration_list(css: &str) -> Vec<Declaration> {
    let cvs = parse_component_values(css);
    let block = |c: &Cv| matches!(c, Cv::Block('{', _));
    let mut out = Vec::new();
    let mut i = 0;
    while i < cvs.len() {
        let at = match cvs[i] {
            Cv::Token(Token::Whitespace | Token::Semicolon) => {
                i += 1;
                continue;
            }
            Cv::Token(Token::AtKeyword(_)) => true,
            _ => false,
        };
        let ends = |c: &Cv| matches!(c, Cv::Token(Token::Semicolon)) || at && block(c);
        let end = cvs[i..].iter().position(ends).map_or(cvs.len(), |n| i + n);
        let part = &cvs[i..end];
        if seems_custom_property(part) || !part.iter().any(block) {
            out.extend(declaration(part));
        }
        i = end + 1;
    }
    out
}

/// Parse a list of component values from a string (for property values).
pub fn parse_component_values(css: &str) -> Vec<Cv> {
    let tokens = Tokenizer::new(css).tokenize();
    let mut p = Parser { tokens, pos: 0, depth: 0 };
    p.consume_all_component_values()
}

pub(crate) enum RawRule {
    Qualified { prelude: Vec<Cv>, block: Vec<Cv> },
    At { name: String, prelude: Vec<Cv>, block: Option<Vec<Cv>> },
}

/// How deep blocks and functions may be in each other: what is in deeper ones is left out, so that a
/// page can't have the stack run out on them.
const DEEPEST_BLOCK: usize = 256;

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// How many blocks and functions it is in.
    depth: usize,
}

impl Parser {
    fn next(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    // §5.4.1 consume a list of rules
    fn consume_rule_list(&mut self, top_level: bool) -> Vec<RawRule> {
        let mut rules = Vec::new();
        while let Some(t) = self.peek().cloned() {
            match t {
                Token::Whitespace => {
                    self.pos += 1;
                }
                Token::Cdo | Token::Cdc if top_level => {
                    self.pos += 1;
                }
                Token::AtKeyword(_) => {
                    if let Some(r) = self.consume_at_rule() {
                        rules.push(r);
                    }
                }
                _ => {
                    if let Some(r) = self.consume_qualified_rule() {
                        rules.push(r);
                    }
                }
            }
        }
        rules
    }

    // §5.4.2 consume an at-rule
    fn consume_at_rule(&mut self) -> Option<RawRule> {
        let name = match self.next()? {
            Token::AtKeyword(n) => n.to_ascii_lowercase(),
            _ => return None,
        };
        let mut prelude = Vec::new();
        loop {
            match self.peek() {
                None => return Some(RawRule::At { name, prelude, block: None }),
                Some(Token::Semicolon) => {
                    self.pos += 1;
                    return Some(RawRule::At { name, prelude, block: None });
                }
                Some(Token::LeftCurly) => {
                    self.pos += 1;
                    let block = self.consume_block_contents('{');
                    return Some(RawRule::At { name, prelude, block: Some(block) });
                }
                _ => prelude.push(self.consume_component_value()?),
            }
        }
    }

    // §5.4.3 consume a qualified rule
    fn consume_qualified_rule(&mut self) -> Option<RawRule> {
        let mut prelude = Vec::new();
        loop {
            match self.peek() {
                None => return None,
                Some(Token::LeftCurly) => {
                    self.pos += 1;
                    let block = self.consume_block_contents('{');
                    return Some(RawRule::Qualified { prelude, block });
                }
                _ => prelude.push(self.consume_component_value()?),
            }
        }
    }

    fn consume_block_contents(&mut self, open: char) -> Vec<Cv> {
        let close = match open {
            '{' => Token::RightCurly,
            '[' => Token::RightSquare,
            _ => Token::RightParen,
        };
        let mut v = Vec::new();
        if self.depth == DEEPEST_BLOCK {
            self.skip_block(close);
            return v;
        }
        self.depth += 1;
        while let Some(t) = self.peek() {
            if *t == close {
                self.pos += 1;
                break;
            }
            v.extend(self.consume_component_value());
        }
        self.depth -= 1;
        v
    }

    /// Go past the block that `close` ends, and all those in it.
    fn skip_block(&mut self, close: Token) {
        let mut open = vec![close];
        while let (Some(last), Some(t)) = (open.last(), self.tokens.get(self.pos)) {
            self.pos += 1;
            match t {
                t if t == last => {
                    open.pop();
                }
                Token::LeftCurly => open.push(Token::RightCurly),
                Token::LeftSquare => open.push(Token::RightSquare),
                Token::LeftParen | Token::Function(_) => open.push(Token::RightParen),
                _ => {}
            }
        }
    }

    // §5.4.7 consume a component value
    fn consume_component_value(&mut self) -> Option<Cv> {
        let t = self.next()?;
        Some(match t {
            Token::LeftCurly => Cv::Block('{', self.consume_block_contents('{')),
            Token::LeftSquare => Cv::Block('[', self.consume_block_contents('[')),
            Token::LeftParen => Cv::Block('(', self.consume_block_contents('(')),
            Token::Function(name) => {
                Cv::Function(name.to_ascii_lowercase(), self.consume_block_contents('('))
            }
            t => Cv::Token(t),
        })
    }

    fn consume_all_component_values(&mut self) -> Vec<Cv> {
        let mut v = Vec::new();
        while let Some(cv) = self.consume_component_value() {
            v.push(cv);
        }
        v
    }
}

/// What is in a block, in order (CSS Syntax §5.5.5 "consume a block's contents").
pub(crate) enum Item {
    /// Declarations with no rule between them; there are some.
    Declarations(Vec<Declaration>),
    Rule(RawRule),
}

fn take(cvs: &mut [Cv]) -> Vec<Cv> {
    cvs.iter_mut().map(|c| std::mem::replace(c, Cv::Token(Token::Semicolon))).collect()
}

/// CSS Syntax §5.5.5 "consume a block's contents" over component values. A declaration is taken for
/// one by its form, whether its property is known or not: where it isn't, nothing would come of it as
/// a rule either.
pub(crate) fn block_contents(mut cvs: Vec<Cv>) -> Vec<Item> {
    let mut out = Vec::new();
    let mut run = Vec::new();
    fn flush(run: &mut Vec<Declaration>, out: &mut Vec<Item>) {
        if !run.is_empty() {
            out.push(Item::Declarations(std::mem::take(run)));
        }
    }
    let is_block = |c: &Cv| matches!(c, Cv::Block('{', _));
    let mut i = 0;
    while i < cvs.len() {
        let at = match &cvs[i] {
            Cv::Token(Token::Whitespace | Token::Semicolon) => {
                i += 1;
                continue;
            }
            Cv::Token(Token::AtKeyword(name)) => Some(name.to_ascii_lowercase()),
            _ => None,
        };
        let ends = |c: &Cv| matches!(c, Cv::Token(Token::Semicolon));
        let to = |stop: &dyn Fn(&Cv) -> bool| cvs[i..].iter().position(stop).map_or(cvs.len(), |n| i + n);
        // §5.5.2 "consume an at-rule", §5.5.3 "consume a qualified rule" that is nested: to its block, or to
        // a semicolon, where the latter is none.
        let mut end = to(&|c| ends(c) || is_block(c));
        let block = cvs.get(end).is_some_and(is_block).then_some(end);
        // (A block may only be in the value of a custom property: `a:hover {}` is a rule.)
        let custom = seems_custom_property(&cvs[i..]);
        if custom || (at.is_none() && block.is_none()) {
            if custom {
                end = to(&ends);
            }
            if let Some(d) = declaration(&cvs[i..end]) {
                run.push(d);
                i = end + 1;
                continue;
            }
        }
        let start = i;
        let rule = match (at, block) {
            (Some(name), Some(b)) => Some(RawRule::At {
                name,
                prelude: take(&mut cvs[start + 1..b]),
                block: Some(inner(&mut cvs[b])),
            }),
            (Some(name), None) => {
                Some(RawRule::At { name, prelude: take(&mut cvs[start + 1..end]), block: None })
            }
            (None, Some(b)) => {
                Some(RawRule::Qualified { prelude: take(&mut cvs[start..b]), block: inner(&mut cvs[b]) })
            }
            (None, None) => None,
        };
        i = block.unwrap_or(end) + 1;
        if let Some(rule) = rule {
            flush(&mut run, &mut out);
            out.push(Item::Rule(rule));
        }
    }
    flush(&mut run, &mut out);
    out
}

/// What is in block `c`.
fn inner(c: &mut Cv) -> Vec<Cv> {
    match c {
        Cv::Block(_, inner) => std::mem::take(inner),
        _ => Vec::new(),
    }
}

/// CSS Syntax §5.5.4 "consume a declaration" from all of `part`, which starts with no whitespace.
fn declaration(part: &[Cv]) -> Option<Declaration> {
    let Some(Cv::Token(Token::Ident(name))) = part.first() else { return None };
    let colon = 1 + part[1..].iter().position(|c| !c.is_ws())?;
    if !matches!(part[colon], Cv::Token(Token::Colon)) {
        return None;
    }
    fn trim(mut v: &[Cv]) -> &[Cv] {
        while let [rest @ .., last] = v {
            if !last.is_ws() {
                break;
            }
            v = rest;
        }
        v
    }
    let mut value = trim(&part[colon + 1..]);
    let mut important = false;
    if let [rest @ .., last] = value {
        if last.is_ident("important") {
            if let [rest @ .., mark] = trim(rest) {
                if mark.is_delim('!') {
                    important = true;
                    value = trim(rest);
                }
            }
        }
    }
    let value = value.iter().skip_while(|c| c.is_ws()).cloned().collect();
    let name = if name.starts_with("--") { name.clone() } else { name.to_ascii_lowercase() };
    Some(Declaration { name, value, important })
}

/// The declarations in a block, without the rules that are there too.
pub fn parse_declarations_from(cvs: &[Cv]) -> Vec<Declaration> {
    let mut out = Vec::new();
    for item in block_contents(cvs.to_vec()) {
        if let Item::Declarations(mut run) = item {
            out.append(&mut run);
        }
    }
    out
}

fn prelude_text(prelude: &[Cv]) -> String {
    let mut toks = Vec::new();
    flatten(prelude, &mut toks);
    crate::tokenizer::serialize_tokens(&toks)
}

/// Flatten component values back into tokens.
pub fn flatten(cvs: &[Cv], out: &mut Vec<Token>) {
    for cv in cvs {
        match cv {
            Cv::Token(t) => out.push(t.clone()),
            Cv::Function(name, args) => {
                out.push(Token::Function(name.clone()));
                flatten(args, out);
                out.push(Token::RightParen);
            }
            Cv::Block(open, inner) => {
                let (o, c) = match open {
                    '{' => (Token::LeftCurly, Token::RightCurly),
                    '[' => (Token::LeftSquare, Token::RightSquare),
                    _ => (Token::LeftParen, Token::RightParen),
                };
                out.push(o);
                flatten(inner, out);
                out.push(c);
            }
        }
    }
}

/// The raw rules of a style sheet (`top_level`) or of a block's contents.
pub(crate) fn raw_rules(css: &str, top_level: bool) -> Vec<RawRule> {
    let tokens = Tokenizer::new(css).tokenize();
    Parser { tokens, pos: 0, depth: 0 }.consume_rule_list(top_level)
}

/// CSS Syntax §5.3.5 "parse a rule": exactly one rule, with only whitespace around it.
pub(crate) fn raw_single_rule(css: &str) -> Option<RawRule> {
    let tokens = Tokenizer::new(css).tokenize();
    let mut p = Parser { tokens, pos: 0, depth: 0 };
    while matches!(p.peek(), Some(Token::Whitespace)) {
        p.pos += 1;
    }
    let rule = match p.peek()? {
        Token::AtKeyword(_) => p.consume_at_rule()?,
        _ => p.consume_qualified_rule()?,
    };
    while matches!(p.peek(), Some(Token::Whitespace)) {
        p.pos += 1;
    }
    p.peek().is_none().then_some(rule)
}

/// The rules inside a block, without the declarations that are there too.
pub(crate) fn raw_block_rules(block: Vec<Cv>) -> Vec<RawRule> {
    let rule = |item| match item {
        Item::Rule(r) => Some(r),
        Item::Declarations(_) => None,
    };
    block_contents(block).into_iter().filter_map(rule).collect()
}

/// Whether a rule's prelude starts as a custom property's declaration does: it is no rule then (CSS
/// Syntax §5.5.3).
pub(crate) fn seems_custom_property(prelude: &[Cv]) -> bool {
    let mut it = prelude.iter().filter(|c| !c.is_ws());
    matches!(it.next(), Some(Cv::Token(Token::Ident(n))) if n.starts_with("--"))
        && matches!(it.next(), Some(Cv::Token(Token::Colon)))
}

/// A `url()` or string: a URL as @import and @namespace take it.
pub(crate) fn url_of(cv: &Cv) -> Option<String> {
    match cv {
        Cv::Token(Token::String(s)) | Cv::Token(Token::Url(s)) => Some(s.clone()),
        Cv::Function(f, args) if f.eq_ignore_ascii_case("url") => {
            let args: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
            match args.as_slice() {
                [Cv::Token(Token::String(s))] => Some(s.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// CSS Namespaces §3 `@namespace <prefix>? [<string> | <url>];`: the prefix ("" for the
/// default namespace) and the namespace.
pub(crate) fn namespace_rule(prelude: &[Cv]) -> Option<(String, String)> {
    let items: Vec<&Cv> = prelude.iter().filter(|c| !c.is_ws()).collect();
    match items.as_slice() {
        [Cv::Token(Token::Ident(p)), u] => Some((p.clone(), url_of(u)?)),
        [u] => Some((String::new(), url_of(u)?)),
        _ => None,
    }
}

/// The namespaces a sheet declares: its @namespace rules before any rule but @charset,
/// @import and @layer statements (CSS Namespaces §3; later ones are invalid).
pub(crate) fn sheet_namespaces(raw: &[RawRule]) -> Namespaces {
    let mut ns = Namespaces::default();
    for r in raw {
        match r {
            RawRule::At { name, block: None, .. }
                if matches!(name.as_str(), "charset" | "import" | "layer") => {}
            RawRule::At { name, prelude, block: None } if name == "namespace" => {
                if let Some((prefix, url)) = namespace_rule(prelude) {
                    ns.declare(prefix, url);
                }
            }
            _ => break,
        }
    }
    ns
}

/// The `<layer-name>` that `prelude` is: identifiers with "." and nothing else between them
/// (CSS Cascade 5 §6.4.2).
pub(crate) fn layer_name(prelude: &[Cv]) -> Option<LayerName> {
    let start = prelude.iter().position(|c| !c.is_ws())?;
    let end = prelude.iter().rposition(|c| !c.is_ws())? + 1;
    let mut parts = prelude[start..end].iter();
    let mut names = Vec::new();
    loop {
        match parts.next() {
            Some(c @ Cv::Token(Token::Ident(n))) if !is_wide_keyword(c) => names.push(n.clone()),
            _ => return None,
        }
        match parts.next() {
            None => return Some(names),
            Some(c) if c.is_delim('.') => {}
            Some(_) => return None,
        }
    }
}

/// The names in the prelude of an `@layer` rule, with a block or not; one without names is an
/// anonymous block. None if the rule isn't valid.
pub(crate) fn layer_names(prelude: &[Cv], block: bool) -> Option<Vec<LayerName>> {
    if block && prelude.iter().all(|c| c.is_ws()) {
        return Some(vec![Vec::new()]);
    }
    let names: Option<Vec<LayerName>> = prelude.split(|c| c.is_comma()).map(layer_name).collect();
    names.filter(|n| !block || n.len() == 1)
}

/// Whether `c` is a CSS-wide keyword (CSS Cascade 5 §7.3).
pub fn is_wide_keyword(c: &Cv) -> bool {
    crate::motion::WIDE.iter().any(|w| c.is_ident(w))
}

/// The parts of an `@import` rule (CSS Cascade 5 §2).
pub(crate) struct ImportRule<'a> {
    pub url: &'a str,
    pub layer: Option<LayerName>,
    /// What is in `supports()`.
    pub supports: Option<&'a [Cv]>,
    /// The rest, a media query list. A `layer()` that isn't valid is in it, which makes that never match.
    pub media: &'a [Cv],
}

pub(crate) fn import_rule(prelude: &[Cv]) -> Option<ImportRule<'_>> {
    let skip_ws = |v: &mut &[Cv]| {
        while let [c, rest @ ..] = v {
            if !c.is_ws() {
                break;
            }
            *v = rest;
        }
    };
    let mut rest = prelude;
    skip_ws(&mut rest);
    let (first, after) = rest.split_first()?;
    let url = match first {
        Cv::Token(Token::String(s) | Token::Url(s)) => s,
        Cv::Function(f, args) if f.eq_ignore_ascii_case("url") => args.iter().find_map(|a| match a {
            Cv::Token(Token::String(s)) => Some(s),
            _ => None,
        })?,
        _ => return None,
    };
    rest = after;
    skip_ws(&mut rest);
    let layer = match rest.first() {
        Some(c) if c.is_ident("layer") => Some(Vec::new()),
        Some(Cv::Function(f, args)) if f.eq_ignore_ascii_case("layer") => layer_name(args),
        _ => None,
    };
    if layer.is_some() {
        rest = &rest[1..];
        skip_ws(&mut rest);
    }
    let supports = match rest.first() {
        Some(Cv::Function(f, args)) if f.eq_ignore_ascii_case("supports") => Some(&args[..]),
        _ => None,
    };
    if supports.is_some() {
        rest = &rest[1..];
    }
    Some(ImportRule { url, layer, supports, media: rest })
}

/// Which rules may still come at a place in a sheet: first `@import` rules, then `@namespace` ones, then
/// the rest (CSS Cascade 5 §2, CSS Namespaces §3). `@layer` statements may be before them all, but not
/// between them.
#[derive(Default, Clone, Copy, PartialEq, PartialOrd)]
pub(crate) enum Part {
    #[default]
    Start,
    Imports,
    Namespaces,
    Rest,
}

impl Part {
    /// Go on past valid at-rule `name` (or "" for another rule), with a block or not. False if it may
    /// not be here.
    pub fn pass(&mut self, name: &str, block: bool) -> bool {
        let (part, ok) = match name {
            "charset" => (*self, true),
            "layer" if !block && *self == Part::Start => (*self, true),
            "import" => (Part::Imports, *self <= Part::Imports),
            "namespace" => (Part::Namespaces, *self <= Part::Namespaces),
            _ => (Part::Rest, true),
        };
        if ok {
            *self = part;
        }
        ok
    }
}

/// How deep rules may be in others.
pub(crate) const DEEPEST: usize = 32;

/// Where rules are.
struct Place<'a> {
    ns: &'a Namespaces,
    /// The selectors of the style rule that they are in, if any.
    parent: Option<Parent>,
    depth: usize,
}

/// Whether at-rule `name` may be in a style rule: those that can have style rules in them (CSS Nesting
/// §3.2).
pub(crate) fn may_nest(name: &str) -> bool {
    matches!(name, "media" | "supports" | "layer" | "container" | "scope" | "starting-style")
}

/// The rules in the block of a group rule at `at`; in a style rule, its declarations too.
fn nested_rules(block: Vec<Cv>, at: &Place) -> Vec<Rule> {
    let at = Place { ns: at.ns, parent: at.parent.clone(), depth: at.depth + 1 };
    if at.parent.is_none() {
        return convert_rules(raw_block_rules(block), &at);
    }
    if at.depth > DEEPEST {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in block_contents(block) {
        match item {
            Item::Declarations(d) => out.push(Rule::Declarations(d)),
            Item::Rule(r) => out.append(&mut convert_rules(vec![r], &at)),
        }
    }
    out
}

/// The style rule with selectors `selectors` and `block` at `at` (CSS Nesting §3).
fn style_rule(selectors: SelectorList, block: Vec<Cv>, at: &Place) -> StyleRule {
    let mut items = block_contents(block).into_iter().peekable();
    // The declarations before any rule are its own.
    let declarations = match items.next_if(|i| matches!(i, Item::Declarations(_))) {
        Some(Item::Declarations(d)) => d,
        _ => Vec::new(),
    };
    let mut rules = Vec::new();
    if at.depth < DEEPEST && items.peek().is_some() {
        let at = Place { ns: at.ns, parent: Some(Parent::new(&selectors)), depth: at.depth + 1 };
        for item in items {
            match item {
                Item::Declarations(d) => rules.push(Rule::Declarations(d)),
                Item::Rule(r) => rules.append(&mut convert_rules(vec![r], &at)),
            }
        }
    }
    StyleRule { selectors, declarations, rules }
}

fn convert_rules(raw: Vec<RawRule>, at: &Place) -> Vec<Rule> {
    if at.depth > DEEPEST {
        return Vec::new();
    }
    let mut out = Vec::new();
    // Where `@import` rules may be: not in others.
    let mut part = if at.depth == 0 { Part::Start } else { Part::Rest };
    for r in raw {
        match r {
            RawRule::Qualified { prelude, block } => {
                let selectors = match &at.parent {
                    _ if seems_custom_property(&prelude) => None,
                    None => parse_selector_list_ns(&prelude, at.ns),
                    Some(parent) => parse_nested_selector_list(&prelude, at.ns)
                        .and_then(|mut l| l.iter_mut().all(|s| s.nest(parent)).then_some(l)),
                };
                let Some(selectors) = selectors else {
                    log::debug!("dropping rule with invalid selector {:?}", prelude_text(&prelude));
                    continue;
                };
                part.pass("", true);
                out.push(Rule::Style(style_rule(selectors, block, at)));
            }
            RawRule::At { name, block, .. }
                if at.parent.is_some() && (block.is_none() || !may_nest(&name)) => {}
            RawRule::At { name, prelude, block } => match name.as_str() {
                "media" => {
                    if let Some(block) = block {
                        part.pass(&name, true);
                        out.push(Rule::Media {
                            query: MediaQueryList::parse(&prelude),
                            rules: nested_rules(block, at),
                        });
                    }
                }
                "supports" => {
                    if let Some(block) = block {
                        part.pass(&name, true);
                        let supported = crate::supports::evaluate(&prelude);
                        out.push(Rule::Supports { supported, rules: nested_rules(block, at) });
                    }
                }
                "layer" => {
                    let Some(mut names) = layer_names(&prelude, block.is_some()) else { continue };
                    part.pass(&name, block.is_some());
                    out.push(match block {
                        Some(block) => Rule::Layer { name: names.remove(0), rules: nested_rules(block, at) },
                        None => Rule::Layers(names),
                    });
                }
                "import" => {
                    let Some(rule) = import_rule(&prelude).filter(|_| block.is_none()) else { continue };
                    if part.pass(&name, false) {
                        out.push(Rule::Import {
                            url: rule.url.to_string(),
                            media: MediaQueryList::parse(rule.media),
                            layer: rule.layer,
                            supported: rule.supports.is_none_or(crate::supports::import_condition),
                        });
                    }
                }
                "font-face" => {
                    if let Some(block) = block {
                        part.pass(&name, true);
                        out.push(Rule::FontFace(parse_declarations_from(&block)));
                    }
                }
                "keyframes" | "-webkit-keyframes" => {
                    if let (Some(name), Some(block)) = (crate::cssom::keyframes_name(&prelude), block) {
                        let frame = |raw| match raw {
                            RawRule::Qualified { prelude, block } => Some(KeyframeRule {
                                offsets: crate::cssom::key_offsets(&prelude)?,
                                declarations: crate::cssom::keyframe_declarations(&block),
                            }),
                            RawRule::At { .. } => None,
                        };
                        part.pass("keyframes", true);
                        let frames = raw_block_rules(block).into_iter().filter_map(frame).collect();
                        out.push(Rule::Keyframes(Rc::new(Keyframes { name, frames })));
                    }
                }
                "starting-style" => {
                    if let Some(block) = block.filter(|_| prelude.iter().all(|c| c.is_ws())) {
                        part.pass(&name, true);
                        out.push(Rule::StartingStyle(nested_rules(block, at)));
                    }
                }
                "namespace" => {
                    if block.is_none() && namespace_rule(&prelude).is_some() {
                        part.pass(&name, false);
                    }
                }
                // Not done here, but valid.
                "page"
                | "container"
                | "scope"
                | "counter-style"
                | "property"
                | "font-feature-values"
                | "font-palette-values"
                | "view-transition"
                | "position-try"
                    if block.is_some() =>
                {
                    part.pass(&name, true);
                }
                _ => {}
            },
        }
    }
    out
}

pub fn contains_var(value: &[Cv]) -> bool {
    value.iter().any(|cv| match cv {
        Cv::Function(f, args) => f == "var" || contains_var(args),
        Cv::Block(_, inner) => contains_var(inner),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rules() {
        let ss = Stylesheet::parse(
            "@charset 'utf-8'; body { color: red !important; margin: 0 } \
             @media (max-width: 600px) { p { x: y } } bad { a: b ; ; c } .x{}",
        );
        assert_eq!(ss.style_rule_count(), 4);
        let Rule::Style(r) = &ss.rules[0] else { panic!() };
        assert_eq!(r.declarations.len(), 2);
        assert!(r.declarations[0].important);
        assert_eq!(r.declarations[0].name, "color");
    }

    #[test]
    fn style_attribute() {
        let d = parse_declaration_list("COLOR: blue; width: 10px !IMPORTANT; --Var: { x }; junk");
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].name, "color");
        assert!(d[1].important);
        assert_eq!(d[2].name, "--Var");
    }

    #[test]
    fn deep_and_wide_nesting() {
        let start = std::time::Instant::now();
        // `&` twice in every selector would double what they stand for each time.
        for open in [
            "& & {",
            "&&{",
            ":is(&, & &, &) {",
            "a,b,c,d{",
            "@media all{a{",
            "{",
            "a{b:",
            "(",
            "x: f([",
            "@supports (",
        ] {
            let css = open.repeat(20_000) + "color: red";
            Stylesheet::parse(&css);
            parse_declaration_list(&css);
            crate::cssom::serialize_sheet(&crate::cssom::parse_sheet(&css));
        }
        // A block of many rules and no semicolon.
        let css = format!("@media all {{ {} }}", "a:hover { color: red } ".repeat(50_000));
        assert_eq!(Stylesheet::parse(&css).style_rule_count(), 50_000);
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }

    #[test]
    fn declaration_lists_have_no_rules() {
        let names =
            |css: &str| -> Vec<String> { parse_declaration_list(css).into_iter().map(|d| d.name).collect() };
        assert_eq!(names("color: red; a { left: 0 } top: 0; right: 0"), ["color", "right"]);
        assert_eq!(names("{} top: 0; @x {} left: 0; @y z; right: 0"), ["left", "right"]);
        assert_eq!(names("top: {}; --x: {}; } left: 0; right: 0"), ["--x", "right"]);
    }

    #[test]
    fn invalid_selector_dropped() {
        let ss = Stylesheet::parse("a:::b { color: red } p { color: blue }");
        assert_eq!(ss.style_rule_count(), 1);
    }

    #[test]
    fn keyframes() {
        let css =
            "@media all { @keyframes a { from, 25.5% { left: 0 } 101% { left: 1px } to { left: 2px } } } \
                   @-webkit-keyframes 'b c' {} @keyframes none { from { left: 0 } }";
        let ss = Stylesheet::parse(css);
        let Rule::Media { rules, .. } = &ss.rules[0] else { panic!() };
        let Rule::Keyframes(k) = &rules[0] else { panic!() };
        let offsets: Vec<&[f64]> = k.frames.iter().map(|f| f.offsets.as_slice()).collect();
        assert_eq!((k.name.as_str(), offsets), ("a", vec![&[0.0, 0.255][..], &[1.0]]));
        assert!(matches!(&ss.rules[1..], [Rule::Keyframes(k)] if k.name == "b c"));
    }

    #[test]
    fn imports() {
        let ss = Stylesheet::parse("@import url(a.css) screen; @import 'b.css';");
        assert!(matches!(&ss.rules[0], Rule::Import { url, .. } if url == "a.css"));
        assert!(matches!(&ss.rules[1], Rule::Import { url, .. } if url == "b.css"));
    }
}
