//! Structured Field Values for HTTP (RFC 9651): parsing a Dictionary (§4.2.2), which headers
//! such as Integrity-Policy, Reporting-Endpoints and Signature-Input are, and serializing its
//! members (§4.1), which message signatures cover.

/// A bare item (§3.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Integer(i64),
    /// In thousandths.
    Decimal(i64),
    Token(String),
    String(String),
    Bytes(Vec<u8>),
    Boolean(bool),
    Date(i64),
    Display(String),
}

/// Parameters (§3.1.2), in order.
pub type Params = Vec<(String, Item)>;

/// A dictionary member's value (§3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Member {
    Item(Item, Params),
    InnerList(Vec<(Item, Params)>, Params),
}

pub type Dictionary = Vec<(String, Member)>;

/// Parameter or member `key` of a map.
pub fn get<'a, T>(map: &'a [(String, T)], key: &str) -> Option<&'a T> {
    map.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// The fields `name` in `headers` as one value (RFC 9110 §5.3): None if there are none.
pub fn combined(headers: &[(String, String)], name: &str) -> Option<String> {
    let fields: Vec<&str> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim_matches([' ', '\t']))
        .collect();
    (!fields.is_empty()).then(|| fields.join(", "))
}

/// The dictionary that `name`'s fields in `headers` make up together (Fetch §2.2.2 "get a
/// structured field value"): None without such a field, or if it doesn't parse.
pub fn dictionary(headers: &[(String, String)], name: &str) -> Option<Dictionary> {
    parse_dictionary(&combined(headers, name)?)
}

