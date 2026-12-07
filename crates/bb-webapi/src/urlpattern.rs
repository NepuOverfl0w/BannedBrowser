//! URLPattern (URL Pattern Standard, urlpattern.spec.whatwg.org).
//!
//! The pattern machinery (§2: tokenizer, parser, regular expression and pattern string
//! generation; §1.6 the constructor string parser; §3 canonicalization) is plain Rust over
//! code points; matching uses bb-js's regular expression engine with the `v` flag, as
//! RegExpCreate would. The bindings at the end make the URLPattern interface.

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::regex::{Flags, Regex};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::{host, js, this_of};
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// A failure that the bindings turn into a TypeError.
#[derive(Debug)]
pub struct PatternError(pub String);

type Res<T> = Result<T, PatternError>;

fn err<T>(msg: &str) -> Res<T> {
    Err(PatternError(msg.into()))
}

// ---- §2.1.1–2.1.2 tokens and tokenizing ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tok {
    Open,
    Close,
    Regexp,
    Name,
    Char,
    EscapedChar,
    OtherModifier,
    Asterisk,
    End,
    InvalidChar,
}

#[derive(Clone, Debug)]
struct Token {
    ty: Tok,
    /// The position of its first code point in the input.
    index: usize,
    value: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Strict,
    Lenient,
}

struct Tokenizer<'a> {
    input: &'a [char],
    policy: Policy,
    tokens: Vec<Token>,
    index: usize,
    next: usize,
    cp: char,
}

impl Tokenizer<'_> {
    fn get_next(&mut self) {
        self.cp = self.input[self.next];
        self.next += 1;
    }

    fn seek(&mut self, index: usize) {
        self.next = index;
        self.get_next();
    }

    fn add(&mut self, ty: Tok, next: usize, value_pos: usize, value_len: usize) {
        let value = self.input[value_pos..value_pos + value_len].iter().collect();
        self.tokens.push(Token { ty, index: self.index, value });
        self.index = next;
    }

    fn add_default_len(&mut self, ty: Tok, next: usize, value_pos: usize) {
        self.add(ty, next, value_pos, next - value_pos);
    }

    fn add_default(&mut self, ty: Tok) {
        self.add_default_len(ty, self.next, self.index);
    }

    fn error(&mut self, next: usize, value_pos: usize) -> Res<()> {
        if self.policy == Policy::Strict {
            return err("invalid pattern syntax");
        }
        self.add_default_len(Tok::InvalidChar, next, value_pos);
        Ok(())
    }
}

/// §2.1.2 tokenize.
fn tokenize(input: &[char], policy: Policy) -> Res<Vec<Token>> {
    let mut t = Tokenizer { input, policy, tokens: Vec::new(), index: 0, next: 0, cp: '\0' };
    let len = input.len();
    while t.index < len {
        t.seek(t.index);
        match t.cp {
            '*' => t.add_default(Tok::Asterisk),
            '+' | '?' => t.add_default(Tok::OtherModifier),
            '\\' => {
                if t.index == len - 1 {
                    t.error(t.next, t.index)?;
                    continue;
                }
                let escaped = t.next;
                t.get_next();
                t.add_default_len(Tok::EscapedChar, t.next, escaped);
            }
            '{' => t.add_default(Tok::Open),
            '}' => t.add_default(Tok::Close),
            ':' => {
                let mut pos = t.next;
                let start = pos;
                while pos < len {
                    t.seek(pos);
                    let first = pos == start;
                    let valid = if first {
                        bb_js::lexer::is_id_start(t.cp)
                    } else {
                        bb_js::lexer::is_id_continue(t.cp)
                    };
                    if !valid {
                        break;
                    }
                    pos = t.next;
                }
                if pos <= start {
                    t.error(start, t.index)?;
                    continue;
                }
                t.add_default_len(Tok::Name, pos, start);
            }
            '(' => {
                let mut depth = 1;
                let mut pos = t.next;
                let start = pos;
                let mut error = false;
                while pos < len {
                    t.seek(pos);
                    if !t.cp.is_ascii() || (pos == start && t.cp == '?') {
                        t.error(start, t.index)?;
                        error = true;
                        break;
                    }
                    if t.cp == '\\' {
                        if pos == len - 1 {
                            t.error(start, t.index)?;
                            error = true;
                            break;
                        }
                        t.get_next();
                        if !t.cp.is_ascii() {
                            t.error(start, t.index)?;
                            error = true;
                            break;
                        }
                        pos = t.next;
                        continue;
                    }
                    if t.cp == ')' {
                        depth -= 1;
                        if depth == 0 {
                            pos = t.next;
                            break;
                        }
                    } else if t.cp == '(' {
                        depth += 1;
                        if pos == len - 1 {
                            t.error(start, t.index)?;
                            error = true;
                            break;
                        }
                        let temp = t.next;
                        t.get_next();
                        if t.cp != '?' {
                            t.error(start, t.index)?;
                            error = true;
                            break;
                        }
                        t.next = temp;
                    }
                    pos = t.next;
                }
                if error {
                    continue;
                }
                if depth != 0 {
                    t.error(start, t.index)?;
                    continue;
                }
                let regexp_len = pos - start - 1;
                if regexp_len == 0 {
                    t.error(start, t.index)?;
                    continue;
                }
                t.add(Tok::Regexp, pos, start, regexp_len);
            }
            _ => t.add_default(Tok::Char),
        }
    }
    let i = t.index;
    t.add_default_len(Tok::End, i, i);
    Ok(t.tokens)
}

// ---- §2.1.3–2.1.5 parts, options and parsing ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PartType {
    FixedText,
    Regexp,
    SegmentWildcard,
    FullWildcard,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Modifier {
    None,
    Optional,
    ZeroOrMore,
    OneOrMore,
}

#[derive(Clone, Debug)]
pub(crate) struct Part {
    pub ty: PartType,
    pub value: String,
    pub modifier: Modifier,
    pub name: String,
    pub prefix: String,
    pub suffix: String,
}

/// §2.1.4 options.
#[derive(Clone, Copy)]
pub(crate) struct Options {
    pub delimiter: Option<char>,
    pub prefix: Option<char>,
    pub ignore_case: bool,
}

