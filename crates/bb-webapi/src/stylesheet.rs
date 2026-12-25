//! External style sheets of `<link rel=stylesheet>` (HTML §4.6.7 "link type stylesheet"),
//! fetched through Fetch when the embedder doesn't load the page's style sheets itself
//! (`Embedder::preloads_stylesheets`): the request (destination "style", initiator type
//! "link"), the load event it delays, and the `load` or `error` event at the element.
//!
//! The style sheet's rules are the embedder's: it styles the document from the same links.

use std::collections::HashMap;

use bb_dom::{Document, NodeId};
use bb_js::{JsResult, Vm};

use crate::host::{with_doc, wrap, Host, NodeRef, Task};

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
    /// The runs whose style sheets block scripts (HTML §4.2.4 "a style sheet that is
    /// blocking scripts": the parser's links, whose fetches haven't ended).
    blocking: std::collections::HashSet<u64>,
    /// Each run's `@import` tree: the fetches still out, the URLs asked for (an import
    /// cycle or repeat isn't fetched again), and its CORS mode.
    imports: HashMap<u64, Imports>,
}

struct Imports {
    outstanding: u32,
    seen: std::collections::HashSet<String>,
    cors: Option<&'static str>,
    /// No sheet in the tree so far was CORS-cross-origin: its imports are reported to
    /// Resource Timing (a cross-origin sheet's subresource loads aren't exposed).
    report: bool,
    /// The sheet blocks rendering, and its imports with it.
    render_blocking: bool,
}

/// The most `@import`s one link's sheet tree fetches.
const IMPORT_LIMIT: usize = 64;

/// Run `generation`'s import tree starts at the sheet at `url` (which an import of it
/// doesn't fetch again).
fn links_state(
    h: &Host,
    generation: u64,
    url: &bb_url::Url,
    cors: Option<&'static str>,
    render_blocking: bool,
) {
    let seen = std::collections::HashSet::from([url.href()]);
    h.links
        .borrow_mut()
        .imports
        .insert(generation, Imports { outstanding: 0, seen, cors, report: true, render_blocking });
}

/// The `@import` URLs of a style sheet (CSS Cascade §2.1), resolved against its URL.
fn import_urls(body: &[u8], base: &bb_url::Url) -> Vec<bb_url::Url> {
    let text = String::from_utf8_lossy(body);
    bb_css::Stylesheet::parse(&text)
        .rules
        .iter()
        .filter_map(|r| match r {
            bb_css::Rule::Import { url, .. } => bb_url::Url::parse_with_base(url.trim(), Some(base)).ok(),
            _ => None,
        })
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .collect()
}

