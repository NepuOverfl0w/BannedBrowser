//! `<link rel=preload>`, `rel=prefetch` and `rel=modulepreload` (HTML §4.6.7 link types),
//! fetched through Fetch when the embedder doesn't load the page's subresources itself
//! (`Embedder::preloads_stylesheets`), with their `load` or `error` event.
//!
//! A preload's response goes into the window's map of preloaded resources, which the next
//! request with the same preload key takes it from (once). Prefetched responses and module
//! preloads aren't kept: what the page uses afterwards is fetched again. Unlike style
//! sheets, these fetches don't delay the load event.

use std::collections::HashMap;

use bb_dom::{Document, NodeId};
use bb_js::{JsResult, Vm};

use crate::host::{with_doc, wrap, Host, NodeRef};

/// A window's preload links: the current fetch of each, by node; and its map of
/// preloaded resources (HTML §4.6.7 "preload": entries by preload key, each with its
/// response once it has come).
#[derive(Default)]
pub struct Preloads {
    current: HashMap<u64, u64>,
    next: u64,
    map: HashMap<String, Entry>,
    /// The preload fetches whose responses go into the map, by request id.
    by_id: HashMap<u64, String>,
    /// The requests that consumed an entry before its response came, by preload request id.
    consumers: HashMap<u64, u64>,
}

struct Entry {
    /// The preload's request id.
    id: u64,
    integrity: String,
    response: Option<Result<crate::net::HttpResponse, String>>,
}

/// HTML "preload key": the request's URL, destination, mode and credentials mode.
pub fn key(url: &bb_url::Url, destination: &str, mode: &str, credentials: &str) -> String {
    format!("{}\u{0}{destination}\u{0}{mode}\u{0}{credentials}", url.href_without_fragment())
}

/// A preload's fetch `id` starts: its entry in the map of preloaded resources.
pub fn register(h: &Host, id: u64, key: String, integrity: String) {
    let mut p = h.preloads.borrow_mut();
    p.map.insert(key.clone(), Entry { id, integrity, response: None });
    p.by_id.insert(id, key);
}

/// Whether request `id` is a preload's whose response the map takes.
pub fn is_preload_fetch(h: &Host, id: u64) -> bool {
    h.preloads.borrow().by_id.contains_key(&id)
}

/// Fetch's "consume a preloaded resource" (HTML §4.6.7): a request whose key has an entry
/// takes its response instead of going to the network — now if it has come, else when it
/// comes — and the entry is gone, unless its integrity metadata isn't what the request asks
/// for. Returns whether request `id` was given one.
pub fn consume(h: &Host, id: u64, key: &str, integrity: &str) -> bool {
    let mut p = h.preloads.borrow_mut();
    if !p.map.get(key).is_some_and(|e| crate::integrity::consumer_matches(integrity, &e.integrity)) {
        return false;
    }
    let Some(entry) = p.map.remove(key) else { return false };
    match entry.response {
        Some(r) => {
            drop(p);
            h.tasks.borrow_mut().push_back(crate::host::Task::FetchResult(id, Box::new(r)));
        }
        // The request waits for that very preload: a later one with the same key has an
        // entry of its own.
        None => {
            p.consumers.insert(entry.id, id);
        }
    }
    true
}

/// The preload fetch `id` ended with `response` (its final response, before CORS
/// filtering): the fetches waiting for it get it (and the entry is consumed), or it waits
/// in the map for one.
pub fn arrived(h: &Host, id: u64, response: Result<crate::net::HttpResponse, String>) {
    let mut p = h.preloads.borrow_mut();
    let Some(key) = p.by_id.remove(&id) else { return };
    if let Some(consumer) = p.consumers.remove(&id) {
        drop(p);
        h.tasks.borrow_mut().push_back(crate::host::Task::FetchResult(consumer, Box::new(response)));
        return;
    }
    // (A later preload with the same key may have taken the entry's place.)
    if let Some(entry) = p.map.get_mut(&key).filter(|e| e.id == id) {
        entry.response = Some(response);
    }
}

