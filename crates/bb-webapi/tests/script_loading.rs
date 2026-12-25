//! When a page's external scripts run and what waits for them (HTML §4.12.1, §13.2.7), and
//! render blocking (§4.2.6), with scripts fetched in the background.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

/// Scripts at https://page.test/NAME-DELAY.js: each logs its name and arrives DELAY ms
/// after its fetch started. The clock moves on a millisecond each time it's asked for
/// fetches, so no test depends on how fast the machine is.
#[derive(Default)]
struct Host {
    now: Cell<f64>,
    fetches: RefCell<Vec<(f64, u64, HttpRequest)>>,
}

impl Embedder for Host {
    fn fetch_script(&self, url: &Url) -> Result<String, String> {
        panic!("{} was fetched on the main thread", url.href());
    }
    fn background_scripts(&self) -> bool {
        true
    }
    fn now_ms(&self) -> f64 {
        self.now.get()
    }
    fn start_fetch(&self, id: u64, req: HttpRequest) -> bool {
        let path = req.url.pathname();
        let delay = path
            .trim_end_matches(".js")
            .trim_end_matches(".css")
            .rsplit('-')
            .next()
            .and_then(|d| d.parse().ok());
        self.fetches.borrow_mut().push((self.now.get() + delay.unwrap_or(0.0), id, req));
        true
    }
    fn poll_fetches(&self) -> Vec<(u64, Result<HttpResponse, String>)> {
        self.now.set(self.now.get() + 1.0);
        let (mut due, later): (Vec<_>, Vec<_>) =
            self.fetches.take().into_iter().partition(|f| f.0 <= self.now.get());
        self.fetches.replace(later);
        due.sort_by(|a, b| a.0.total_cmp(&b.0));
        due.into_iter()
            .map(|(_, id, req)| {
                let name = req.url.pathname().trim_start_matches('/').to_string();
                if name.starts_with("missing") {
                    return (id, Err("no such host".into()));
                }
                let name = name.split('-').next().unwrap_or_default();
                let body = match name {
                    "write" => "log('write'); document.write('<b id=w></b><script>log(\"inner \" + !!w)</scr' + 'ipt>');".into(),
                    _ => format!("log('{name}')"),
                };
                let ty = if req.url.pathname().ends_with(".css") { "text/css" } else { "text/javascript" };
                let response = HttpResponse {
                    url: req.url,
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), ty.into())],
                    body: body.into_bytes(),
                    body_error: None,
                    timing: None,
                };
                (id, Ok(response))
            })
            .collect()
    }
}

