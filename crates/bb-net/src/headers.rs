//! A case-insensitive, order-preserving header list.
//! Field values use isomorphic byte strings (one U+0000–U+00FF scalar per byte),
//! not UTF-8 text. HTTP serialization/HPACK preserve these octets.

/// Fetch §2.2.2 / Infra §4.6 "isomorphic decode".
pub(crate) fn decode_value(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

/// Infra §4.6 "isomorphic encode": reject non-byte scalars instead of truncating
/// or double-encoding them as UTF-8.
pub(crate) fn encode_value(value: &str) -> Option<Vec<u8>> {
    value.chars().map(|ch| u8::try_from(ch as u32).ok()).collect()
}

/// RFC 9110 §§5.1, 5.6.2: a field name is a nonempty token.
pub(crate) fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.iter().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte))
}

/// Fetch §2.2.2 "header value" / RFC 9110 §5.5: NUL, CR and LF are fatal.
/// Retain other legacy field bytes, including VT/FF, rather than applying Unicode
/// whitespace normalization. HTTP/2 applies its stricter field grammar below.
pub(crate) fn valid_value(value: &[u8]) -> bool {
    !value.iter().any(|byte| matches!(byte, 0 | b'\r' | b'\n'))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    list: Vec<(String, String)>,
}

impl Headers {
    /// RFC 9110 §5: request fields must not inject a line or contain non-byte
    /// Unicode. Validate before opening a connection (and on every redirect).
    pub(crate) fn valid_request(&self) -> bool {
        self.list.iter().all(|(name, value)| {
            !name.is_empty()
                && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
                && value.chars().all(|ch| ch as u32 <= 255 && !matches!(ch, '\0' | '\r' | '\n'))
        })
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// First value for `name` (case-insensitive).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.list.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// All values for `name`.
    pub fn get_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.list.iter().filter(move |(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Values for `name` combined with `, ` (Fetch "get" semantics).
    pub fn get_combined(&self, name: &str) -> Option<String> {
        let v: Vec<&str> = self.get_all(name).collect();
        if v.is_empty() {
            None
        } else {
            Some(v.join(", "))
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Replace all values for `name` with `value`.
    pub fn set(&mut self, name: &str, value: &str) {
        self.remove(name);
        self.list.push((name.to_string(), value.to_string()));
    }

    pub fn append(&mut self, name: &str, value: &str) {
        self.list.push((name.to_string(), value.to_string()));
    }

    /// RFC 9112 §5.2: unfold onto only the immediately preceding field, retaining
    /// duplicate fields (especially separate Set-Cookie values).
    pub(crate) fn append_continuation(&mut self, value: &str) -> bool {
        let Some((_, last)) = self.list.last_mut() else { return false };
        last.push(' ');
        last.push_str(value);
        true
    }

    pub fn remove(&mut self, name: &str) {
        self.list.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.list.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Whether a comma-separated header contains `token` (case-insensitive).
    pub fn has_token(&self, name: &str, token: &str) -> bool {
        self.get_all(name).flat_map(|v| v.split(',')).any(|t| t.trim().eq_ignore_ascii_case(token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn case_insensitive() {
        let mut h = Headers::new();
        h.append("Content-Type", "text/html");
        h.append("Set-Cookie", "a=1");
        h.append("set-cookie", "b=2");
        assert_eq!(h.get("content-type"), Some("text/html"));
        assert_eq!(h.get_all("SET-COOKIE").count(), 2);
        h.set("CONTENT-TYPE", "text/plain");
        assert_eq!(h.get("Content-Type"), Some("text/plain"));
        assert_eq!(h.len(), 3);
    }
}
