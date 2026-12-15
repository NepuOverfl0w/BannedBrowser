//! External style sheets of `<link rel=stylesheet>` (HTML §4.6.7 "link type stylesheet"),
//! fetched through Fetch when the embedder doesn't load the page's style sheets itself
//! (`Embedder::preloads_stylesheets`): the request (destination "style", initiator type
//! "link"), the load event it delays, and the `load` or `error` event at the element.
//!
//! The style sheet's rules are the embedder's: it styles the document from the same links.

use std::collections::HashMap;

use bb_dom::{Document, NodeId};
use bb_js::{JsResult, Vm};

use crate::host::{with_doc, wrap, Host, NodeRef};

/// A window's stylesheet links: the current fetch of each, and the fetches in flight.
#[derive(Default)]
pub struct Links {
    /// Each link's current run of "fetch and process the linked resource", by node (a later
    /// run, or a change that stops the link's loading, supersedes the earlier one).
    current: HashMap<u64, u64>,
    next: u64,
    /// Fetches in flight; each delays the load event (HTML §4.6.7: "the element must delay
    /// the load event of the element's node document until all the attempts to obtain the
    /// resource and its critical subresources are complete").
    pending: u32,
    /// The load event waits for them.
    load_waiting: bool,
}

/// What a link asks for, when it's an external style sheet link that loads.
struct Wanted {
    href: String,
    cors: Option<&'static str>,
    referrer_policy: String,
    blocking: bool,
}

fn wanted(d: &Document, n: NodeId) -> Option<Wanted> {
    if !d.is_html(n, "link") || !d.is_connected(n) {
        return None;
    }
    let rel = d.attr(n, "rel")?.to_ascii_lowercase();
    let rels: Vec<&str> = rel.split_ascii_whitespace().collect();
    // An alternative style sheet isn't enabled here, and a disabled link isn't fetched
    // (HTML §4.6.7: "If the element's disabled attribute is set, then return").
    if !rels.contains(&"stylesheet") || rels.contains(&"alternate") || d.attr(n, "disabled").is_some() {
        return None;
    }
    // A type that isn't a supported styling language isn't fetched (HTML §4.6.7).
    if let Some(ty) = d.attr(n, "type") {
        let essence = ty.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if !essence.is_empty() && essence != "text/css" {
            return None;
        }
    }
    let href = d.attr(n, "href")?.to_string();
    if href.is_empty() {
        return None;
    }
    // HTML §2.5.4: the crossorigin attribute's state.
    let cors = d.attr(n, "crossorigin").map(|v| {
        if v.eq_ignore_ascii_case("use-credentials") {
            "include"
        } else {
            "same-origin"
        }
    });
    let referrer_policy = d.attr(n, "referrerpolicy").unwrap_or("").to_ascii_lowercase();
    // HTML "render-blocking": explicitly (blocking=render), or implicitly as a style sheet
    // link the parser inserted (here: one added before the body exists).
    let explicit = d
        .attr(n, "blocking")
        .is_some_and(|v| v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("render")));
    Some(Wanted { href, cors, referrer_policy, blocking: explicit || d.body().is_none() })
}

/// HTML §4.6.7 "fetch and process the linked resource" for link `n`, when it became
/// connected or one of its attributes changed: a new fetch, or none if it no longer loads
/// a style sheet (an earlier fetch's events no longer fire).
pub fn process(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    if n.doc != h.main() || h.embedder.preloads_stylesheets() {
        return Ok(());
    }
    let wanted = with_doc(vm, h, n.doc, |d| wanted(d, n.id))?;
    let generation = {
        let mut links = h.links.borrow_mut();
        links.next += 1;
        let g = links.next;
        if wanted.is_some() {
            links.current.insert(n.pack(), g);
        } else {
            links.current.remove(&n.pack());
        }
        g
    };
    let Some(w) = wanted else { return Ok(()) };
    let base = crate::host::base_url(h, n.doc);
    // A URL that doesn't parse isn't fetched.
    let Ok(url) = bb_url::Url::parse_with_base(w.href.trim(), Some(&base)) else {
        h.links.borrow_mut().current.remove(&n.pack());
        return Ok(());
    };
    h.links.borrow_mut().pending += 1;
    crate::net::start_style(vm, h, url, w.referrer_policy, w.cors, n, generation, w.blocking);
    Ok(())
}

/// Process the stylesheet links among `nodes` and their descendants (inserted into a
/// window's document, or put there by the parser).
pub fn inserted(vm: &mut Vm, h: &Host, nodes: &[NodeId], descendants: bool) {
    if h.embedder.preloads_stylesheets() {
        return;
    }
    let links: Vec<NodeId> = match with_doc(vm, h, h.main(), |d| {
        let mut out = Vec::new();
        for &n in nodes {
            if descendants {
                out.extend(d.shadow_including_descendants(n).into_iter().filter(|&x| d.is_html(x, "link")));
            } else if d.is_html(n, "link") {
                out.push(n);
            }
        }
        out
    }) {
        Ok(v) => v,
        Err(_) => return,
    };
    for id in links {
        let n = NodeRef { doc: h.main(), id };
        // The parser's nodes (and those script made since) are looked at after each run:
        // a link that has its fetch already (inserted by script) isn't fetched again.
        if !descendants && h.links.borrow().current.contains_key(&n.pack()) {
            continue;
        }
        if let Err(e) = process(vm, h, n) {
            crate::events::report_exception(vm, e);
        }
    }
}

/// The style sheet's response arrived (HTML §4.6.7 "process the linked resource"): it's
/// a style sheet if the fetch succeeded with an ok status and its type is text/css (any
/// type, for a CORS-same-origin response in a quirks mode document); then `load` fires,
/// else `error`, if the link still wants it.
pub fn fetched(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    generation: u64,
    result: Result<crate::net::HttpResponse, String>,
    opaque: bool,
) -> JsResult<()> {
    let current = {
        let mut links = h.links.borrow_mut();
        links.pending = links.pending.saturating_sub(1);
        links.current.get(&n.pack()) == Some(&generation)
    };
    let mut fired = Ok(());
    let connected = with_doc(vm, h, n.doc, |d| d.is_connected(n.id)).unwrap_or(false);
    if current && connected {
        let quirks = with_doc(vm, h, n.doc, |d| d.quirks_mode == bb_dom::QuirksMode::Quirks).unwrap_or(false);
        let ok = match &result {
            Ok(resp)
                if resp.body_error.is_none() && (resp.status == 0 || (200..300).contains(&resp.status)) =>
            {
                let essence = crate::perf::header_values(&resp.headers, "content-type")
                    .split([';', ','])
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                essence == "text/css" || (quirks && !opaque)
            }
            _ => false,
        };
        let target = wrap(vm, h, n)?;
        fired =
            crate::events::fire(vm, h, target, if ok { "load" } else { "error" }, false, false).map(|_| ());
    }
    finish_waiting_load(vm, h);
    fired
}

/// The document's load event, held back while style sheets load.
pub fn hold_load(h: &Host) -> bool {
    let mut links = h.links.borrow_mut();
    if links.pending > 0 {
        links.load_waiting = true;
        return true;
    }
    false
}

fn finish_waiting_load(vm: &mut Vm, h: &Host) {
    let fire = {
        let mut links = h.links.borrow_mut();
        let fire = links.pending == 0 && links.load_waiting;
        if fire {
            links.load_waiting = false;
        }
        fire
    };
    if fire {
        crate::loader::fire_load(vm, h);
    }
}