/// Serialize bare item `item` (§4.1.3.1).
pub fn serialize_item(item: &Item) -> String {
    match item {
        Item::Integer(n) => n.to_string(),
        Item::Decimal(n) => {
            let fraction = format!("{:03}", n.unsigned_abs() % 1000);
            let fraction = match fraction.trim_end_matches('0') {
                "" => "0",
                f => f,
            };
            format!("{}{}.{fraction}", if *n < 0 { "-" } else { "" }, n.unsigned_abs() / 1000)
        }
        Item::Token(t) => t.clone(),
        Item::String(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
        Item::Bytes(b) => format!(":{}:", crate::window::base64_encode(b)),
        Item::Boolean(b) => format!("?{}", u8::from(*b)),
        Item::Date(n) => format!("@{n}"),
        Item::Display(s) => {
            let mut out = String::from("%\"");
            for &b in s.as_bytes() {
                match b {
                    b'%' | b'"' | 0..=0x1f | 0x7f.. => out.push_str(&format!("%{b:02x}")),
                    b => out.push(b as char),
                }
            }
            out.push('"');
            out
        }
    }
}

/// §4.1.1.2 "serializing parameters".
pub fn serialize_params(params: &Params) -> String {
    let one = |(k, v): &(String, Item)| match v {
        Item::Boolean(true) => format!(";{k}"),
        v => format!(";{k}={}", serialize_item(v)),
    };
    params.iter().map(one).collect()
}

/// A member's value, serialized with its parameters.
pub fn serialize_member(member: &Member) -> String {
    match member {
        Member::Item(item, params) => serialize_item(item) + &serialize_params(params),
        Member::InnerList(items, params) => {
            let items: Vec<String> =
                items.iter().map(|(i, p)| serialize_item(i) + &serialize_params(p)).collect();
            format!("({}){}", items.join(" "), serialize_params(params))
        }
    }
}

/// §4.1.2 "serializing a dictionary".
pub fn serialize_dictionary(dict: &Dictionary) -> String {
    let one = |(k, v): &(String, Member)| match v {
        Member::Item(Item::Boolean(true), params) => format!("{k}{}", serialize_params(params)),
        v => format!("{k}={}", serialize_member(v)),
    };
    dict.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// §4.2 "parsing structured fields" for a Dictionary.
pub fn parse_dictionary(value: &str) -> Option<Dictionary> {
    let mut p = Parser { rest: value.as_bytes() };
    p.skip(b" ");
    let mut members: Dictionary = Vec::new();
    while !p.rest.is_empty() {
        let key = p.key()?;
        let value = if p.eat(b'=') {
            if p.peek() == Some(b'(') {
                let items = p.inner_list()?;
                Member::InnerList(items, p.parameters()?)
            } else {
                let item = p.bare_item()?;
                Member::Item(item, p.parameters()?)
            }
        } else {
            Member::Item(Item::Boolean(true), p.parameters()?)
        };
        // A later member with the same key replaces the earlier one.
        members.retain(|(k, _)| *k != key);
        members.push((key, value));
        p.skip(b" \t");
        if p.rest.is_empty() {
            return Some(members);
        }
        if !p.eat(b',') {
            return None;
        }
        p.skip(b" \t");
        // (A trailing comma.)
        if p.rest.is_empty() {
            return None;
        }
    }
    Some(members)
}

struct Parser<'a> {
    rest: &'a [u8],
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.rest.first().copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        let found = self.peek() == Some(b);
        if found {
            self.rest = &self.rest[1..];
        }
        found
    }

    fn skip(&mut self, set: &[u8]) {
        self.take(|b| set.contains(&b));
    }

    fn take(&mut self, pred: impl Fn(u8) -> bool) -> &'a [u8] {
        let n = self.rest.iter().position(|&b| !pred(b)).unwrap_or(self.rest.len());
        let (taken, rest) = self.rest.split_at(n);
        self.rest = rest;
        taken
    }

    /// §4.2.3.3 "parsing a key".
    fn key(&mut self) -> Option<String> {
        if !self.peek().is_some_and(|b| b.is_ascii_lowercase() || b == b'*') {
            return None;
        }
        let key = self
            .take(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'*'));
        Some(String::from_utf8_lossy(key).into_owned())
    }

    /// §4.2.1.2 "parsing an inner list", without its own parameters.
    fn inner_list(&mut self) -> Option<Vec<(Item, Params)>> {
        if !self.eat(b'(') {
            return None;
        }
        let mut items = Vec::new();
        loop {
            self.skip(b" ");
            if self.eat(b')') {
                return Some(items);
            }
            let item = self.bare_item()?;
            items.push((item, self.parameters()?));
            if !matches!(self.peek(), Some(b' ' | b')')) {
                return None;
            }
        }
    }

    /// §4.2.3.2 "parsing parameters".
    fn parameters(&mut self) -> Option<Params> {
        let mut params = Params::new();
        while self.eat(b';') {
            self.skip(b" ");
            let key = self.key()?;
            let value = if self.eat(b'=') { self.bare_item()? } else { Item::Boolean(true) };
            // (A repeated key keeps its first place, with its last value.)
            match params.iter_mut().find(|(k, _)| *k == key) {
                Some(p) => p.1 = value,
                None => params.push((key, value)),
            }
        }
        Some(params)
    }

    /// §4.2.3.1 "parsing a bare item".
    fn bare_item(&mut self) -> Option<Item> {
        match self.peek()? {
            b'-' | b'0'..=b'9' => self.number(),
            b'"' => self.string().map(Item::String),
            b'*' | b'a'..=b'z' | b'A'..=b'Z' => {
                // §4.2.6: a tchar (RFC 9110 §5.6.2), ":" or "/".
                let token = self.take(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~:/".contains(&b));
                Some(Item::Token(String::from_utf8_lossy(token).into_owned()))
            }
            b':' => {
                self.eat(b':');
                let encoded = self.take(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
                if !self.eat(b':') {
                    return None;
                }
                crate::window::base64_decode(std::str::from_utf8(encoded).ok()?).map(Item::Bytes)
            }
            b'?' => {
                self.eat(b'?');
                match (self.eat(b'1'), self.eat(b'0')) {
                    (true, false) => Some(Item::Boolean(true)),
                    (false, true) => Some(Item::Boolean(false)),
                    _ => None,
                }
            }
            b'@' => {
                // A date is an Integer (§4.2.9).
                self.eat(b'@');
                match self.number()? {
                    Item::Integer(n) => Some(Item::Date(n)),
                    _ => None,
                }
            }
            b'%' => self.display_string().map(Item::Display),
            _ => None,
        }
    }

    /// §4.2.4 "parsing an integer or decimal".
    fn number(&mut self) -> Option<Item> {
        let sign = if self.eat(b'-') { -1 } else { 1 };
        let digits = |b: &[u8]| b.iter().fold(0i64, |n, d| n * 10 + i64::from(d - b'0'));
        let whole = self.take(|b| b.is_ascii_digit());
        if whole.is_empty() || whole.len() > 15 {
            return None;
        }
        if !self.eat(b'.') {
            return Some(Item::Integer(sign * digits(whole)));
        }
        let fraction = self.take(|b| b.is_ascii_digit());
        if whole.len() > 12 || !(1..=3).contains(&fraction.len()) {
            return None;
        }
        let scale = [100, 10, 1][fraction.len() - 1];
        Some(Item::Decimal(sign * (digits(whole) * 1000 + digits(fraction) * scale)))
    }

    /// §4.2.5 "parsing a string".
    fn string(&mut self) -> Option<String> {
        if !self.eat(b'"') {
            return None;
        }
        let mut out = String::new();
        loop {
            let b = self.peek()?;
            self.rest = &self.rest[1..];
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let escaped = self.peek().filter(|b| matches!(b, b'"' | b'\\'))?;
                    self.rest = &self.rest[1..];
                    out.push(escaped as char);
                }
                0x20..=0x7e => out.push(b as char),
                _ => return None,
            }
        }
    }

    /// §4.2.10 "parsing a display string".
    fn display_string(&mut self) -> Option<String> {
        if !self.eat(b'%') || !self.eat(b'"') {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(b) = self.peek() {
            self.rest = &self.rest[1..];
            match b {
                b'"' => return String::from_utf8(bytes).ok(),
                b'%' => {
                    let hex = |b: Option<&u8>| match b {
                        Some(b @ b'0'..=b'9') => Some(b - b'0'),
                        Some(b @ b'a'..=b'f') => Some(b - b'a' + 10),
                        _ => None,
                    };
                    let (Some(hi), Some(lo)) = (hex(self.rest.first()), hex(self.rest.get(1))) else {
                        return None;
                    };
                    self.rest = &self.rest[2..];
                    bytes.push(hi << 4 | lo);
                }
                0x20..=0x7e => bytes.push(b),
                _ => return None,
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(t: &str) -> Item {
        Item::Token(t.into())
    }

    fn item(i: Item) -> Member {
        Member::Item(i, vec![])
    }

    #[test]
    fn dictionaries() {
        assert_eq!(parse_dictionary(""), Some(vec![]));
        assert_eq!(
            parse_dictionary("  a=(x \"y\\\"z\" );p=1, b, c=?0;q ,d=text/css"),
            Some(vec![
                (
                    "a".into(),
                    Member::InnerList(
                        vec![(token("x"), vec![]), (Item::String("y\"z".into()), vec![])],
                        vec![("p".into(), Item::Integer(1))]
                    )
                ),
                ("b".into(), item(Item::Boolean(true))),
                ("c".into(), Member::Item(Item::Boolean(false), vec![("q".into(), Item::Boolean(true))])),
                ("d".into(), item(token("text/css"))),
            ])
        );
        // The last of a key's members counts.
        assert_eq!(parse_dictionary("a=x, a=y"), Some(vec![("a".into(), item(token("y")))]));
        for ok in ["a=1", "a=-1.25", "a=:aGk=:", "a=@1659578233", "a=%\"f%c3%bc\"", "*a=(1 2;x=3)", "a=()"] {
            assert!(parse_dictionary(ok).is_some(), "{ok}");
        }
    }

    #[test]
    fn malformed_dictionaries() {
        for bad in [
            "a=",
            "a=(x",
            "a=(x,y)",
            "a=('x')",
            "a=x,",
            "A=x",
            "a=x b=y",
            "a=\"x",
            "a=\"\\x\"",
            "a=?2",
            "a=1.",
            "a=1.1234",
            "a=1234567890123456",
            "a=@1.5",
            "a=%\"%C3\"",
            "a=%\"%c3\"",
            "a=:x",
            "a=x;",
            "a=(x\"y\")",
            "a=\u{e9}",
            ",",
            "=",
        ] {
            assert_eq!(parse_dictionary(bad), None, "{bad}");
        }
    }

    #[test]
    fn serialization() {
        for (value, canonical) in [
            ("a=1,b=-0.250;x, c;y=2", "a=1, b=-0.25;x, c;y=2"),
            ("a=( \"x\\\\\"  tok;p=\"q\" );z=?0", "a=(\"x\\\\\" tok;p=\"q\");z=?0"),
            ("a=:aGk:, b=@-5, c=%\"f%c3%bc%22\"", "a=:aGk=:, b=@-5, c=%\"f%c3%bc%22\""),
            ("a=1;p=1;q;p=2, b=3.0", "a=1;p=2;q, b=3.0"),
            ("a=?1, a=()", "a=()"),
        ] {
            let dict = parse_dictionary(value).unwrap();
            assert_eq!(serialize_dictionary(&dict), canonical);
            assert_eq!(parse_dictionary(canonical), Some(dict));
        }
    }

    #[test]
    fn random_input_never_panics() {
        let alphabet = b"ab=(),; \t\"\\?01-.:@%*c3\xc3";
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            let mut bytes = Vec::new();
            for _ in 0..(seed % 24) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                bytes.push(alphabet[(seed >> 32) as usize % alphabet.len()]);
            }
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            if let Some(d) = parse_dictionary(&String::from_utf8_lossy(&bytes)) {
                assert_eq!(parse_dictionary(&serialize_dictionary(&d)), Some(d));
            }
        }
    }

    #[test]
    fn fields_combine() {
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        let headers = [h("X", "a=1"), h("Other", "("), h("x", "b=y")];
        assert_eq!(dictionary(&headers, "x").map(|d| d.len()), Some(2));
        assert_eq!(dictionary(&headers, "y"), None);
        assert_eq!(dictionary(&headers, "other"), None);
    }
}