/// "Consume a preloaded resource" for a fetch outside the event loop (the parser's
/// blocking scripts, which the embedder fetches): if the map has an entry for `key`, wait
/// for its response (running the network meanwhile, up to 30 s) and take it.
pub fn take_now(
    vm: &mut Vm,
    h: &Host,
    key: &str,
    integrity: &str,
) -> Option<Result<crate::net::HttpResponse, String>> {
    let matches = |e: &Entry| crate::integrity::consumer_matches(integrity, &e.integrity);
    if !h.preloads.borrow().map.get(key).is_some_and(matches) {
        return None;
    }
    let rc = crate::host::host(vm).ok().filter(|rc| std::ptr::eq(&**rc, h))?;
    let start = std::time::Instant::now();
    loop {
        {
            let mut p = rc.preloads.borrow_mut();
            let entry = p.map.get_mut(key)?;
            if let Some(r) = entry.response.take() {
                p.map.remove(key);
                return Some(r);
            }
        }
        if start.elapsed() > std::time::Duration::from_secs(30) {
            return None;
        }
        let ids: Vec<u64> =
            rc.preloads.borrow().by_id.iter().filter(|(_, k)| *k == key).map(|(id, _)| *id).collect();
        if ids.is_empty() && !rc.preloads.borrow().map.get(key).is_some_and(|e| e.response.is_some()) {
            // The preload's fetch is gone without a response.
            return None;
        }
        if !crate::stylesheet::step_fetches(vm, &rc, &ids) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

impl Preloads {
    /// Whether link `n` has a current preload fetch.
    pub fn has(&self, n: NodeRef) -> bool {
        self.current.contains_key(&n.pack())
    }
}

/// Which link type a fetch is for (they differ in what counts as success).
pub const PREFETCH: u8 = 0;
pub const PRELOAD: u8 = 1;
pub const MODULEPRELOAD: u8 = 2;

/// What a link's fetch is: its destination, whether it's a CORS request (and its
/// credentials mode), its initiator type, and its link type.
pub struct Kind {
    pub destination: &'static str,
    pub cors: Option<&'static str>,
    pub initiator: &'static str,
    pub rel: u8,
}

/// The `as` values HTML knows (the potential destinations), for the reflected attribute.
const KNOWN_AS: &[&str] = &[
    "fetch",
    "audio",
    "audioworklet",
    "document",
    "embed",
    "font",
    "image",
    "json",
    "manifest",
    "object",
    "paintworklet",
    "report",
    "script",
    "serviceworker",
    "sharedworker",
    "style",
    "track",
    "video",
    "webidentity",
    "worker",
    "xslt",
];

/// What `wanted` decides: a fetch, or (a module preload with a destination that isn't
/// script-like) an error event.
enum Want {
    Fetch(String, Kind, String),
    Error,
}

/// HTML "translate a preload destination": the `as` values that are potential destinations
/// ("fetch" is the empty destination); anything else isn't fetched.
fn preload_destination(r#as: &str) -> Option<&'static str> {
    // Media and plugin destinations aren't supported here (no media playback or plugins),
    // so they aren't preloaded.
    const DESTINATIONS: &[&str] = &[
        "audioworklet",
        "document",
        "font",
        "image",
        "manifest",
        "paintworklet",
        "report",
        "script",
        "serviceworker",
        "sharedworker",
        "style",
        "track",
        "webidentity",
        "worker",
        "xslt",
    ];
    let r#as = r#as.to_ascii_lowercase();
    if r#as == "fetch" {
        return Some("");
    }
    DESTINATIONS.iter().copied().find(|d| *d == r#as)
}

fn wanted(d: &Document, n: NodeId) -> Option<Want> {
    if !d.is_html(n, "link") || !d.is_connected(n) {
        return None;
    }
    let rel = d.attr(n, "rel")?.to_ascii_lowercase();
    let rels: Vec<&str> = rel.split_ascii_whitespace().collect();
    let href = d.attr(n, "href")?.trim().to_string();
    if href.is_empty() {
        return None;
    }
    // HTML §2.5.4: the crossorigin attribute's state (missing: no CORS).
    let cors_attr = d.attr(n, "crossorigin").map(|v| {
        if v.eq_ignore_ascii_case("use-credentials") {
            "include"
        } else {
            "same-origin"
        }
    });
    let referrer_policy = d.attr(n, "referrerpolicy").unwrap_or("").to_ascii_lowercase();
    let kind = if rels.contains(&"modulepreload") {
        // HTML "modulepreload": a module script's fetch (a CORS request, credentials
        // same-origin unless the attribute says otherwise); `as` must be a script-like
        // destination (only "script" here). Resource Timing's initiator type is "other".
        // HTML "modulepreload": the destination is `as` ("script" when missing or empty);
        // one that isn't script-like gets an error event, and no fetch.
        let r#as = d.attr(n, "as").unwrap_or("").trim().to_ascii_lowercase();
        let destination = match r#as.as_str() {
            "" | "script" => "script",
            "audioworklet" => "audioworklet",
            "paintworklet" => "paintworklet",
            "serviceworker" => "serviceworker",
            "sharedworker" => "sharedworker",
            "worker" => "worker",
            _ => return Some(Want::Error),
        };
        Kind {
            destination,
            cors: Some(cors_attr.unwrap_or("same-origin")),
            initiator: "other",
            rel: MODULEPRELOAD,
        }
    } else if rels.contains(&"preload") {
        // HTML "preload": `as` gives the destination; a potential-CORS request.
        let destination = preload_destination(d.attr(n, "as")?.trim())?;
        // A type that doesn't fit the destination isn't fetched.
        if let Some(ty) = d.attr(n, "type") {
            let essence = ty.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            // HTML "preload": a type the user agent doesn't support for the destination.
            let fits = match destination {
                "style" => essence == "text/css",
                "script" => crate::perf::minimize_mime_type(&essence) == "text/javascript",
                "image" => crate::perf::minimize_mime_type(&essence).starts_with("image/"),
                "font" => matches!(
                    essence.as_str(),
                    "font/ttf" | "font/otf" | "font/woff" | "font/woff2" | "font/collection" | "font/sfnt"
                ),
                _ => true,
            };
            if !essence.is_empty() && !fits {
                return None;
            }
        }
        Kind { destination, cors: cors_attr, initiator: "link", rel: PRELOAD }
    } else if rels.contains(&"prefetch") {
        Kind { destination: "", cors: cors_attr, initiator: "link", rel: PREFETCH }
    } else {
        return None;
    };
    Some(Want::Fetch(href, kind, referrer_policy))
}

/// Fetch the resource link `n` preloads, prefetches or module-preloads, when it became
/// connected or one of its attributes changed (an earlier fetch's event no longer fires).
pub fn process(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    if n.doc != h.main() || h.embedder.preloads_stylesheets() {
        return Ok(());
    }
    let wanted = with_doc(vm, h, n.doc, |d| wanted(d, n.id))?;
    let generation = {
        let mut p = h.preloads.borrow_mut();
        p.next += 1;
        let g = p.next;
        // A module preload's error counts as its run too (it isn't processed again).
        if wanted.is_some() {
            p.current.insert(n.pack(), g);
        } else {
            p.current.remove(&n.pack());
        }
        g
    };
    let (href, kind, referrer_policy) = match wanted {
        Some(Want::Fetch(href, kind, policy)) => (href, kind, policy),
        Some(Want::Error) => {
            // Queued, as a task fires it.
            let target = wrap(vm, h, n)?;
            h.tasks.borrow_mut().push_back(crate::host::Task::Event(target, "error".into(), false, false));
            return Ok(());
        }
        None => return Ok(()),
    };
    let base = crate::host::base_url(h, n.doc);
    let Ok(url) = bb_url::Url::parse_with_base(&href, Some(&base)) else {
        h.preloads.borrow_mut().current.remove(&n.pack());
        return Ok(());
    };
    crate::net::start_preload(vm, h, url, referrer_policy, n, generation, kind);
    Ok(())
}

/// The response arrived, and the link still wants it: `load` or `error`. A preload
/// succeeds unless the fetch was a network error (HTML "preload": a status that isn't ok
/// isn't one); a prefetch needs an ok status (HTML "process the linked resource"), and a
/// module preload an ok status and a JavaScript MIME type ("fetch a single module
/// script").
pub fn fetched(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    generation: u64,
    rel: u8,
    result: Result<crate::net::HttpResponse, String>,
) -> JsResult<()> {
    let current = h.preloads.borrow().current.get(&n.pack()) == Some(&generation);
    let connected = with_doc(vm, h, n.doc, |d| d.is_connected(n.id)).unwrap_or(false);
    if !current || !connected {
        return Ok(());
    }
    let ok = match &result {
        Ok(resp) if resp.body_error.is_none() => {
            let status_ok = resp.status == 0 || (200..300).contains(&resp.status);
            match rel {
                PRELOAD => true,
                MODULEPRELOAD => {
                    status_ok
                        && crate::perf::minimize_mime_type(&crate::perf::header_values(
                            &resp.headers,
                            "content-type",
                        )) == "text/javascript"
                }
                _ => status_ok,
            }
        }
        _ => false,
    };
    let target = wrap(vm, h, n)?;
    crate::events::fire(vm, h, target, if ok { "load" } else { "error" }, false, false).map(|_| ())
}

/// HTMLLinkElement.as: reflects the attribute "limited to only known values" (HTML §4.2.4:
/// a known value in lowercase, else the empty string).
pub fn setup_as(vm: &mut Vm, proto: bb_js::vm::heap::ObjRef) {
    crate::idl::attr(
        vm,
        proto,
        "as",
        |vm, c| {
            let h = crate::host::host(vm)?;
            let Some(n) = crate::host::node_of(vm, &c.this) else {
                return vm.type_error("Illegal invocation");
            };
            let v = with_doc(vm, &h, n.doc, |d| d.attr(n.id, "as").map(str::to_ascii_lowercase))?;
            let v = v.filter(|v| KNOWN_AS.contains(&v.as_str())).unwrap_or_default();
            Ok(crate::host::js(&v))
        },
        Some(|vm, c| {
            let h = crate::host::host(vm)?;
            let Some(n) = crate::host::node_of(vm, &c.this) else {
                return vm.type_error("Illegal invocation");
            };
            let v = crate::host::rstr(vm, &c.arg(0))?;
            crate::mutation::set_or_remove(vm, &h, n, "as", Some(&v))?;
            Ok(bb_js::Value::Undefined)
        }),
    );
}
