//! High Resolution Time, the Performance Timeline and User Timing: performance.now() and
//! timeOrigin (coarsened to 100 µs), mark()/measure() and their argument rules, the entry
//! buffer's getters, and PerformanceObserver (entryTypes, type with buffered, takeRecords,
//! disconnect, supportedEntryTypes).
use std::cell::Cell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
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
    fn time_origin_ms(&self) -> f64 {
        1_700_000_000_123.456_7
    }
}

fn run(src: &str) -> String {
    let now = Rc::new(Cell::new(10.123_45));
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page { now: now.clone() }));
    w.load_html("<!doctype html><body>");
    w.run_script(&format!("var log = []; {src}"));
    now.set(20.0);
    for _ in 0..4 {
        w.run_tasks();
    }
    match w.vm.run_script("log.join('|')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn now_marks_and_measures() {
    let got = run("log.push(performance.now(), performance.timeOrigin, JSON.stringify(performance.toJSON(), ['timeOrigin', 'navigation', 'type', 'redirectCount']));\
         log.push(performance instanceof Performance, Object.getPrototypeOf(Performance.prototype) === EventTarget.prototype);\
         var a = performance.mark('a');\
         var b = performance.mark('b', {startTime: 4, detail: {x: [1]}});\
         log.push(a instanceof PerformanceMark, a.entryType, a.startTime, a.duration, a.detail, b.startTime, b.detail.x[0]);\
         log.push(JSON.stringify(b.toJSON()));\
         var m1 = performance.measure('m1', 'b', 'a');\
         var m2 = performance.measure('m2', {start: 'b', duration: 1.5, detail: 7});\
         var m3 = performance.measure('m3');\
         log.push([m1.startTime, m1.duration, m2.startTime, m2.duration, m2.detail, m3.startTime, m3.duration].join(','));\
         function t(f) { try { f(); log.push('ok'); } catch (e) { log.push(e.name); } }\
         t(() => performance.measure('x', 'nope'));\
         t(() => performance.measure('x', {start: 1}, 'a'));\
         t(() => performance.measure('x', {detail: 1}));\
         t(() => performance.measure('x', {start: 1, duration: 1, end: 3}));\
         t(() => performance.mark('navigationStart'));\
         t(() => performance.mark('x', {startTime: -1}));\
         t(() => performance.measure('x', 'navigationStart', 'loadEventEnd'));\
         log.push(performance.getEntries().map(e => e.name).join(','));\
         log.push(performance.getEntriesByType('measure').length, performance.getEntriesByName('a', 'mark').length);\
         performance.clearMarks('a'); performance.clearMeasures();\
         log.push(performance.getEntries().map(e => e.name).join(','));\
         log.push(new PerformanceMark('c', {startTime: 2}).startTime, performance.getEntriesByName('c').length);");
    assert_eq!(
        got,
        "10.1|1700000000123.4|{\"timeOrigin\":1700000000123.4,\"navigation\":{\"type\":0,\"redirectCount\":0}}|true|true|\
         true|mark|10.1|0||4|1|{\"name\":\"b\",\"entryType\":\"mark\",\"startTime\":4,\"duration\":0}|\
         4,6.1,4,1.5,7,0,10.1|\
         SyntaxError|TypeError|TypeError|TypeError|SyntaxError|TypeError|InvalidAccessError|\
         https://example.test/,m3,b,m1,m2,a|3|1|https://example.test/,b|2|0"
    );
}

#[test]
fn observers() {
    let got = run("performance.mark('early');\
         new PerformanceObserver((list, obs, opts) => {\
           log.push('entryTypes ' + list.getEntries().map(e => e.entryType + ':' + e.name).join(',') + ' ' + opts.droppedEntriesCount + ' ' + (obs instanceof PerformanceObserver));\
         }).observe({entryTypes: ['mark', 'measure', 'bogus']});\
         new PerformanceObserver(list => log.push('buffered ' + list.getEntriesByName('early').length + ' ' + list.getEntries().length))\
           .observe({type: 'mark', buffered: true});\
         var quiet = new PerformanceObserver(list => log.push('quiet ' + list.getEntries().map(e => e.name).join(',')));\
         quiet.observe({type: 'mark'});\
         performance.mark('m');\
         performance.measure('ms');\
         log.push('taken ' + quiet.takeRecords().map(e => e.name).join(','));\
         var gone = new PerformanceObserver(() => log.push('disconnected'));\
         gone.observe({type: 'mark'}); performance.mark('n'); gone.disconnect();\
         function t(f) { try { f(); log.push('ok'); } catch (e) { log.push(e.name); } }\
         var o = new PerformanceObserver(() => {});\
         t(() => o.observe({}));\
         t(() => o.observe({entryTypes: ['mark'], type: 'mark'}));\
         o.observe({type: 'mark'});\
         t(() => o.observe({entryTypes: ['mark']}));\
         log.push(PerformanceObserver.supportedEntryTypes.join(','), Object.isFrozen(PerformanceObserver.supportedEntryTypes),\
                  PerformanceObserver.supportedEntryTypes === PerformanceObserver.supportedEntryTypes);");
    assert_eq!(
        got,
        "taken m|TypeError|TypeError|InvalidModificationError|event,first-input,mark,measure,navigation,paint,resource|true|true|\
         entryTypes measure:ms,mark:m,mark:n 0 true|buffered 1 3|quiet n"
    );
}
