//! Navigation Timing: the window's PerformanceNavigationTiming entry (from the
//! navigation's fetch and the document's load timing), the legacy `performance.timing` and
//! `performance.navigation`, the `navigation` entry type for observers, and the window's
//! time origin at the navigation's start.
use std::cell::Cell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::NetTiming;
use bb_webapi::perf::NavFetch;
use bb_webapi::{Embedder, Window};

struct Page {
    now: Rc<Cell<f64>>,
}

impl Embedder for Page {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        self.now.get()
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn time_origin_ms(&self) -> f64 {
        1_700_000_000_000.0
    }
}

const ORIGIN: f64 = 1_700_000_000_000.0;

fn fetch(redirects: u32, allowed: bool) -> NavFetch {
    NavFetch {
        // The navigation started 50 ms before the embedder's clock did.
        start: ORIGIN - 50.0,
        hop_start: ORIGIN - 40.0,
        end: ORIGIN - 5.0,
        redirects,
        same_origin: allowed,
        redirects_allowed: allowed,
        timing: Some(NetTiming {
            domain_lookup_start: Some(1.0),
            domain_lookup_end: Some(2.0),
            connect_start: Some(2.0),
            connect_end: Some(4.0),
            secure_connection_start: Some(3.0),
            request_start: Some(5.0),
            response_start: Some(20.0),
            response_end: Some(30.0),
            encoded_body_size: 1200,
            cache: Default::default(),
            protocol: "h2".into(),
        }),
        status: 200,
        content_type: "text/html".into(),
        content_encoding: "gzip".into(),
        server_timing: "db;dur=12.5;desc=\"query\", cache".into(),
        decoded: 4000,
        https: true,
    }
}

fn run(nav: Option<NavFetch>, kind: &'static str, src: &str) -> String {
    let now = Rc::new(Cell::new(1.0));
    let mut w =
        Window::new(Url::parse("https://example.test/doc").unwrap(), Rc::new(Page { now: now.clone() }));
    w.set_navigation(nav, kind);
    w.run_script("var log = [];");
    w.load_html(&format!("<!doctype html><body><script>{src}</script>"));
    now.set(3.0);
    w.fire_load();
    now.set(4.0);
    for _ in 0..4 {
        w.run_tasks();
        w.settle_frames();
    }
    match w.vm.run_script("log.join('|')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn entry_from_the_fetch_and_load_timing() {
    let got = run(
        Some(fetch(0, true)),
        "navigate",
        "var e = performance.getEntriesByType('navigation')[0];\
         log.push(e instanceof PerformanceNavigationTiming, e instanceof PerformanceResourceTiming, e.name, e.entryType, e.startTime);\
         log.push(e.initiatorType, e.nextHopProtocol, e.fetchStart, e.domainLookupStart, e.connectEnd, e.secureConnectionStart, e.requestStart, e.responseStart, e.responseEnd);\
         log.push(e.transferSize, e.encodedBodySize, e.decodedBodySize, e.responseStatus, e.contentEncoding, e.type, e.redirectCount);\
         log.push(performance.now(), e.duration, e.loadEventEnd, e.domInteractive);\
         addEventListener('load', () => setTimeout(() => {\
           log.push('after', e.domInteractive, e.domContentLoadedEventStart <= e.domContentLoadedEventEnd, e.domComplete, e.loadEventStart, e.loadEventEnd, e.duration);\
           var j = e.toJSON(); log.push(j.type, j.loadEventEnd, 'notRestoredReasons' in j);\
         }));",
    );
    assert_eq!(
        got,
        "true|true|https://example.test/doc|navigation|0|\
         navigation|h2|0|11|14|13|15|30|45|\
         1500|1200|4000|200|gzip|navigate|0|\
         51|0|0|0|\
         after|51|true|53|53|53|53|navigate|53|true"
    );
}

#[test]
fn legacy_timing_and_navigation() {
    let got = run(
        Some(fetch(2, true)),
        "reload",
        "addEventListener('load', () => setTimeout(() => {\
           var t = performance.timing, o = performance.timeOrigin;\
           log.push(performance.timing === t, t.navigationStart === Math.floor(o), t.fetchStart - t.navigationStart, t.redirectStart === t.navigationStart, t.redirectEnd - t.navigationStart);\
           log.push(t.unloadEventStart, t.domLoading - t.navigationStart, t.loadEventEnd - t.navigationStart);\
           log.push(performance.navigation.type, PerformanceNavigation.TYPE_RELOAD, performance.navigation.redirectCount);\
           var j = JSON.parse(JSON.stringify(performance));\
           log.push(typeof j.timing.fetchStart, j.navigation.type);\
         }));",
    );
    assert_eq!(got, "true|true|10|true|10|0|45|53|1|1|2|number|1");
}

#[test]
fn cross_origin_redirects_are_hidden() {
    let got = run(
        Some(fetch(1, false)),
        "navigate",
        "var e = performance.getEntriesByType('navigation')[0];\
         log.push(e.redirectCount, e.redirectStart, e.redirectEnd, e.fetchStart, performance.timing.redirectStart);",
    );
    assert_eq!(got, "0|0|0|0|0");
}

#[test]
fn observers_see_the_entry_after_load() {
    let got = run(
        None,
        "navigate",
        "log.push(PerformanceObserver.supportedEntryTypes.join());\
         new PerformanceObserver(l => log.push('observed', l.getEntries()[0].entryType, l.getEntries()[0].duration)).observe({type: 'navigation'});\
         var e = performance.getEntriesByType('navigation')[0];\
         log.push(e.fetchStart, e.nextHopProtocol === '', e.transferSize);",
    );
    assert_eq!(
        got,
        "event,first-input,mark,measure,navigation,paint,resource|0|true|0|observed|navigation|3"
    );
}

#[test]
fn server_timing_on_the_navigation_entry() {
    let got = run(
        Some(fetch(0, true)),
        "navigate",
        "var e = performance.getEntriesByType('navigation')[0], st = e.serverTiming;\
         log.push(st === e.serverTiming, Object.isFrozen(st), st.length, st[0] instanceof PerformanceServerTiming);\
         log.push(st[0].name, st[0].duration, st[0].description, JSON.stringify(st[1]), JSON.stringify(e.toJSON().serverTiming[0]));",
    );
    assert_eq!(
        got,
        "true|true|2|true|db|12.5|query|{\"name\":\"cache\",\"duration\":0,\"description\":\"\"}|\
         {\"name\":\"db\",\"duration\":12.5,\"description\":\"query\"}"
    );
}

/// A frame's next document can be there before the clock has moved on; the unload times of the
/// one before it are exposed all the same.
#[test]
fn a_frame_unloaded_at_once_has_unload_times() {
    let got = run(
        None,
        "navigate",
        "var f = document.createElement('iframe'); f.srcdoc = 'one';\
         f.onload = () => {\
           var e = f.contentWindow.performance.getEntriesByType('navigation')[0];\
           log.push(f.contentDocument.body.textContent, e.unloadEventStart > 0, e.unloadEventEnd >= e.unloadEventStart);\
           if (f.srcdoc == 'one') f.srcdoc = 'two';\
         };\
         document.body.append(f);",
    );
    assert_eq!(got, "one|false|true|two|true|true");
}
