//! Render blocking (HTML §2.5.8 blocking attributes, §3.1.8 "render-blocked"): while a
//! document waits for something it can't be shown without, it has no rendering updates (no
//! animation frames, no paint timing).
//!
//! What blocks is recorded when its fetch or its processing starts. Whether it still does
//! (it is connected, its attributes still ask for it) is looked at when rendering would
//! happen.

use std::cell::{Cell, RefCell};

use bb_dom::{Document, NodeId};

use crate::host::{base_url, Host, NodeRef, ReadyState};

/// The longest a document stays render-blocked, in milliseconds (HTML §3.1.8: "an
/// implementation-defined timeout value").
const TIMEOUT: f64 = 30_000.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A script or style sheet that hasn't come yet.
    Resource,
    /// A `<link rel=expect>` whose element hasn't been parsed (HTML §4.6.7.7).
    Expect,
}

/// A document's render-blocking element set.
#[derive(Default)]
pub struct RenderBlocking {
    elements: RefCell<Vec<(NodeRef, Kind)>>,
    /// When the document was first found render-blocked (`now_ms`).
    since: Cell<Option<f64>>,
}

fn has_token(d: &Document, n: NodeId, attr: &str, token: &str) -> bool {
    d.attr(n, attr).is_some_and(|v| v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case(token)))
}

/// Whether element `n` asks to block rendering (`blocking=render`).
pub fn explicit(d: &Document, n: NodeId) -> bool {
    has_token(d, n, "blocking", "render")
}

/// HTML §3.1.8 "allows adding render-blocking elements": an HTML document without a body. A
/// node the parser made before the body went in while there was none.
fn allows(h: &Host, d: &Document, n: Option<NodeId>) -> bool {
    h.doc_types.try_borrow().is_ok_and(|t| t.get(h.main() as usize).is_some_and(|t| t == "text/html"))
        && d.body().is_none_or(|b| n.is_some_and(|n| n.0 < b.0))
}

/// Script `s` was prepared: it blocks rendering until it has run, if it may.
pub fn script_prepared(h: &Host, s: NodeRef) {
    let blocks = {
        let Ok(docs) = h.docs.try_borrow() else { return };
        s.doc == h.main() && {
            let d = &docs[s.doc as usize];
            d.body().is_none() && allows(h, d, None) && crate::loader::potentially_render_blocking(h, d, s.id)
        }
    };
    if blocks {
        add(h, s, Kind::Resource);
    }
}

/// The fetch of `n`'s style sheet (or its imports) started, and the sheet blocks rendering if
/// it may; `by_parser`: the parser made the element.
pub fn style_started(h: &Host, n: NodeRef, by_parser: bool) {
    let node = by_parser.then_some(n.id);
    let blocks = h.docs.try_borrow().is_ok_and(|d| allows(h, &d[n.doc as usize], node));
    if blocks {
        add(h, n, Kind::Resource);
    }
}

fn add(h: &Host, n: NodeRef, kind: Kind) {
    let mut e = h.render_blocking.elements.borrow_mut();
    if !e.contains(&(n, kind)) {
        e.push((n, kind));
    }
}

/// HTML "unblock rendering" on `n`: its script has run or its sheet has come.
pub fn unblock(h: &Host, n: NodeRef) {
    h.render_blocking.elements.borrow_mut().retain(|e| *e != (n, Kind::Resource));
}

/// Which nodes `links_changed` looks at.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Changed {
    /// Nodes the parser made.
    Parsed,
    /// Nodes a script inserted, with their descendants.
    Inserted,
    /// An element whose attribute changed.
    Attribute,
}

/// HTML §4.6.7.7 "process internal resource link" for the links among `nodes`: those that
/// expect an element that isn't there yet block rendering.
pub fn links_changed(h: &Host, nodes: &[NodeId], how: Changed) {
    if h.ready_state.get() != ReadyState::Loading {
        return;
    }
    let found: Vec<NodeId> = {
        let Ok(docs) = h.docs.try_borrow() else { return };
        let d = &docs[h.main() as usize];
        let below = nodes.iter().filter(|_| how == Changed::Inserted).flat_map(|&n| d.descendants(n));
        nodes
            .iter()
            .copied()
            .chain(below)
            .filter(|&n| {
                d.is_html(n, "link")
                    && allows(h, d, (how == Changed::Parsed).then_some(n))
                    && expects(h, d, n)
            })
            .collect()
    };
    for id in found {
        add(h, NodeRef { doc: h.main(), id }, Kind::Expect);
    }
}

