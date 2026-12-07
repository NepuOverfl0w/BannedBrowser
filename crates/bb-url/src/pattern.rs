//! The URL Pattern Standard's canonicalization callbacks (urlpattern.spec.whatwg.org §3.1):
//! one URL component at a time, through the basic URL parser with a state override on a
//! dummy URL. Each returns None where the standard throws a TypeError.

use crate::percent::{utf8_percent_encode, EncodeSet};
use crate::{Path, State, Url};

/// §1.5 create a dummy URL.
fn dummy() -> Url {
    Url::parse("https://dummy.invalid/").expect("the dummy URL parses")
}

/// Canonicalize a protocol: the scheme of `value` followed by `://dummy.invalid/`.
pub fn protocol(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    Url::parse(&format!("{value}://dummy.invalid/")).map(|u| u.scheme).ok()
}

/// Canonicalize a username (the username setter's percent-encoding).
pub fn username(value: &str) -> String {
    utf8_percent_encode(value, EncodeSet::Userinfo)
}

/// Canonicalize a password.
pub fn password(value: &str) -> String {
    utf8_percent_encode(value, EncodeSet::Userinfo)
}

/// Canonicalize a hostname: the hostname state override on the dummy URL.
pub fn hostname(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    let mut url = dummy();
    if !url.parse_override(value, State::Hostname) {
        return None;
    }
    Some(url.host.as_ref().map(|h| h.serialize()).unwrap_or_default())
}

/// Canonicalize a port, for `protocol`'s default port when given.
pub fn port(value: &str, protocol: Option<&str>) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    // The port state ends at the first non-digit; with nothing before it, the value is
    // not a port (the state override returns failure for an empty buffer).
    if !value.chars().find(|c| !matches!(c, '\t' | '\n' | '\r')).is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut url = dummy();
    url.scheme = protocol.unwrap_or("").to_string();
    if !url.parse_override(value, State::Port) {
        return None;
    }
    Some(url.port.map(|p| p.to_string()).unwrap_or_default())
}

/// Canonicalize a pathname: the path start state override on the dummy URL, without the
/// leading slash the parser would add to a piece of a pathname.
pub fn pathname(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let leading_slash = value.starts_with('/');
    let modified = if leading_slash { value.to_string() } else { format!("/-{value}") };
    let mut url = dummy();
    url.path = Path::List(Vec::new());
    url.parse_override(&modified, State::PathStart);
    let result = url.pathname();
    if leading_slash {
        result
    } else {
        result.chars().skip(2).collect()
    }
}

/// Canonicalize an opaque pathname: the opaque path state override.
pub fn opaque_pathname(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    let mut url = dummy();
    url.path = Path::Opaque(String::new());
    if !url.parse_override(value, State::OpaquePath) {
        return None;
    }
    Some(url.pathname())
}

/// Canonicalize a search: the query state override.
pub fn search(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let mut url = dummy();
    url.query = Some(String::new());
    url.parse_override(value, State::Query);
    url.query.unwrap_or_default()
}

/// Canonicalize a hash: the fragment state override.
pub fn hash(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let mut url = dummy();
    url.fragment = Some(String::new());
    url.parse_override(value, State::Fragment);
    url.fragment.unwrap_or_default()
}