const DEFAULT_OPTIONS: Options = Options { delimiter: None, prefix: None, ignore_case: false };
const HOSTNAME_OPTIONS: Options = Options { delimiter: Some('.'), prefix: None, ignore_case: false };
const PATHNAME_OPTIONS: Options = Options { delimiter: Some('/'), prefix: Some('/'), ignore_case: false };

const FULL_WILDCARD: &str = ".*";

/// An encoding callback (§2.1.5): validate and encode a piece of fixed text.
type Encode = fn(&str) -> Res<String>;

struct Parser {
    tokens: Vec<Token>,
    encode: Encode,
    segment_wildcard: String,
    parts: Vec<Part>,
    pending: String,
    index: usize,
    next_numeric_name: u32,
}

/// The segment wildcard regexp for `options`.
fn segment_wildcard(options: &Options) -> String {
    let mut s = "[^".to_string();
    s.push_str(&escape_regexp(&options.delimiter.map(String::from).unwrap_or_default()));
    s.push_str("]+?");
    s
}

impl Parser {
    fn try_consume(&mut self, ty: Tok) -> Option<Token> {
        let t = &self.tokens[self.index];
        if t.ty != ty {
            return None;
        }
        self.index += 1;
        Some(t.clone())
    }

    fn try_consume_modifier(&mut self) -> Option<Token> {
        self.try_consume(Tok::OtherModifier).or_else(|| self.try_consume(Tok::Asterisk))
    }

    fn try_consume_regexp_or_wildcard(&mut self, name: &Option<Token>) -> Option<Token> {
        let t = self.try_consume(Tok::Regexp);
        if name.is_none() && t.is_none() {
            return self.try_consume(Tok::Asterisk);
        }
        t
    }

    fn consume_required(&mut self, ty: Tok) -> Res<Token> {
        match self.try_consume(ty) {
            Some(t) => Ok(t),
            None => err("invalid pattern syntax"),
        }
    }

    fn consume_text(&mut self) -> String {
        let mut s = String::new();
        while let Some(t) = self.try_consume(Tok::Char).or_else(|| self.try_consume(Tok::EscapedChar)) {
            s.push_str(&t.value);
        }
        s
    }

    fn flush_pending(&mut self) -> Res<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let value = (self.encode)(&self.pending)?;
        self.pending.clear();
        self.parts.push(Part {
            ty: PartType::FixedText,
            value,
            modifier: Modifier::None,
            name: String::new(),
            prefix: String::new(),
            suffix: String::new(),
        });
        Ok(())
    }

    fn is_duplicate_name(&self, name: &str) -> bool {
        self.parts.iter().any(|p| p.name == name)
    }

    fn add_part(
        &mut self,
        prefix: String,
        name: Option<Token>,
        regexp_or_wildcard: Option<Token>,
        suffix: String,
        modifier: Option<Token>,
    ) -> Res<()> {
        let modifier = match modifier.as_ref().map(|t| t.value.as_str()) {
            Some("?") => Modifier::Optional,
            Some("*") => Modifier::ZeroOrMore,
            Some("+") => Modifier::OneOrMore,
            _ => Modifier::None,
        };
        if name.is_none() && regexp_or_wildcard.is_none() && modifier == Modifier::None {
            self.pending.push_str(&prefix);
            return Ok(());
        }
        self.flush_pending()?;
        if name.is_none() && regexp_or_wildcard.is_none() {
            if prefix.is_empty() {
                return Ok(());
            }
            let value = (self.encode)(&prefix)?;
            self.parts.push(Part {
                ty: PartType::FixedText,
                value,
                modifier,
                name: String::new(),
                prefix: String::new(),
                suffix: String::new(),
            });
            return Ok(());
        }
        let regexp_value = match &regexp_or_wildcard {
            None => self.segment_wildcard.clone(),
            Some(t) if t.ty == Tok::Asterisk => FULL_WILDCARD.to_string(),
            Some(t) => t.value.clone(),
        };
        let mut ty = PartType::Regexp;
        let mut regexp_value = regexp_value;
        if regexp_value == self.segment_wildcard {
            ty = PartType::SegmentWildcard;
            regexp_value.clear();
        } else if regexp_value == FULL_WILDCARD {
            ty = PartType::FullWildcard;
            regexp_value.clear();
        }
        let name = match name {
            Some(t) => t.value,
            None if regexp_or_wildcard.is_some() => {
                let n = self.next_numeric_name.to_string();
                self.next_numeric_name += 1;
                n
            }
            None => String::new(),
        };
        if self.is_duplicate_name(&name) {
            return err("duplicate group name");
        }
        let prefix = (self.encode)(&prefix)?;
        let suffix = (self.encode)(&suffix)?;
        self.parts.push(Part { ty, value: regexp_value, modifier, name, prefix, suffix });
        Ok(())
    }
}

/// §2.1.5 parse a pattern string.
fn parse_pattern(input: &str, options: &Options, encode: Encode) -> Res<Vec<Part>> {
    let chars: Vec<char> = input.chars().collect();
    let mut p = Parser {
        tokens: tokenize(&chars, Policy::Strict)?,
        encode,
        segment_wildcard: segment_wildcard(options),
        parts: Vec::new(),
        pending: String::new(),
        index: 0,
        next_numeric_name: 0,
    };
    while p.index < p.tokens.len() {
        let char_token = p.try_consume(Tok::Char);
        let mut name_token = p.try_consume(Tok::Name);
        let mut regexp_or_wildcard = p.try_consume_regexp_or_wildcard(&name_token);
        if name_token.is_some() || regexp_or_wildcard.is_some() {
            let mut prefix = char_token.map(|t| t.value).unwrap_or_default();
            if !prefix.is_empty() && Some(prefix.as_str()) != options.prefix.map(String::from).as_deref() {
                p.pending.push_str(&prefix);
                prefix.clear();
            }
            p.flush_pending()?;
            let modifier = p.try_consume_modifier();
            p.add_part(prefix, name_token, regexp_or_wildcard, String::new(), modifier)?;
            continue;
        }
        let fixed = char_token.or_else(|| p.try_consume(Tok::EscapedChar));
        if let Some(t) = fixed {
            p.pending.push_str(&t.value);
            continue;
        }
        if p.try_consume(Tok::Open).is_some() {
            let prefix = p.consume_text();
            name_token = p.try_consume(Tok::Name);
            regexp_or_wildcard = p.try_consume_regexp_or_wildcard(&name_token);
            let suffix = p.consume_text();
            p.consume_required(Tok::Close)?;
            let modifier = p.try_consume_modifier();
            p.add_part(prefix, name_token, regexp_or_wildcard, suffix, modifier)?;
            continue;
        }
        p.flush_pending()?;
        p.consume_required(Tok::End)?;
    }
    Ok(p.parts)
}