/// What a page logs, from its start to its load event.
fn log_of(html: &str) -> String {
    let mut w = Window::new(Url::parse("https://page.test/index.html").unwrap(), Rc::new(Host::default()));
    w.load_html(&format!(
        "<!doctype html><script>var out = []; function log(x) {{ out.push(x) }} \
         addEventListener('DOMContentLoaded', () => log('dcl')); \
         addEventListener('load', () => log('load'));</script>{html}"
    ));
    w.fire_load();
    for _ in 0..2000 {
        w.run_tasks();
        w.run_animation_frames();
    }
    match w.vm.run_script("out.join(' ')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_parser_blocking_script_stops_the_parser_and_nothing_else() {
    // Timers run while the parser waits; what follows the script isn't there yet.
    assert_eq!(
        log_of(
            "<script>setTimeout(() => log('timer ' + !!document.getElementById('after')), 5)</script>\
             <script src=/slow-50.js></script><p id=after><script>log('after')</script>"
        ),
        "timer false slow after dcl load"
    );
}

#[test]
fn async_scripts_run_as_they_come_and_deferred_ones_in_order_at_the_end() {
    assert_eq!(
        log_of(
            "<script defer src=/d1-60.js></script><script defer src=/d2-5.js></script>\
             <script async src=/a1-40.js></script><script async src=/a2-10.js></script>\
             <script>log('inline')</script>"
        ),
        "inline a2 a1 d1 d2 dcl load"
    );
    // An async script delays the load event, not DOMContentLoaded.
    assert_eq!(log_of("<script async src=/late-80.js></script><p>"), "dcl late load");
}

#[test]
fn scripts_that_scripts_insert() {
    let insert = |set: &str| {
        format!(
            "<body><script>for (const n of ['one-40', 'two-5']) {{ \
             const s = document.createElement('script'); s.src = '/' + n + '.js'; {set} \
             document.body.append(s); }}</script>"
        )
    };
    assert_eq!(log_of(&insert("")), "dcl two one load");
    // HTML "the list of scripts that will execute in order as soon as possible".
    assert_eq!(log_of(&insert("s.async = false;")), "dcl one two load");
}

#[test]
fn a_script_that_fails_to_load_fires_error_and_the_parser_goes_on() {
    assert_eq!(
        log_of(
            "<script src=/missing-20.js onerror=\"log('error')\"></script><script>log('on')</script>\
             <script defer src=/missing-9.js onerror=\"log('error2')\"></script>"
        ),
        "error on error2 dcl load"
    );
}

#[test]
fn document_write_from_an_external_script_goes_before_what_follows_it() {
    assert_eq!(
        log_of("<body><script src=/write-20.js></script><script>log('next')</script>"),
        "write inner true next dcl load"
    );
    // An external script it writes blocks the rest too, and further text it writes comes
    // after that script.
    assert_eq!(
        log_of(
            "<body><script>document.write('<script src=/x-20.js></scr' + 'ipt><script>log(\"y\")</scr' + 'ipt>'); \
             log('wrote'); document.write('<script>log(\"z\")</scr' + 'ipt>');</script><script>log('next')</script>"
        ),
        "wrote x y z next dcl load"
    );
}

#[test]
fn frames_wait_for_render_blocking_scripts() {
    let frame = "<script>requestAnimationFrame(() => log('frame'))</script>";
    // `blocking=render` holds the first rendering update back, async or not.
    assert_eq!(
        log_of(&format!("{frame}<script async blocking=render src=/s-90.js></script><body>text")),
        "dcl s load frame"
    );
    // Without it an async script doesn't.
    assert_eq!(log_of(&format!("{frame}<script async src=/s-90.js></script><body>text")), "dcl frame s load");
    // Taking the token away unblocks rendering again.
    assert_eq!(
        log_of(&format!(
            "{frame}<script id=s async blocking=render src=/s-90.js></script><body>\
             <script>setTimeout(() => {{ log('off'); s.blocking = '' }}, 20)</script>"
        )),
        "dcl off frame s load"
    );
    // Only while the document has no body yet (HTML "allows adding render-blocking elements").
    assert_eq!(
        log_of(&format!("{frame}<body>text<script async blocking=render src=/s-90.js></script>")),
        "dcl frame s load"
    );
}

#[test]
fn frames_wait_for_an_expected_element() {
    assert_eq!(
        log_of(
            "<script>requestAnimationFrame(() => log('frame ' + !!document.getElementById('hero')))</script>\
             <link rel=expect blocking=render href='#hero'><body><p>\
             <script src=/s-60.js></script><p id=hero>there</p>"
        ),
        "s dcl load frame true"
    );
}

#[test]
fn streamed_links_load_and_an_aborted_stream_runs_no_script() {
    // HTML §8.5 streaming: a streamed style sheet loads, without blocking streamed scripts.
    assert_eq!(
        log_of(
            "<body><script>(async () => { \
             const w = document.body.streamAppendHTMLUnsafe({runScripts: true}).getWriter(); \
             await w.write('<link rel=stylesheet href=/s-60.css onload=\"log(`css`)\"><script src=/x-20.js></scr' + 'ipt>'); \
             await w.close(); log('closed') })()</script>"
        ),
        "closed dcl x css load"
    );
    // Aborting it unblocks rendering, and its pending script doesn't run.
    assert_eq!(
        log_of(
            "<script>(async () => { \
             const w = document.head.streamAppendHTMLUnsafe({runScripts: true}).getWriter(); \
             await w.write('<script blocking=render src=/x-90.js></scr' + 'ipt>'); \
             requestAnimationFrame(() => log('frame')); \
             setTimeout(() => { log('abort'); w.abort() }, 20) })()</script><body>text"
        ),
        "dcl abort frame load"
    );
}

/// Digests of what the host serves for a-*.js and b-*.js, from Python's hashlib.
const A: &str = "sha256-XSCQHcjRnMvLkIENrkWu2kShdgdukuAzf0f1UPvV0ds=";
const B: &str = "sha256-XlaT+w7lS+NZXdILLTNaFgm2HEqQQxunITT8V9PSK2s=";

#[test]
fn integrity_is_what_the_attribute_said_when_the_script_was_prepared() {
    let page = |integrity: &str, script: &str| {
        log_of(&format!(
            "<body><script>const s = document.createElement('script'); s.src = '/a-5.js'; \
             s.integrity = '{integrity}'; s.onerror = () => log('error'); document.body.append(s); \
             {script}</script>"
        ))
    };
    assert_eq!(page(A, ""), "dcl a load");
    assert_eq!(page(B, ""), "dcl error load");
    assert_eq!(page(A, &format!("s.integrity = '{B}';")), "dcl a load");
    assert_eq!(page(B, &format!("s.integrity = '{A}';")), "dcl error load");
    assert_eq!(page("sha256 sha256-... md5-abc", ""), "dcl a load");
    // A cross-origin classic script without crossorigin can't be checked.
    assert_eq!(page(A, "s.src = 'https://other.test/a-5.js';"), "dcl a load");
    let cross = |attrs: &str| {
        log_of(&format!("<script src=https://other.test/a-5.js onerror=log('error') {attrs}></script>"))
    };
    assert_eq!(cross(""), "a dcl load");
    assert_eq!(cross(&format!("integrity='{A}'")), "error dcl load");
}

#[test]
fn a_preload_is_used_only_with_the_same_integrity() {
    let page = |preload: &str, script: &str| {
        log_of(&format!(
            "<link rel=preload as=script href=/a-5.js {preload} onload=log('pre') onerror=log('bad')>\
             <script src=/x-20.js></script><script src=/a-5.js {script} onerror=log('error')></script>"
        ))
    };
    let (a, b) = (format!("integrity='{A}'"), format!("integrity='{B}'"));
    assert_eq!(page(&a, &a), "pre x a dcl load");
    assert_eq!(page(&a, ""), "pre x a dcl load");
    // The preload that failed is what a script that asks for nothing gets.
    assert_eq!(page(&b, ""), "bad x error dcl load");
    // One with its own metadata is fetched and checked by itself.
    assert_eq!(page(&b, &a), "bad x a dcl load");
    assert_eq!(page("", &b), "pre x error dcl load");
}

/// What a page logs whose response has `headers`.
fn log_with(headers: &[(&str, &str)], html: &str) -> String {
    let mut w = Window::new(Url::parse("https://page.test/index.html#x").unwrap(), Rc::new(Host::default()));
    let headers: Vec<(String, String)> =
        headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    bb_webapi::integrity_policy::declare(&w.host, &headers);
    w.load_html(&format!(
        "<!doctype html><body><script>var out = []; function log(x) {{ out.push(x) }} \
         const show = rs => {{ for (const r of rs) log([r.type, r.url, r.body.blockedURL, r.body.destination, \
           r.body.reportOnly].join()) }};</script>{html}"
    ));
    w.fire_load();
    for _ in 0..500 {
        w.run_tasks();
        w.run_animation_frames();
    }
    match w.vm.run_script("out.join(' ')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_integrity_policy_blocks_scripts_that_say_nothing() {
    let scripts = format!(
        "<script src=/a-5.js onerror=log('no-a')></script>\
         <script src=/a-5.js integrity='{A}' crossorigin></script>\
         <script src=/b-5.js integrity='{B}' onerror=log('no-cors-b')></script>\
         <script type=module src=/m-5.js onerror=log('no-m')></script>\
         <script>log('inline')</script>"
    );
    let header = ("Integrity-Policy", "blocked-destinations=(script)");
    assert_eq!(log_with(&[header], &scripts), "no-a a no-cors-b inline no-m");
    // Without a policy they all run, and a report-only one blocks nothing.
    assert_eq!(log_with(&[], &scripts), "a a b inline m");
    let header = ("Integrity-Policy-Report-Only", "blocked-destinations=(script)");
    assert_eq!(log_with(&[header], &scripts), "a a b inline m");
}

#[test]
fn reporting_observers_get_the_violations() {
    let headers = [
        ("Integrity-Policy", "blocked-destinations=(script)"),
        ("Integrity-Policy-Report-Only", "blocked-destinations=(script style)"),
    ];
    let report = |only: bool| {
        format!("integrity-violation,https://page.test/index.html,https://page.test/a-5.js,script,{only}")
    };
    let load = "<script src=/a-5.js></script>";
    let both = format!("{} {}", report(false), report(true));
    assert_eq!(
        log_with(&headers, &format!("<script>new ReportingObserver(show).observe();</script>{load}")),
        both
    );
    // Earlier reports, on request; types; disconnect and takeRecords.
    let after = |script: &str| log_with(&headers, &format!("{load}<script>{script}</script>"));
    assert_eq!(after("new ReportingObserver(show, {buffered: true}).observe()"), both);
    assert_eq!(after("new ReportingObserver(show).observe()"), "");
    assert_eq!(after("new ReportingObserver(show, {buffered: true, types: ['other']}).observe()"), "");
    assert_eq!(
        after(
            "const o = new ReportingObserver(show, {buffered: true}); o.observe(); \
             const r = o.takeRecords(); log(r.length + ' ' + o.takeRecords().length + ' ' + Object.keys(r[0])); \
             o.disconnect(); o.disconnect()"
        ),
        "2 0 body,type,url"
    );
    assert_eq!(after("try { new ReportingObserver() } catch (e) { log(e.name) }"), "TypeError");
}
