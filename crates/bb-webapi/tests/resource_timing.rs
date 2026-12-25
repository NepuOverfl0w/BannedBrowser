//! Resource Timing: fetch() and XHR responses become PerformanceResourceTiming entries, with
//! their phases from the transport's timing, sizes and status for CORS-same-origin responses,
//! the timing allow check (Timing-Allow-Origin, also on redirects), and the resource timing
//! buffer (its limit, the resourcetimingbufferfull event, clearResourceTimings).
use std::cell::Cell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{CacheState, HttpRequest, HttpResponse, NetTiming};
use bb_webapi::{Embedder, Window};

/// A clock that advances 10 ms per request, and a network whose responses report phases at
/// 1–4 ms into the request. `/redirect` goes to `/data`; other.test answers with CORS (and
/// Timing-Allow-Origin for `/tao`).
struct Network {
    clock: Cell<f64>,
}

impl Embedder for Network {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        self.clock.get()
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        self.clock.set(self.clock.get() + 10.0);
        let path = request.url.pathname();
        let ty = if path.ends_with(".css") { "text/css" } else { "text/plain; charset=utf-8" };
        let mut headers = vec![("content-type".to_string(), ty.to_string())];
        if request.url.host().is_some_and(|h| h.serialize() == "other.test") {
            headers.push(("access-control-allow-origin".into(), "https://example.test".into()));
            if path == "/tao" {
                headers.push(("timing-allow-origin".into(), "https://example.test".into()));
            }
        }
        let status = if path == "/redirect" {
            headers.push(("location".into(), "/data".into()));
            302
        } else {
            200
        };
        let timing = NetTiming {
            domain_lookup_start: Some(1.0),
            domain_lookup_end: Some(1.5),
            connect_start: Some(1.5),
            connect_end: Some(2.0),
            secure_connection_start: Some(1.8),
            request_start: Some(2.5),
            response_start: Some(4.0),
            response_end: Some(5.0),
            encoded_body_size: 5,
            cache: match path.as_str() {
                "/cached" => CacheState::Local,
                "/validated" => CacheState::Validated,
                _ => CacheState::Network,
            },
            protocol: "h2".into(),
        };
        Ok(HttpResponse {
            url: request.url,
            status,
            status_text: "OK".into(),
            headers,
            body: if path == "/importer.css" {
                b"@import url(imported.css); @import 'importer.css';".to_vec()
            } else if path == "/preloaded.js" {
                b"window.ran = (window.ran || 0) + 1;".to_vec()
            } else {
                b"hello".to_vec()
            },
            body_error: None,
            timing: Some(timing),
        })
    }
}