// ---- §2.2 regular expressions, §2.3 pattern strings ----

fn modifier_str(m: Modifier) -> &'static str {
    match m {
        Modifier::ZeroOrMore => "*",
        Modifier::Optional => "?",
        Modifier::OneOrMore => "+",
        Modifier::None => "",
    }
}

/// §2.2 escape a regexp string.
fn escape_regexp(input: &str) -> String {
    let mut out = String::new();
    for c in input.chars() {
        if matches!(
            c,
            '.' | '+' | '*' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '[' | ']' | '|' | '/' | '\\'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// §2.3 escape a pattern string.
fn escape_pattern(input: &str) -> String {
    let mut out = String::new();
    for c in input.chars() {
        if matches!(c, '+' | '*' | '?' | ':' | '{' | '}' | '(' | ')' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// §2.2 generate a regular expression and name list.
fn generate_regexp(parts: &[Part], options: &Options) -> (String, Vec<String>) {
    let mut r = "^".to_string();
    let mut names = Vec::new();
    for part in parts {
        if part.ty == PartType::FixedText {
            if part.modifier == Modifier::None {
                r.push_str(&escape_regexp(&part.value));
            } else {
                r.push_str("(?:");
                r.push_str(&escape_regexp(&part.value));
                r.push(')');
                r.push_str(modifier_str(part.modifier));
            }
            continue;
        }
        names.push(part.name.clone());
        let value = match part.ty {
            PartType::SegmentWildcard => segment_wildcard(options),
            PartType::FullWildcard => FULL_WILDCARD.to_string(),
            _ => part.value.clone(),
        };
        if part.prefix.is_empty() && part.suffix.is_empty() {
            if matches!(part.modifier, Modifier::None | Modifier::Optional) {
                r.push('(');
                r.push_str(&value);
                r.push(')');
                r.push_str(modifier_str(part.modifier));
            } else {
                r.push_str("((?:");
                r.push_str(&value);
                r.push(')');
                r.push_str(modifier_str(part.modifier));
                r.push(')');
            }
            continue;
        }
        if matches!(part.modifier, Modifier::None | Modifier::Optional) {
            r.push_str("(?:");
            r.push_str(&escape_regexp(&part.prefix));
            r.push('(');
            r.push_str(&value);
            r.push(')');
            r.push_str(&escape_regexp(&part.suffix));
            r.push(')');
            r.push_str(modifier_str(part.modifier));
            continue;
        }
        r.push_str("(?:");
        r.push_str(&escape_regexp(&part.prefix));
        r.push_str("((?:");
        r.push_str(&value);
        r.push_str(")(?:");
        r.push_str(&escape_regexp(&part.suffix));
        r.push_str(&escape_regexp(&part.prefix));
        r.push_str("(?:");
        r.push_str(&value);
        r.push_str("))*)");
        r.push_str(&escape_regexp(&part.suffix));
        r.push(')');
        if part.modifier == Modifier::ZeroOrMore {
            r.push('?');
        }
    }
    r.push('$');
    (r, names)
}

fn is_name_char(c: Option<char>, first: bool) -> bool {
    match c {
        Some(c) if first => bb_js::lexer::is_id_start(c),
        Some(c) => bb_js::lexer::is_id_continue(c),
        None => false,
    }
}

/// §2.3 generate a pattern string.
fn generate_pattern_string(parts: &[Part], options: &Options) -> String {
    let mut r = String::new();
    let prefix_cp = options.prefix.map(String::from).unwrap_or_default();
    for (i, part) in parts.iter().enumerate() {
        let previous = i.checked_sub(1).map(|j| &parts[j]);
        let next = parts.get(i + 1);
        if part.ty == PartType::FixedText {
            if part.modifier == Modifier::None {
                r.push_str(&escape_pattern(&part.value));
            } else {
                r.push('{');
                r.push_str(&escape_pattern(&part.value));
                r.push('}');
                r.push_str(modifier_str(part.modifier));
            }
            continue;
        }
        let custom_name = !part.name.starts_with(|c: char| c.is_ascii_digit());
        let mut needs_grouping =
            !part.suffix.is_empty() || (!part.prefix.is_empty() && part.prefix != prefix_cp);
        if !needs_grouping
            && custom_name
            && part.ty == PartType::SegmentWildcard
            && part.modifier == Modifier::None
        {
            if let Some(next) = next.filter(|n| n.prefix.is_empty() && n.suffix.is_empty()) {
                if next.ty == PartType::FixedText {
                    needs_grouping = is_name_char(next.value.chars().next(), false);
                } else {
                    needs_grouping = next.name.starts_with(|c: char| c.is_ascii_digit());
                }
            }
        }
        if !needs_grouping
            && part.prefix.is_empty()
            && previous.is_some_and(|p| {
                p.ty == PartType::FixedText
                    && !prefix_cp.is_empty()
                    && p.value.chars().last().map(String::from) == Some(prefix_cp.clone())
            })
        {
            needs_grouping = true;
        }
        if needs_grouping {
            r.push('{');
        }
        r.push_str(&escape_pattern(&part.prefix));
        if custom_name {
            r.push(':');
            r.push_str(&part.name);
        }
        match part.ty {
            PartType::Regexp => {
                r.push('(');
                r.push_str(&part.value);
                r.push(')');
            }
            PartType::SegmentWildcard if !custom_name => {
                r.push('(');
                r.push_str(&segment_wildcard(options));
                r.push(')');
            }
            PartType::FullWildcard => {
                if !custom_name
                    && (previous.is_none_or(|p| p.ty == PartType::FixedText || p.modifier != Modifier::None)
                        || needs_grouping
                        || !part.prefix.is_empty())
                {
                    r.push('*');
                } else {
                    r.push('(');
                    r.push_str(FULL_WILDCARD);
                    r.push(')');
                }
            }
            _ => {}
        }
        if part.ty == PartType::SegmentWildcard
            && custom_name
            && !part.suffix.is_empty()
            && is_name_char(part.suffix.chars().next(), false)
        {
            r.push('\\');
        }
        r.push_str(&escape_pattern(&part.suffix));
        if needs_grouping {
            r.push('}');
        }
        r.push_str(modifier_str(part.modifier));
    }
    r
}

// ---- §1.3–1.5 components ----

/// A compiled component (§1.3).
pub struct Component {
    pub pattern: String,
    regex: Regex,
    names: Vec<String>,
    pub has_regexp_groups: bool,
}

/// The work budget of one match: catastrophic backtracking counts as no match.
const MATCH_BUDGET: u64 = 50_000_000;

impl Component {
    /// RegExpBuiltinExec on `input`: the groups' values (None for unmatched), or None.
    fn exec(&self, input: &str) -> Option<Vec<Option<String>>> {
        let text: Vec<u16> = input.encode_utf16().collect();
        let mut budget = MATCH_BUDGET;
        let caps = self.regex.match_at(&text, 0, &mut budget).ok()??;
        Some(caps.iter().skip(1).map(|c| c.map(|(a, b)| String::from_utf16_lossy(&text[a..b]))).collect())
    }
}

/// §1.5 compile a component.
fn compile(input: &str, encode: Encode, options: &Options) -> Res<Component> {
    let parts = parse_pattern(input, options, encode)?;
    let (source, names) = generate_regexp(&parts, options);
    if bb_js::regexp::validate(&source, true, true).is_err() {
        return err("the pattern's regular expression is invalid");
    }
    let flags = Flags { ignore_case: options.ignore_case, unicode: true, sets: true, ..Default::default() };
    let regex = Regex::new(&source.encode_utf16().collect::<Vec<u16>>(), flags);
    let pattern = generate_pattern_string(&parts, options);
    let has_regexp_groups = parts.iter().any(|p| p.ty == PartType::Regexp);
    Ok(Component { pattern, regex, names, has_regexp_groups })
}

const SPECIAL_SCHEMES: [&str; 6] = ["ftp", "file", "http", "https", "ws", "wss"];

/// §1.5 protocol component matches a special scheme.
fn matches_special_scheme(protocol: &Component) -> bool {
    SPECIAL_SCHEMES.iter().any(|s| protocol.exec(s).is_some())
}

/// §1.5 hostname pattern is an IPv6 address.
fn is_ipv6_hostname(input: &str) -> bool {
    let c: Vec<char> = input.chars().take(2).collect();
    c.len() >= 2 && (c[0] == '[' || (matches!(c[0], '{' | '\\') && c[1] == '['))
}

// ---- §3.1 encoding callbacks ----

fn canon_protocol(v: &str) -> Res<String> {
    bb_url::pattern::protocol(v).map_or_else(|| err("invalid protocol"), Ok)
}
fn canon_username(v: &str) -> Res<String> {
    Ok(bb_url::pattern::username(v))
}
fn canon_password(v: &str) -> Res<String> {
    Ok(bb_url::pattern::password(v))
}
fn canon_hostname(v: &str) -> Res<String> {
    bb_url::pattern::hostname(v).map_or_else(|| err("invalid hostname"), Ok)
}
fn canon_ipv6_hostname(v: &str) -> Res<String> {
    let mut out = String::new();
    for c in v.chars() {
        if !c.is_ascii_hexdigit() && !matches!(c, '[' | ']' | ':') {
            return err("invalid IPv6 hostname");
        }
        out.push(c.to_ascii_lowercase());
    }
    Ok(out)
}
fn canon_port_default(v: &str) -> Res<String> {
    canon_port(v, None)
}
fn canon_port(v: &str, protocol: Option<&str>) -> Res<String> {
    bb_url::pattern::port(v, protocol).map_or_else(|| err("invalid port"), Ok)
}
fn canon_pathname(v: &str) -> Res<String> {
    Ok(bb_url::pattern::pathname(v))
}
fn canon_opaque_pathname(v: &str) -> Res<String> {
    bb_url::pattern::opaque_pathname(v).map_or_else(|| err("invalid pathname"), Ok)
}
fn canon_search(v: &str) -> Res<String> {
    Ok(bb_url::pattern::search(v))
}
fn canon_hash(v: &str) -> Res<String> {
    Ok(bb_url::pattern::hash(v))
}

// ---- URLPatternInit (§1.2) and its processing (§3.2) ----

/// The component names, in the order of a URL pattern's components.
pub(crate) const NAMES: [&str; 8] =
    ["protocol", "username", "password", "hostname", "port", "pathname", "search", "hash"];
const PROTOCOL: usize = 0;
const USERNAME: usize = 1;
const PASSWORD: usize = 2;
const HOSTNAME: usize = 3;
const PORT: usize = 4;
const PATHNAME: usize = 5;
const SEARCH: usize = 6;
const HASH: usize = 7;

/// A URLPatternInit: the components that exist, and the base URL.
#[derive(Clone, Default, Debug)]
pub struct Init {
    pub c: [Option<String>; 8],
    pub base_url: Option<String>,
}

impl Init {
    fn has(&self, i: usize) -> bool {
        self.c[i].is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InitType {
    Pattern,
    Url,
}

/// §3.2 process a base URL string.
fn base_string(input: &str, ty: InitType) -> String {
    if ty == InitType::Pattern {
        escape_pattern(input)
    } else {
        input.to_string()
    }
}

/// §3.2 is an absolute pathname.
fn is_absolute_pathname(input: &str, ty: InitType) -> bool {
    let c: Vec<char> = input.chars().take(2).collect();
    match c.first() {
        None => false,
        Some('/') => true,
        _ if ty == InitType::Url || c.len() < 2 => false,
        Some('\\' | '{') => c[1] == '/',
        _ => false,
    }
}

/// §3.2 process a URLPatternInit (with every component of the initial result null).
fn process_init(init: &Init, ty: InitType) -> Res<Init> {
    process_init_with(init, ty, Init::default())
}

fn process_init_with(init: &Init, ty: InitType, mut result: Init) -> Res<Init> {
    let mut base = None;
    if let Some(b) = &init.base_url {
        let Ok(url) = bb_url::Url::parse(b) else { return err("invalid base URL") };
        let none_of = |list: &[usize]| list.iter().all(|&i| !init.has(i));
        if !init.has(PROTOCOL) {
            result.c[PROTOCOL] = Some(base_string(url.scheme(), ty));
        }
        if ty != InitType::Pattern && none_of(&[PROTOCOL, HOSTNAME, PORT, USERNAME]) {
            result.c[USERNAME] = Some(base_string(url.username(), ty));
        }
        if ty != InitType::Pattern && none_of(&[PROTOCOL, HOSTNAME, PORT, USERNAME, PASSWORD]) {
            result.c[PASSWORD] = Some(base_string(url.password(), ty));
        }
        if none_of(&[PROTOCOL, HOSTNAME]) {
            let host = url.host().map(|h| h.serialize()).unwrap_or_default();
            result.c[HOSTNAME] = Some(base_string(&host, ty));
        }
        if none_of(&[PROTOCOL, HOSTNAME, PORT]) {
            result.c[PORT] = Some(url.port().map(|p| p.to_string()).unwrap_or_default());
        }
        if none_of(&[PROTOCOL, HOSTNAME, PORT, PATHNAME]) {
            result.c[PATHNAME] = Some(base_string(&url.pathname(), ty));
        }
        if none_of(&[PROTOCOL, HOSTNAME, PORT, PATHNAME, SEARCH]) {
            result.c[SEARCH] = Some(base_string(url.query().unwrap_or(""), ty));
        }
        if none_of(&[PROTOCOL, HOSTNAME, PORT, PATHNAME, SEARCH, HASH]) {
            result.c[HASH] = Some(base_string(url.fragment().unwrap_or(""), ty));
        }
        base = Some(url);
    }
    let pattern = ty == InitType::Pattern;
    if let Some(v) = &init.c[PROTOCOL] {
        let stripped = v.strip_suffix(':').unwrap_or(v);
        result.c[PROTOCOL] = Some(if pattern { stripped.to_string() } else { canon_protocol(stripped)? });
    }
    if let Some(v) = &init.c[USERNAME] {
        result.c[USERNAME] = Some(if pattern { v.clone() } else { canon_username(v)? });
    }
    if let Some(v) = &init.c[PASSWORD] {
        result.c[PASSWORD] = Some(if pattern { v.clone() } else { canon_password(v)? });
    }
    if let Some(v) = &init.c[HOSTNAME] {
        result.c[HOSTNAME] = Some(if pattern { v.clone() } else { canon_hostname(v)? });
    }
    let protocol = result.c[PROTOCOL].clone().unwrap_or_default();
    if let Some(v) = &init.c[PORT] {
        result.c[PORT] = Some(if pattern { v.clone() } else { canon_port(v, Some(&protocol))? });
    }
    if let Some(v) = &init.c[PATHNAME] {
        let mut pathname = v.clone();
        if let Some(base) = base.as_ref().filter(|b| !b.has_opaque_path()) {
            if !is_absolute_pathname(&pathname, ty) {
                let base_path = base_string(&base.pathname(), ty);
                if let Some(slash) = base_path.rfind('/') {
                    pathname = format!("{}{}", &base_path[..=slash], pathname);
                }
            }
        }
        result.c[PATHNAME] = Some(if pattern {
            pathname
        } else if protocol.is_empty() || bb_url::is_special_scheme(&protocol) {
            canon_pathname(&pathname)?
        } else {
            canon_opaque_pathname(&pathname)?
        });
    }
    if let Some(v) = &init.c[SEARCH] {
        let stripped = v.strip_prefix('?').unwrap_or(v);
        result.c[SEARCH] = Some(if pattern { stripped.to_string() } else { canon_search(stripped)? });
    }
    if let Some(v) = &init.c[HASH] {
        let stripped = v.strip_prefix('#').unwrap_or(v);
        result.c[HASH] = Some(if pattern { stripped.to_string() } else { canon_hash(stripped)? });
    }
    Ok(result)
}

// ---- §1.6 constructor string parsing ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Init,
    Protocol,
    Authority,
    Username,
    Password,
    Hostname,
    Port,
    Pathname,
    Search,
    Hash,
    Done,
}

impl State {
    fn component(self) -> Option<usize> {
        Some(match self {
            State::Protocol => PROTOCOL,
            State::Username => USERNAME,
            State::Password => PASSWORD,
            State::Hostname => HOSTNAME,
            State::Port => PORT,
            State::Pathname => PATHNAME,
            State::Search => SEARCH,
            State::Hash => HASH,
            _ => return None,
        })
    }
}

struct CtorParser {
    input: Vec<char>,
    tokens: Vec<Token>,
    result: Init,
    component_start: usize,
    index: usize,
    increment: usize,
    group_depth: usize,
    ipv6_depth: usize,
    special: bool,
    state: State,
}

impl CtorParser {
    fn safe_token(&self, index: usize) -> &Token {
        self.tokens.get(index).unwrap_or_else(|| self.tokens.last().expect("an end token"))
    }

    fn is_non_special_char(&self, index: usize, value: &str) -> bool {
        let t = self.safe_token(index);
        t.value == value && matches!(t.ty, Tok::Char | Tok::EscapedChar | Tok::InvalidChar)
    }

    fn is_search_prefix(&self) -> bool {
        if self.is_non_special_char(self.index, "?") {
            return true;
        }
        if self.tokens[self.index].value != "?" {
            return false;
        }
        let Some(prev) = self.index.checked_sub(1) else { return true };
        !matches!(self.safe_token(prev).ty, Tok::Name | Tok::Regexp | Tok::Close | Tok::Asterisk)
    }

    fn make_component_string(&self) -> String {
        let end = self.tokens[self.index].index;
        let start = self.safe_token(self.component_start).index;
        self.input[start..end].iter().collect()
    }

    fn change_state(&mut self, new: State, skip: usize) {
        if let Some(i) = self.state.component() {
            self.result.c[i] = Some(self.make_component_string());
        }
        use State::*;
        if self.state != Init && new != Done {
            if matches!(self.state, Protocol | Authority | Username | Password)
                && matches!(new, Port | Pathname | Search | Hash)
                && !self.result.has(HOSTNAME)
            {
                self.result.c[HOSTNAME] = Some(String::new());
            }
            if matches!(self.state, Protocol | Authority | Username | Password | Hostname | Port)
                && matches!(new, Search | Hash)
                && !self.result.has(PATHNAME)
            {
                self.result.c[PATHNAME] = Some(if self.special { "/".into() } else { String::new() });
            }
            if matches!(self.state, Protocol | Authority | Username | Password | Hostname | Port | Pathname)
                && new == Hash
                && !self.result.has(SEARCH)
            {
                self.result.c[SEARCH] = Some(String::new());
            }
        }
        self.state = new;
        self.index += skip;
        self.component_start = self.index;
        self.increment = 0;
    }

    fn rewind(&mut self) {
        self.index = self.component_start;
        self.increment = 0;
    }

    fn rewind_and_set(&mut self, state: State) {
        self.rewind();
        self.state = state;
    }

    fn compute_special(&mut self) -> Res<()> {
        let protocol = self.make_component_string();
        let component = compile(&protocol, canon_protocol, &DEFAULT_OPTIONS)?;
        if matches_special_scheme(&component) {
            self.special = true;
        }
        Ok(())
    }
}

/// §1.6 parse a constructor string.
fn parse_constructor_string(input: &str) -> Res<Init> {
    let chars: Vec<char> = input.chars().collect();
    let tokens = tokenize(&chars, Policy::Lenient)?;
    let mut p = CtorParser {
        input: chars,
        tokens,
        result: Init::default(),
        component_start: 0,
        index: 0,
        increment: 1,
        group_depth: 0,
        ipv6_depth: 0,
        special: false,
        state: State::Init,
    };
    while p.index < p.tokens.len() {
        p.increment = 1;
        if p.tokens[p.index].ty == Tok::End {
            if p.state == State::Init {
                p.rewind();
                if p.is_non_special_char(p.index, "#") {
                    p.change_state(State::Hash, 1);
                } else if p.is_search_prefix() {
                    p.change_state(State::Search, 1);
                } else {
                    p.change_state(State::Pathname, 0);
                }
                p.index += p.increment;
                continue;
            }
            if p.state == State::Authority {
                p.rewind_and_set(State::Hostname);
                p.index += p.increment;
                continue;
            }
            p.change_state(State::Done, 0);
            break;
        }
        if p.tokens[p.index].ty == Tok::Open {
            p.group_depth += 1;
            p.index += p.increment;
            continue;
        }
        if p.group_depth > 0 {
            if p.tokens[p.index].ty == Tok::Close {
                p.group_depth -= 1;
            } else {
                p.index += p.increment;
                continue;
            }
        }
        let i = p.index;
        match p.state {
            State::Init => {
                if p.is_non_special_char(i, ":") {
                    p.rewind_and_set(State::Protocol);
                }
            }
            State::Protocol => {
                if p.is_non_special_char(i, ":") {
                    p.compute_special()?;
                    let mut next = State::Pathname;
                    let mut skip = 1;
                    if p.is_non_special_char(i + 1, "/") && p.is_non_special_char(i + 2, "/") {
                        next = State::Authority;
                        skip = 3;
                    } else if p.special {
                        next = State::Authority;
                    }
                    p.change_state(next, skip);
                }
            }
            State::Authority => {
                if p.is_non_special_char(i, "@") {
                    p.rewind_and_set(State::Username);
                } else if p.is_non_special_char(i, "/")
                    || p.is_search_prefix()
                    || p.is_non_special_char(i, "#")
                {
                    p.rewind_and_set(State::Hostname);
                }
            }
            State::Username => {
                if p.is_non_special_char(i, ":") {
                    p.change_state(State::Password, 1);
                } else if p.is_non_special_char(i, "@") {
                    p.change_state(State::Hostname, 1);
                }
            }
            State::Password => {
                if p.is_non_special_char(i, "@") {
                    p.change_state(State::Hostname, 1);
                }
            }
            State::Hostname => {
                if p.is_non_special_char(i, "[") {
                    p.ipv6_depth += 1;
                } else if p.is_non_special_char(i, "]") {
                    p.ipv6_depth = p.ipv6_depth.saturating_sub(1);
                } else if p.is_non_special_char(i, ":") && p.ipv6_depth == 0 {
                    p.change_state(State::Port, 1);
                } else if p.is_non_special_char(i, "/") {
                    p.change_state(State::Pathname, 0);
                } else if p.is_search_prefix() {
                    p.change_state(State::Search, 1);
                } else if p.is_non_special_char(i, "#") {
                    p.change_state(State::Hash, 1);
                }
            }
            State::Port => {
                if p.is_non_special_char(i, "/") {
                    p.change_state(State::Pathname, 0);
                } else if p.is_search_prefix() {
                    p.change_state(State::Search, 1);
                } else if p.is_non_special_char(i, "#") {
                    p.change_state(State::Hash, 1);
                }
            }
            State::Pathname => {
                if p.is_search_prefix() {
                    p.change_state(State::Search, 1);
                } else if p.is_non_special_char(i, "#") {
                    p.change_state(State::Hash, 1);
                }
            }
            State::Search => {
                if p.is_non_special_char(i, "#") {
                    p.change_state(State::Hash, 1);
                }
            }
            State::Hash | State::Done => {}
        }
        p.index += p.increment;
    }
    if p.result.has(HOSTNAME) && !p.result.has(PORT) {
        p.result.c[PORT] = Some(String::new());
    }
    Ok(p.result)
}

// ---- §1.4 high-level operations ----

/// A URL pattern (§1.3).
pub struct UrlPattern {
    pub components: [Component; 8],
}

/// A URLPatternInput: a constructor string or a URLPatternInit.
pub enum Input {
    Str(String),
    Init(Init),
}

/// One component's match (§1.5 create a component match result).
pub struct ComponentResult {
    pub input: String,
    pub groups: Vec<(String, Option<String>)>,
}

impl UrlPattern {
    /// §1.4 create a URL pattern.
    pub fn create(input: Input, base_url: Option<String>, ignore_case: bool) -> Res<UrlPattern> {
        let init = match input {
            Input::Str(s) => {
                let mut init = parse_constructor_string(&s)?;
                if base_url.is_none() && !init.has(PROTOCOL) {
                    return err("a relative pattern needs a base URL");
                }
                if base_url.is_some() {
                    init.base_url = base_url;
                }
                init
            }
            Input::Init(init) => {
                if base_url.is_some() {
                    return err("a base URL argument goes with a pattern string only");
                }
                init
            }
        };
        let mut p = process_init(&init, InitType::Pattern)?;
        for c in p.c.iter_mut() {
            if c.is_none() {
                *c = Some("*".into());
            }
        }
        let protocol = p.c[PROTOCOL].clone().unwrap_or_default();
        if bb_url::is_special_scheme(&protocol)
            && bb_url::default_port(&protocol).map(|d| d.to_string()).as_deref() == p.c[PORT].as_deref()
        {
            p.c[PORT] = Some(String::new());
        }
        let get = |i: usize| p.c[i].clone().unwrap_or_default();
        let protocol_c = compile(&get(PROTOCOL), canon_protocol, &DEFAULT_OPTIONS)?;
        let username = compile(&get(USERNAME), canon_username, &DEFAULT_OPTIONS)?;
        let password = compile(&get(PASSWORD), canon_password, &DEFAULT_OPTIONS)?;
        let hostname = if is_ipv6_hostname(&get(HOSTNAME)) {
            compile(&get(HOSTNAME), canon_ipv6_hostname, &HOSTNAME_OPTIONS)?
        } else {
            compile(&get(HOSTNAME), canon_hostname, &HOSTNAME_OPTIONS)?
        };
        let port = compile(&get(PORT), canon_port_default, &DEFAULT_OPTIONS)?;
        let options = Options { ignore_case, ..DEFAULT_OPTIONS };
        let pathname = if matches_special_scheme(&protocol_c) {
            compile(&get(PATHNAME), canon_pathname, &Options { ignore_case, ..PATHNAME_OPTIONS })?
        } else {
            compile(&get(PATHNAME), canon_opaque_pathname, &options)?
        };
        let search = compile(&get(SEARCH), canon_search, &options)?;
        let hash = compile(&get(HASH), canon_hash, &options)?;
        Ok(UrlPattern {
            components: [protocol_c, username, password, hostname, port, pathname, search, hash],
        })
    }

    pub fn has_regexp_groups(&self) -> bool {
        self.components.iter().any(|c| c.has_regexp_groups)
    }

    /// §1.4 match: Err where the standard throws, Ok(None) for no match, else each
    /// component's result.
    pub fn exec(&self, input: &Input, base_url: Option<&str>) -> Res<Option<Vec<ComponentResult>>> {
        let values: [String; 8] = match input {
            Input::Init(init) => {
                if base_url.is_some() {
                    return err("a base URL argument goes with a URL string only");
                }
                let start = Init { c: std::array::from_fn(|_| Some(String::new())), base_url: None };
                let Ok(applied) = process_init_with(init, InitType::Url, start) else { return Ok(None) };
                std::array::from_fn(|i| applied.c[i].clone().unwrap_or_default())
            }
            Input::Str(s) => {
                let base = match base_url {
                    Some(b) => match bb_url::Url::parse(b) {
                        Ok(u) => Some(u),
                        Err(_) => return Ok(None),
                    },
                    None => None,
                };
                let Ok(url) = bb_url::Url::parse_with_base(s, base.as_ref()) else { return Ok(None) };
                url_components(&url)
            }
        };
        let mut out = Vec::with_capacity(8);
        for (component, value) in self.components.iter().zip(values) {
            let Some(groups) = component.exec(&value) else { return Ok(None) };
            let groups = component.names.iter().cloned().zip(groups).collect();
            out.push(ComponentResult { input: value, groups });
        }
        Ok(Some(out))
    }
}

impl UrlPattern {
    /// Whether `url` matches (match given a URL).
    pub fn test_url(&self, url: &bb_url::Url) -> bool {
        let values = url_components(url);
        self.components.iter().zip(values).all(|(c, v)| c.exec(&v).is_some())
    }
}

/// §4.1 build a URL pattern from a Web IDL value (URLPatternCompatible) given `base`: a
/// URLPattern object's own pattern, else a new one from a dictionary (with `base` as its
/// default baseURL) or a constructor string. Ok(Err) where creating it throws a TypeError.
pub fn build(
    vm: &mut Vm,
    v: &Value,
    base: &str,
) -> JsResult<Result<std::sync::Arc<UrlPattern>, PatternError>> {
    if vm.host_data(v).is_some_and(|(c, _)| c == C::URLPattern as u32) {
        return pattern_of(vm, v).map(Ok);
    }
    let created = if is_dictionary(v) {
        let mut init = init_from(vm, v)?;
        if init.base_url.is_none() {
            init.base_url = Some(base.to_string());
        }
        UrlPattern::create(Input::Init(init), None, false)
    } else {
        let s = crate::host::rstr(vm, v)?;
        UrlPattern::create(Input::Str(s), Some(base.to_string()), false)
    };
    Ok(created.map(std::sync::Arc::new))
}

/// A URL's components as match() reads them.
fn url_components(url: &bb_url::Url) -> [String; 8] {
    [
        url.scheme().to_string(),
        url.username().to_string(),
        url.password().to_string(),
        url.host().map(|h| h.serialize()).unwrap_or_default(),
        url.port().map(|p| p.to_string()).unwrap_or_default(),
        url.pathname(),
        url.query().unwrap_or("").to_string(),
        url.fragment().unwrap_or("").to_string(),
    ]
}

// ---- the URLPattern interface (§1.2) ----

fn type_error<T>(vm: &mut Vm, e: PatternError) -> JsResult<T> {
    vm.type_error(&e.0)
}

/// WebIDL: a value that converts to the URLPatternInit side of a (USVString or
/// URLPatternInit) union (undefined, null and objects).
fn is_dictionary(v: &Value) -> bool {
    matches!(v, Value::Undefined | Value::Null | Value::Object(_))
}

/// Convert a URLPatternInit dictionary (members in lexicographic order, WebIDL §3.2.18).
fn init_from(vm: &mut Vm, v: &Value) -> JsResult<Init> {
    let mut init = Init::default();
    for name in
        ["baseURL", "hash", "hostname", "password", "pathname", "port", "protocol", "search", "username"]
    {
        let value = crate::host::dict_get(vm, v, name)?;
        if value.is_undefined() {
            continue;
        }
        let s = crate::host::rstr(vm, &value)?;
        match NAMES.iter().position(|n| *n == name) {
            Some(i) => init.c[i] = Some(s),
            None => init.base_url = Some(s),
        }
    }
    Ok(init)
}

fn input_from(vm: &mut Vm, v: &Value) -> JsResult<Input> {
    if is_dictionary(v) {
        Ok(Input::Init(init_from(vm, v)?))
    } else {
        Ok(Input::Str(crate::host::rstr(vm, v)?))
    }
}

fn key(name: &str) -> bb_js::vm::PropKey {
    bb_js::vm::PropKey::from_js(bb_js::vm::value::js_str(name))
}

/// A URLPatternInit as a JavaScript object (WebIDL dictionary to JS: present members in
/// lexicographic order).
fn init_object(vm: &mut Vm, init: &Init) -> JsResult<Value> {
    let o = vm.new_object();
    for name in
        ["baseURL", "hash", "hostname", "password", "pathname", "port", "protocol", "search", "username"]
    {
        let value = match NAMES.iter().position(|n| *n == name) {
            Some(i) => init.c[i].clone(),
            None => init.base_url.clone(),
        };
        if let Some(s) = value {
            vm.create_data_property(o, key(name), js(&s))?;
        }
    }
    Ok(Value::Object(o))
}

pub fn ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("URLPattern requires 'new'") };
    // Overload resolution (WebIDL §3.7.2): (input, baseURL, options) when there are three
    // arguments or the second isn't a dictionary; else (input, options).
    let with_base = c.args.len() >= 3 || (c.args.len() == 2 && !is_dictionary(&c.arg(1)));
    let input = input_from(vm, &c.arg(0))?;
    let (base, options) =
        if with_base { (Some(crate::host::rstr(vm, &c.arg(1))?), c.arg(2)) } else { (None, c.arg(1)) };
    let ignore_case = crate::host::dict_get(vm, &options, "ignoreCase")?;
    let ignore_case = vm.to_boolean(&ignore_case);
    let pattern = match UrlPattern::create(input, base, ignore_case) {
        Ok(p) => p,
        Err(e) => return type_error(vm, e),
    };
    let h = host(vm)?;
    let proto = match vm.get(nt, &bb_js::vm::PropKey::lit("prototype"))? {
        Value::Object(p) => Some(p),
        _ => None,
    };
    let id = {
        let mut list = h.url_patterns.borrow_mut();
        list.push(std::sync::Arc::new(pattern));
        list.len() as u64 - 1
    };
    let proto = proto.or_else(|| Some(h.proto(C::URLPattern)));
    Ok(Value::Object(vm.new_host_object(proto, C::URLPattern as u32, id, false)))
}

fn pattern_of(vm: &mut Vm, this: &Value) -> JsResult<std::sync::Arc<UrlPattern>> {
    let (_, id) = this_of(vm, this, C::URLPattern)?;
    let h = host(vm)?;
    let p = h.url_patterns.borrow().get(id as usize).cloned();
    match p {
        Some(p) => Ok(p),
        None => vm.type_error("not a URLPattern"),
    }
}

/// test() and exec(): the match, after converting the arguments.
fn run_match(vm: &mut Vm, c: &NativeCall) -> JsResult<(Input, Option<String>, Option<Vec<ComponentResult>>)> {
    let pattern = pattern_of(vm, &c.this)?;
    let input = input_from(vm, &c.arg(0))?;
    let base = match c.arg(1) {
        Value::Undefined => None,
        v => Some(crate::host::rstr(vm, &v)?),
    };
    match pattern.exec(&input, base.as_deref()) {
        Ok(r) => Ok((input, base, r)),
        Err(e) => type_error(vm, e),
    }
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    for (i, name) in NAMES.iter().enumerate() {
        let f: bb_js::vm::heap::NativeFn = match i {
            0 => |vm, c| component_getter(vm, c, 0),
            1 => |vm, c| component_getter(vm, c, 1),
            2 => |vm, c| component_getter(vm, c, 2),
            3 => |vm, c| component_getter(vm, c, 3),
            4 => |vm, c| component_getter(vm, c, 4),
            5 => |vm, c| component_getter(vm, c, 5),
            6 => |vm, c| component_getter(vm, c, 6),
            _ => |vm, c| component_getter(vm, c, 7),
        };
        attr(vm, proto, name, f, None);
    }
    attr(
        vm,
        proto,
        "hasRegExpGroups",
        |vm, c| {
            let p = pattern_of(vm, &c.this)?;
            Ok(Value::Bool(p.has_regexp_groups()))
        },
        None,
    );
    op(vm, proto, "test", 0, |vm, c| {
        let (_, _, r) = run_match(vm, &c)?;
        Ok(Value::Bool(r.is_some()))
    });
    op(vm, proto, "exec", 0, |vm, c| {
        let (input, base, r) = run_match(vm, &c)?;
        let Some(components) = r else { return Ok(Value::Null) };
        // URLPatternResult, members in lexicographic order.
        let mut inputs = vec![match &input {
            Input::Str(s) => js(s),
            Input::Init(init) => init_object(vm, init)?,
        }];
        if let (Input::Str(_), Some(b)) = (&input, base) {
            inputs.push(js(&b));
        }
        let mut members: Vec<(&str, Value)> = Vec::new();
        for (name, cr) in NAMES.iter().zip(components) {
            let o = vm.new_object();
            let groups = vm.new_object();
            for (k, v) in cr.groups {
                let v = v.map_or(Value::Undefined, |s| js(&s));
                vm.create_data_property(groups, key(&k), v)?;
            }
            vm.create_data_property(o, key("groups"), Value::Object(groups))?;
            vm.create_data_property(o, key("input"), js(&cr.input))?;
            members.push((name, Value::Object(o)));
        }
        let arr = vm.new_array(inputs);
        members.push(("inputs", Value::Object(arr)));
        members.sort_by(|a, b| a.0.cmp(b.0));
        let result = vm.new_object();
        for (name, v) in members {
            vm.create_data_property(result, key(name), v)?;
        }
        Ok(Value::Object(result))
    });
}

fn component_getter(vm: &mut Vm, c: NativeCall, i: usize) -> R {
    let p = pattern_of(vm, &c.this)?;
    Ok(js(&p.components[i].pattern))
}
