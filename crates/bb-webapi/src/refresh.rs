//! Declarative refresh (HTML §4.2.5.3 `<meta http-equiv=refresh>` and §7.4.2.3.7's `Refresh`
//! header): after the document has loaded and the given time has passed, its navigable goes
//! to the URL (or loads the document again), replacing its session history entry.

use std::rc::Rc;

use bb_dom::{Document, NodeId};
use bb_js::Vm;
use bb_url::Url;

use crate::host::{encoding_parse_url, with_doc, Host, ReadyState};

/// Longest wait kept, in seconds (some 30 years: a refresh that never comes).
const MAX_SECONDS: f64 = 1e9;

/// A document's refresh. Only its first one counts ("will declaratively refresh").
pub struct Refresh {
    url: Url,
    delay_ms: f64,
    /// When it comes due, once the document has completely loaded.
    due: Option<f64>,
    done: bool,
}

/// The shared declarative refresh steps' parser (steps 2–11): the time in seconds and the URL
/// string (None: the document's own URL). None if the input isn't a refresh.
fn parse(input: &str) -> Option<(f64, Option<&str>)> {
    let space = |c: char| c.is_ascii_whitespace();
    let s = input.trim_start_matches(space);
    let digits = s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 && !s.starts_with('.') {
        return None;
    }
    let time = s[..digits].parse::<f64>().unwrap_or(0.0).min(MAX_SECONDS);
    // A fraction is allowed and ignored.
    let s = s[digits..].trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    if s.is_empty() {
        return Some((time, None));
    }
    if !s.starts_with(|c: char| c == ';' || c == ',' || space(c)) {
        return None;
    }
    let s = s.trim_start_matches(space);
    let s = s.strip_prefix([';', ',']).unwrap_or(s).trim_start_matches(space);
    if s.is_empty() {
        return Some((time, None));
    }
    // An optional "url =" before the URL; anything short of it is part of the URL.
    let after_url = s
        .get(..3)
        .filter(|p| p.eq_ignore_ascii_case("url"))
        .and_then(|_| s[3..].trim_start_matches(space).strip_prefix('='))
        .map(|r| r.trim_start_matches(space));
    let s = after_url.unwrap_or(s);
    // A quoted URL ends at the closing quote.
    let url = match s.chars().next() {
        Some(q @ ('"' | '\'')) => s[1..].split(q).next().unwrap_or(""),
        _ => s,
    };
    Some((time, Some(url)))
}

/// The shared declarative refresh steps for the window's document with `input`.
pub fn declare(h: &Host, input: &str) {
    if h.refresh.borrow().is_some() {
        return;
    }
    let Some((seconds, url)) = parse(input) else { return };
    let url = match url {
        Some(u) => encoding_parse_url(h, h.main(), u),
        None => Some(h.url.borrow().clone()),
    };
    let Some(url) = url.filter(|u| u.scheme() != "javascript") else { return };
    let delay_ms = seconds * 1000.0;
    // A <meta> added to a loaded document counts from its insertion.
    let due = (h.ready_state.get() == ReadyState::Complete).then(|| h.embedder.now_ms() + delay_ms);
    *h.refresh.borrow_mut() = Some(Refresh { url, delay_ms, due, done: false });
}

/// The document has completely loaded: its refresh's time starts.
pub fn loaded(h: &Host) {
    if let Some(r) = h.refresh.borrow_mut().as_mut() {
        r.due.get_or_insert(h.embedder.now_ms() + r.delay_ms);
    }
}

/// When the window's refresh comes due, if it has one waiting.
pub fn due(h: &Host) -> Option<f64> {
    h.refresh.borrow().as_ref().filter(|r| !r.done).and_then(|r| r.due)
}

/// Navigate if the refresh has come due (unless the document's sandbox has the sandboxed
/// automatic features browsing context flag).
pub fn run(vm: &mut Vm, h: &Rc<Host>) -> bool {
    if due(h).is_none_or(|t| t > h.embedder.now_ms()) {
        return false;
    }
    let url = h.refresh.borrow_mut().as_mut().map(|r| {
        r.done = true;
        r.url.clone()
    });
    if let Some(url) = url.filter(|_| !crate::sandbox::has(h, crate::sandbox::AUTOMATIC_FEATURES)) {
        // (To the document itself it is a reload, as in other browsers.)
        if *h.url.borrow() == url && url.fragment().is_none() {
            crate::frames::reload(vm, h, h, Default::default());
        } else {
            crate::frames::navigate_with(vm, h, h, url, true);
        }
    }
    true
}

/// `<meta http-equiv=refresh>` elements among nodes inserted into the window's document
/// (`descendants`: with what's in them), but not into its shadow trees.
pub fn inserted(vm: &mut Vm, h: &Host, nodes: &[NodeId], descendants: bool) {
    if h.refresh.borrow().is_some() {
        return;
    }
    let found = with_doc(vm, h, h.main(), |d| {
        let content = |x: NodeId| {
            let refresh = d.is_html(x, "meta")
                && d.attr(x, "http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh"))
                && d.ancestors(x).last() == Some(Document::ROOT);
            refresh.then(|| d.attr(x, "content").filter(|c| !c.is_empty()).map(str::to_string)).flatten()
        };
        let mut out = Vec::new();
        for &n in nodes {
            if descendants {
                out.extend(d.shadow_including_descendants(n).into_iter().filter_map(content));
            } else {
                out.extend(content(n));
            }
        }
        out
    });
    for content in found.unwrap_or_default() {
        declare(h, &content);
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn refresh_values() {
        for (input, want) in [
            ("", None),
            ("; foo", None),
            ("1url=foo", None),
            ("-1; url=foo", None),
            ("5", Some((5.0, None))),
            (" 1 ;", Some((1.0, None))),
            (".9; url=foo", Some((0.0, Some("foo")))),
            ("1.5; url=foo", Some((1.0, Some("foo")))),
            ("0;URL = 'a b' c", Some((0.0, Some("a b")))),
            ("1; url=\"foo'bar", Some((1.0, Some("foo'bar")))),
            ("1 url foo", Some((1.0, Some("url foo")))),
            ("1; ürl=x", Some((1.0, Some("ürl=x")))),
            ("99999999999999999999999; x", Some((super::MAX_SECONDS, Some("x")))),
        ] {
            assert_eq!(parse(input), want, "{input:?}");
        }
    }
}