fn run(src: &str) -> String {
    let net = Rc::new(Network { clock: Cell::new(100.0) });
    let mut w = Window::new(Url::parse("https://example.test/page").unwrap(), net.clone());
    w.load_html("<!doctype html><body>");
    w.run_script(&format!("var log = []; {src}"));
    for _ in 0..20 {
        w.run_tasks();
        net.clock.set(net.clock.get() + 1.0);
    }
    match w.vm.run_script("log.join('|')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn entries_for_fetches() {
    let got = run("new PerformanceObserver(list => {\
           for (const e of list.getEntries()) {\
             log.push([e.name.replace('https://', ''), e.initiatorType, e.nextHopProtocol, e.responseStatus,\
                       e.encodedBodySize, e.decodedBodySize, e.transferSize, e.contentType,\
                       e.redirectStart > 0, e.fetchStart <= e.domainLookupStart, e.domainLookupStart <= e.connectStart,\
                       e.connectStart <= e.secureConnectionStart, e.requestStart <= e.responseStart,\
                       e.responseStart <= e.responseEnd, e.duration >= 0, e instanceof PerformanceResourceTiming].join(' '));\
           }\
         }).observe({type: 'resource'});\
         fetch('/data').then(() => fetch('/redirect')).then(() => fetch('https://other.test/plain'))\
           .then(() => fetch('https://other.test/tao')).then(() => fetch('https://other.test/x', {mode: 'no-cors'}))\
           .then(() => { const x = new XMLHttpRequest(); x.open('GET', '/xhr'); x.send(); });\
         log.push(PerformanceObserver.supportedEntryTypes.join(','));");
    assert_eq!(
        got,
        "event,first-input,mark,measure,navigation,paint,resource|\
         example.test/data fetch h2 200 5 5 305 text/plain false true true true true true true true|\
         example.test/redirect fetch h2 200 5 5 305 text/plain true true true true true true true true|\
         other.test/plain fetch  200 5 5 0 text/plain false false true true true true true true|\
         other.test/tao fetch h2 200 5 5 305 text/plain false true true true true true true true|\
         other.test/x fetch  0 0 0 0  false false true true true true true true|\
         example.test/xhr xmlhttprequest h2 200 5 5 305 text/plain false true true true true true true true"
    );
}

#[test]
fn the_resource_timing_buffer() {
    let got = run("performance.setResourceTimingBufferSize(1);\
         performance.onresourcetimingbufferfull = () => {\
           log.push('full ' + performance.getEntriesByType('resource').length);\
           performance.setResourceTimingBufferSize(2);\
         };\
         fetch('/a').then(() => fetch('/b')).then(() => fetch('/c')).then(() => {\
           log.push(performance.getEntriesByType('resource').map(e => e.name.slice(-1)).join(','));\
           performance.clearResourceTimings();\
           log.push(performance.getEntriesByType('resource').length);\
         });");
    assert_eq!(got, "full 1|a,b|0");
}

#[test]
fn frame_navigations_their_containers_start() {
    // A same-origin frame and a cross-origin one with Timing-Allow-Origin are reported when
    // their responses end, with their phases; a cross-origin iframe without it reports the
    // fallback entry (start and end only) at its load event. The parent's script navigating
    // a frame is the container's navigation too.
    let got = run("var f = []; \
         function check() { \
           for (const e of performance.getEntriesByType('resource')) \
             log.push([e.name, e.initiatorType, e.requestStart > 0, e.responseEnd > e.startTime, e.responseStatus].join()); \
         } \
         for (const src of ['https://example.test/frame', 'https://other.test/x', 'https://other.test/tao']) { \
           const i = document.createElement('iframe'); i.src = src; \
           i.onload = () => { \
             f.push(src); \
             if (f.length == 3) frames[0].location.href = 'https://example.test/inner'; \
             if (f.length == 4) check(); \
           }; \
           document.body.append(i); \
         }");
    assert_eq!(
        got,
        "https://example.test/frame,iframe,true,true,200|\
         https://other.test/x,iframe,false,true,0|\
         https://other.test/tao,iframe,true,true,200|\
         https://example.test/inner,iframe,true,true,200"
    );
}

#[test]
fn stylesheet_links_load_through_fetch() {
    // A connected stylesheet link fetches its style sheet: `load` for a text/css response,
    // `error` for another type; a removed link's fetch fires nothing. Each is a resource
    // entry with initiatorType "link".
    let got = run("for (const href of ['/a.css', '/b.txt', '/c.css']) { \
           const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = href; \
           l.onload = l.onerror = e => log.push(href + ':' + e.type); \
           document.head.append(l); \
           if (href == '/c.css') l.remove(); \
         } \
         setTimeout(() => { \
           for (const e of performance.getEntriesByType('resource')) log.push(e.name + ',' + e.initiatorType); \
         }, 15);");
    assert_eq!(
        got,
        "/a.css:load|/b.txt:error|\
         https://example.test/a.css,link|https://example.test/b.txt,link|https://example.test/c.css,link"
    );
}

#[test]
fn parser_scripts_wait_for_the_style_sheets_before_them() {
    // HTML: a parser-inserted script waits while its document has a style sheet that is
    // blocking scripts, so the link's fetch has ended (and its load event fired) first.
    let net = Rc::new(Network { clock: Cell::new(100.0) });
    let mut w = Window::new(Url::parse("https://example.test/page").unwrap(), net.clone());
    w.load_html(
        "<!doctype html><head><link rel=stylesheet href=/a.css onload=\"window.loaded = true\">\
         <script>var seen = performance.getEntriesByType('resource').map(e => e.name + ',' + e.initiatorType) \
           + '|' + window.loaded;</script>",
    );
    match w.vm.run_script("seen") {
        Ok(Value::String(s)) => assert_eq!(bb_js::vm::to_rust(&s), "https://example.test/a.css,link|true"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn async_scripts_check_their_integrity() {
    // A script-inserted script's response is checked against its integrity metadata
    // (Subresource Integrity): a mismatch is a network error (`error`), a match runs it
    // (here "hello", a ReferenceError reported as such) and fires `load`.
    let got = run("window.onerror = () => log.push('threw'); \
         for (const [name, integrity] of [['bad', 'sha256-AAAA'], ['good', 'sha256-LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ=']]) { \
           const s = document.createElement('script'); s.src = '/' + name + '.js'; s.integrity = integrity; \
           s.onload = s.onerror = e => log.push(name + ':' + e.type); \
           document.head.append(s); \
         }");
    assert_eq!(got, "bad:error|threw|good:load");
}

#[test]
fn script_inserted_scripts_delay_the_load_event() {
    // HTML §4.12.1.1: the script's fetch delays its document's load event, so a script the
    // page inserts runs (here: "hello", a ReferenceError) before `load`.
    let net = Rc::new(Network { clock: Cell::new(100.0) });
    let mut w = Window::new(Url::parse("https://example.test/page").unwrap(), net.clone());
    w.load_html(
        "<!doctype html><head><script>var order = []; \
         window.onerror = () => order.push('ran'); window.onload = () => order.push('load'); \
         const s = document.createElement('script'); s.src = '/x.js'; document.head.append(s);</script>",
    );
    // The embedder's own subresources are in: it asks for the load event.
    w.fire_load();
    for _ in 0..10 {
        w.run_tasks();
    }
    match w.vm.run_script("order.join()") {
        Ok(Value::String(s)) => assert_eq!(bb_js::vm::to_rust(&s), "ran,load"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn blocking_is_a_token_list_over_the_attribute() {
    // HTML §2.6.4: `blocking` is a [SameObject, PutForwards=value] DOMTokenList whose only
    // supported token is "render"; a script-inserted script with it is render-blocking.
    let got = run("const s = document.createElement('script'); \
         s.blocking = 'render'; \
         log.push(s.getAttribute('blocking'), s.blocking === s.blocking, s.blocking instanceof DOMTokenList, \
           s.blocking.supports('render'), s.blocking.supports('x'), s.blocking.length); \
         s.blocking.add('x'); log.push(s.getAttribute('blocking')); \
         s.blocking.remove('x'); s.src = '/b.js'; document.head.append(s); \
         setTimeout(() => log.push(performance.getEntriesByName('https://example.test/b.js')[0].renderBlockingStatus), 15);");
    assert_eq!(got, "render|true|true|true|false|1|render x|blocking");
}

#[test]
fn preload_prefetch_and_modulepreload_links_fetch() {
    // A preload link fetches with initiator type "link" and fires load (even for a status
    // that isn't ok); a module preload with a non-script-like `as` fires error without a
    // fetch; relList supports the link types; `as` reflects known values in lowercase.
    let got = run("const add = (rel, href, as) => { \
           const l = document.createElement('link'); l.rel = rel; l.href = href; if (as !== undefined) l.as = as; \
           l.onload = l.onerror = e => log.push(rel + ':' + e.type); document.head.append(l); return l; }; \
         add('preload', '/p.css', 'Style'); add('modulepreload', '/m.js', 'audio'); add('prefetch', '/f.txt'); \
         const r = document.createElement('link'); r.setAttribute('as', 'IMAGE'); \
         log.push(r.as, r.relList.supports('preload'), r.relList.supports('noopener'), \
           document.createElement('a').relList.supports('noopener')); \
         setTimeout(() => { for (const e of performance.getEntriesByType('resource')) \
           log.push(e.name.slice(20) + ',' + e.initiatorType); }, 15);");
    assert_eq!(
        got,
        "image|true|false|true|preload:load|modulepreload:error|prefetch:load|/p.css,link|/f.txt,link"
    );
}

#[test]
fn a_preloaded_response_is_consumed_once() {
    // HTML §4.6.7: a request with the preload's key takes the preloaded response (one
    // fetch, one entry); a second request goes to the network again.
    let got = run(
        "const p = document.createElement('link'); p.rel = 'preload'; p.as = 'style'; p.href = '/x.css'; \
         p.onload = () => { \
           const s = document.createElement('link'); s.rel = 'stylesheet'; s.href = '/x.css'; \
           s.onload = () => { \
             log.push(performance.getEntriesByName('https://example.test/x.css').length); \
             const t = document.createElement('link'); t.rel = 'stylesheet'; t.href = '/x.css'; \
             t.onload = () => log.push(performance.getEntriesByName('https://example.test/x.css').length); \
             document.head.append(t); \
           }; \
           document.head.append(s); \
         }; \
         document.head.append(p);",
    );
    assert_eq!(got, "1|2");
}

#[test]
fn parser_scripts_consume_preloaded_responses() {
    // HTML §4.6.7: a parser-blocking script with a preload's key takes its response (this
    // embedder can't fetch scripts itself), and only the preload has a resource entry.
    let net = Rc::new(Network { clock: Cell::new(100.0) });
    let mut w = Window::new(Url::parse("https://example.test/page").unwrap(), net.clone());
    w.load_html(
        "<!doctype html><head><link rel=preload as=script href=/preloaded.js>\
         <script src=/preloaded.js></script>\
         <script>var seen = window.ran + '|' + performance.getEntriesByType('resource') \
           .map(e => e.name + ',' + e.initiatorType);</script>",
    );
    match w.vm.run_script("seen") {
        Ok(Value::String(s)) => {
            assert_eq!(bb_js::vm::to_rust(&s), "1|https://example.test/preloaded.js,link")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_style_sheet_loads_its_imports_first() {
    // CSS Cascade §2.1: a sheet's @imports are fetched (initiator type "css"; a cycle isn't
    // fetched again), and the link's load event waits for them.
    let got =
        run("const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = '/importer.css'; \
         l.onload = () => { for (const e of performance.getEntriesByType('resource')) \
           log.push(e.name.slice(20) + ',' + e.initiatorType); }; \
         document.head.append(l);");
    assert_eq!(got, "/importer.css,link|/imported.css,css");
}

#[test]
fn a_repeated_preload_leaves_the_sheet_waiting_for_the_first_one() {
    // The style sheet takes the first preload's response; the second preload of the same URL
    // has an entry of its own. (It used to replace the first one, and the page waited 30 s
    // for a sheet that never came.)
    let net = Rc::new(Network { clock: Cell::new(100.0) });
    let mut w = Window::new(Url::parse("https://example.test/page").unwrap(), net);
    let started = std::time::Instant::now();
    w.load_html(
        "<!doctype html><link rel=preload as=style href=/x.css>\
         <link rel=stylesheet href=/x.css onload='window.loaded = true'>\
         <link rel=preload as=style href=/x.css><script>window.ran = true</script>",
    );
    for _ in 0..20 {
        w.run_tasks();
    }
    assert!(started.elapsed().as_secs() < 20, "took {:?}", started.elapsed());
    let r = w.vm.run_script("loaded && ran");
    assert!(matches!(r, Ok(Value::Bool(true))), "{r:?}");
}

#[test]
fn cached_and_validated_responses() {
    // A response the server confirmed with 304 is the cache's too, but its headers came over
    // the network (Resource Timing §4.3 deliveryType, transferSize).
    let got = run("(async () => { \
         for (const u of ['/data', '/cached', '/validated']) await (await fetch(u)).text(); \
         for (const e of performance.getEntriesByType('resource')) \
           log.push([e.name.slice(21), e.deliveryType, e.transferSize, e.encodedBodySize].join()); })()");
    assert_eq!(got, "data,,305,5|cached,cache,0,5|validated,cache,300,5");
}