/// HTML §4.2.6: a `<style>` element's sheet's `@import`s are its critical subresources.
/// They're fetched like a link's import tree, and its `load` (or `error`) fires when the
/// last has come. False when it has none to fetch (its `load` is the caller's to fire).
pub fn style_imports(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<bool> {
    if n.doc != h.main() || h.embedder.preloads_stylesheets() {
        return Ok(false);
    }
    let text = with_doc(vm, h, n.doc, |d| d.sheet_source(n.id))?;
    let base = crate::host::base_url(h, n.doc);
    let urls = import_urls(text.as_bytes(), &base);
    if urls.is_empty() {
        return Ok(false);
    }
    let generation = {
        let mut links = h.links.borrow_mut();
        links.next += 1;
        let g = links.next;
        links.current.insert(n.pack(), g);
        links.imports.insert(
            g,
            Imports {
                outstanding: 0,
                seen: std::collections::HashSet::new(),
                cors: None,
                report: true,
                render_blocking: false,
            },
        );
        g
    };
    let mut start = Vec::new();
    {
        let mut links = h.links.borrow_mut();
        if let Some(st) = links.imports.get_mut(&generation) {
            for u in urls {
                if st.seen.len() < IMPORT_LIMIT && st.seen.insert(u.href()) {
                    st.outstanding += 1;
                    start.push(u);
                }
            }
        }
        links.pending += start.len() as u32;
    }
    for u in start {
        crate::net::start_style(vm, h, u, String::new(), None, n, generation, false, true);
    }
    Ok(true)
}

/// What a link asks for, when it's an external style sheet link that loads.
struct Wanted {
    href: String,
    cors: Option<&'static str>,
    referrer_policy: String,
    blocking: bool,
    media: String,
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
    let media = d.attr(n, "media").unwrap_or("").to_string();
    Some(Wanted { href, cors, referrer_policy, blocking: explicit || d.body().is_none(), media })
}

/// HTML §4.6.7 "fetch and process the linked resource" for link `n`, when it became
/// connected or one of its attributes changed: a new fetch, or none if it no longer loads
/// a style sheet (an earlier fetch's events no longer fire).
pub fn process(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    crate::preload::process(vm, h, n)?;
    start(vm, h, n, false)
}

fn start(vm: &mut Vm, h: &Host, n: NodeRef, by_parser: bool) -> JsResult<()> {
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
    // A sheet whose media attribute doesn't match the environment blocks neither rendering
    // nor scripts (HTML §4.6.7, §4.2.4 "contributes a script-blocking style sheet").
    let applies = bb_css::MediaQueryList::parse_str(&w.media).evaluate(&crate::media_query::context(h));
    let render_blocking = w.blocking && applies;
    {
        let mut links = h.links.borrow_mut();
        links.pending += 1;
        // A service worker's answers come on another channel, so a controlled document's
        // scripts don't wait for them.
        if by_parser && applies && !crate::service_worker::controlled(h) {
            links.blocking.insert(generation);
        }
    }
    links_state(h, generation, &url, w.cors, render_blocking);
    crate::net::start_style(vm, h, url, w.referrer_policy, w.cors, n, generation, render_blocking, false);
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
        if !descendants && (h.links.borrow().current.contains_key(&n.pack()) || h.preloads.borrow().has(n)) {
            continue;
        }
        let by_parser = !descendants && h.parser.borrow().is_some();
        if let Err(e) = crate::preload::process(vm, h, n).and_then(|_| start(vm, h, n, by_parser)) {
            crate::events::report_exception(vm, e);
        }
    }
}