/// HTML "process internal resource links": an element was parsed or inserted, or its id or
/// name changed; the links that expected it no longer block.
pub fn process_expects(h: &Host) {
    if !h.render_blocking.elements.borrow().iter().any(|e| e.1 == Kind::Expect) {
        return;
    }
    let Ok(docs) = h.docs.try_borrow() else { return };
    let d = &docs[h.main() as usize];
    h.render_blocking
        .elements
        .borrow_mut()
        .retain(|&(n, kind)| kind != Kind::Expect || (n.doc == h.main() && expects(h, d, n.id)));
}

/// Whether link `n` is waiting for its element (the conditions of "process internal resource
/// link" step 5).
fn expects(h: &Host, d: &Document, n: NodeId) -> bool {
    if h.ready_state.get() != ReadyState::Loading
        || !d.is_connected(n)
        || !has_token(d, n, "rel", "expect")
        || !explicit(d, n)
    {
        return false;
    }
    let media = d.attr(n, "media").unwrap_or("");
    if !bb_css::MediaQueryList::parse_str(media).evaluate(&crate::media_query::context(h)) {
        return false;
    }
    let Some(href) = d.attr(n, "href").filter(|v| !v.is_empty()) else { return false };
    let base = document_base(h, d);
    let Ok(mut url) = bb_url::Url::parse_with_base(href.trim(), Some(&base)) else { return false };
    let Some(fragment) = url.fragment().map(str::to_string) else { return false };
    let mut document = h.url.borrow().clone();
    url.set_fragment(None);
    document.set_fragment(None);
    if url.href() != document.href() {
        return false;
    }
    match indicated(d, &fragment) {
        None => true,
        // Its end tag hasn't been seen: it is still on the stack of open elements.
        Some(e) => h.parser.try_borrow().is_ok_and(|p| p.as_ref().is_some_and(|p| p.is_open(e))),
    }
}

/// The document's base URL, from its first `<base href>` (`d` is borrowed already).
fn document_base(h: &Host, d: &Document) -> bb_url::Url {
    let own = h.url.borrow().clone();
    d.elements_by_tag("base")
        .into_iter()
        .find_map(|b| d.attr(b, "href"))
        .and_then(|v| bb_url::Url::parse_with_base(v.trim(), Some(&own)).ok())
        .unwrap_or_else(|| base_url(h, h.main()))
}

/// HTML §7.4.6.3 "select the indicated part": the element a fragment names, by its id, then
/// (for an `a` element) its name; the fragment as it is, then percent-decoded.
pub fn indicated(d: &Document, fragment: &str) -> Option<NodeId> {
    let named = |name: &str| {
        d.descendants(Document::ROOT).find(|&n| d.attr(n, "id") == Some(name)).or_else(|| {
            d.descendants(Document::ROOT).find(|&n| d.is_html(n, "a") && d.attr(n, "name") == Some(name))
        })
    };
    if fragment.is_empty() {
        return None;
    }
    named(fragment).or_else(|| {
        let decoded = bb_url::percent::percent_decode(fragment.as_bytes());
        named(&String::from_utf8_lossy(&decoded))
    })
}

/// HTML §3.1.8 "render-blocked": the document has render-blocking elements, or may still get
/// some, and hasn't been waiting for too long.
pub fn blocked(h: &Host) -> bool {
    process_expects(h);
    let waiting = {
        let Ok(docs) = h.docs.try_borrow() else { return false };
        let d = &docs[h.main() as usize];
        let mut elements = h.render_blocking.elements.borrow_mut();
        // An element that left the document, or no longer asks to block, doesn't.
        elements.retain(|&(n, kind)| {
            kind == Kind::Expect
                || (n.doc == h.main()
                    && d.is_connected(n.id)
                    && if d.is_html(n.id, "script") {
                        crate::loader::potentially_render_blocking(h, d, n.id)
                    } else {
                        explicit(d, n.id) || h.loading.parser_made.borrow().contains(&n.id)
                    })
        });
        // There is no rendering opportunity either before the parser has come to the body,
        // whatever body scripts have made.
        let before_body = || h.parser.try_borrow().is_ok_and(|p| p.as_ref().is_some_and(|p| p.before_body()));
        !elements.is_empty() || (h.loading.busy() && (allows(h, d, None) || before_body()))
    };
    let r = &h.render_blocking;
    if !waiting {
        r.since.set(None);
        return false;
    }
    let now = h.embedder.now_ms();
    let since = r.since.get().unwrap_or(now);
    r.since.set(Some(since));
    now - since < TIMEOUT
}