/// A response of link `n`'s run `generation` arrived: its style sheet's, or (`import`)
/// one of its `@import`s'. The sheet is a style sheet if the fetch succeeded with an ok
/// status and its type is text/css (any type, for a CORS-same-origin response in a quirks
/// mode document; HTML §4.6.7 "process the linked resource"). Its `@import`s are fetched
/// (CSS Cascade §2.1), and theirs; when the last of them has come (its critical
/// subresources), `load` fires, or `error` for a sheet that failed, if the link still
/// wants it. Until then the document's load event waits, and a parser's sheet blocks
/// scripts.
#[allow(clippy::too_many_arguments)]
pub fn fetched(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    generation: u64,
    import: bool,
    result: Result<crate::net::HttpResponse, String>,
    opaque: bool,
) -> JsResult<()> {
    let current = {
        let mut links = h.links.borrow_mut();
        links.pending = links.pending.saturating_sub(1);
        links.current.get(&n.pack()) == Some(&generation)
    };
    let connected = with_doc(vm, h, n.doc, |d| d.is_connected(n.id)).unwrap_or(false);
    let quirks = with_doc(vm, h, n.doc, |d| d.quirks_mode == bb_dom::QuirksMode::Quirks).unwrap_or(false);
    let ok = match &result {
        Ok(resp) if resp.body_error.is_none() && (resp.status == 0 || (200..300).contains(&resp.status)) => {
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
    // A sheet that loaded (and is still wanted) fetches its imports.
    let mut sheet_failed = false;
    if import {
        if let Some(st) = h.links.borrow_mut().imports.get_mut(&generation) {
            st.outstanding = st.outstanding.saturating_sub(1);
        }
    } else if !ok {
        sheet_failed = true;
    }
    if ok && current && connected {
        if let Ok(resp) = &result {
            if !import {
                // The CSSOM's sheet for the link (CSSOM §6.1 origin-clean: a no-cors
                // cross-origin response's rules are hidden from script).
                let source = with_doc(vm, h, n.doc, |d| d.sheet_source(n.id))?;
                crate::cssom::link_loaded(h, n, source, &resp.body, !opaque);
            }
            let urls = import_urls(&resp.body, &resp.url);
            let mut start = Vec::new();
            let mut report = true;
            let mut render_blocking = false;
            if let Some(st) = h.links.borrow_mut().imports.get_mut(&generation) {
                st.report &= !opaque;
                report = st.report;
                render_blocking = st.render_blocking;
                for u in urls {
                    if st.seen.len() < IMPORT_LIMIT && st.seen.insert(u.href()) {
                        st.outstanding += 1;
                        start.push((u, st.cors));
                    }
                }
            }
            for (u, cors) in start {
                h.links.borrow_mut().pending += 1;
                let id = crate::net::start_style(
                    vm,
                    h,
                    u,
                    String::new(),
                    cors,
                    n,
                    generation,
                    render_blocking,
                    true,
                );
                if !report {
                    crate::perf::discard_resource(h, id);
                }
            }
        }
    }
    // Done when no import is still out (or the sheet failed).
    let done = sheet_failed || h.links.borrow().imports.get(&generation).is_none_or(|st| st.outstanding == 0);
    let mut fired = Ok(());
    if done {
        let failed = {
            let mut links = h.links.borrow_mut();
            links.blocking.remove(&generation);
            links.imports.remove(&generation).is_none() && import
        };
        if current && connected && !failed {
            let target = wrap(vm, h, n)?;
            fired =
                crate::events::fire(vm, h, target, if sheet_failed { "error" } else { "load" }, false, false)
                    .map(|_| ());
        }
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

/// HTML §13.2.6.4.4 (a "script" end tag): the parser spins the event loop until its
/// document has no style sheet that is blocking scripts. Here the network's answers are
/// taken in the meantime (all of them, as the event loop would), until the parser's style
/// sheets have arrived (or 30 seconds have gone by).
pub fn wait_for_script_blocking(vm: &mut Vm, h: &Host) {
    if h.links.borrow().blocking.is_empty() {
        return;
    }
    // The parser runs in its window's realm.
    let Ok(rc) = crate::host::host(vm) else { return };
    if !std::ptr::eq(&*rc, h) {
        return;
    }
    let h = &rc;
    let start = std::time::Instant::now();
    while !h.links.borrow().blocking.is_empty() && start.elapsed() < std::time::Duration::from_secs(30) {
        // Style sheet requests the embedder doesn't fetch in the background are queued as
        // tasks: they run now.
        let ids: Vec<u64> = h
            .pending
            .borrow()
            .iter()
            // (A sheet may be waiting for a preload's response.)
            .filter(|(_, p)| matches!(p, crate::net::Pending::Style(..) | crate::net::Pending::Preload(..)))
            .map(|(id, _)| *id)
            .collect();
        let progressed = step_fetches(vm, h, &ids);
        if !progressed {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// One round of waiting on the network outside the event loop: the queued fetch tasks of
/// requests `ids` run now, and the embedder's finished background fetches complete.
/// Returns whether anything happened.
pub(crate) fn step_fetches(vm: &mut Vm, h: &std::rc::Rc<Host>, ids: &[u64]) -> bool {
    let mut progressed = false;
    let mine = |t: &Task| matches!(t, Task::Fetch(id, _) | Task::FetchResult(id, _) if ids.contains(id));
    let taken: Vec<Task> = {
        let mut tasks = h.tasks.borrow_mut();
        let (mine, rest): (Vec<Task>, Vec<Task>) = tasks.drain(..).partition(|t| mine(t));
        tasks.extend(rest);
        mine
    };
    for t in taken {
        progressed = true;
        let r = match t {
            Task::Fetch(id, req) => {
                let r = crate::net::fetch_now(vm, h, *req);
                crate::net::complete(vm, h, id, r)
            }
            Task::FetchResult(id, r) => crate::net::complete(vm, h, id, *r),
            _ => Ok(()),
        };
        if let Err(e) = r {
            crate::events::report_exception(vm, e);
        }
    }
    for (id, r) in h.embedder.poll_fetches() {
        progressed = true;
        if let Err(e) = crate::net::complete(vm, h, id, r) {
            crate::events::report_exception(vm, e);
        }
    }
    progressed
}
