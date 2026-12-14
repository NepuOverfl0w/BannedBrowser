//! Event Timing: PerformanceEventTiming entries for trusted input events, their durations
//! from the rendering update, interaction ids, first-input and performance.eventCounts.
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
    fn test_driver(&self) -> bool {
        true
    }
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_press_is_one_interaction_reported_at_the_rendering_update() {
    let now = Rc::new(Cell::new(1.0));
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page { now: now.clone() }));
    w.load_html("<!doctype html><body><div><button id=b>go</button></div>");
    w.run_script(
        "var seen = []; var b = document.getElementById('b'); \
         new PerformanceObserver(l => l.getEntries().forEach(e => seen.push(e.name + ':' + e.duration))) \
           .observe({type: 'event', durationThreshold: 16}); \
         var mouse = {bubbles: true, cancelable: true, pointerId: 1, pointerType: 'mouse'};",
    );
    now.set(10.0);
    w.run_script("__bbTestDriver(b, 'pointerdown', mouse);");
    now.set(40.0);
    w.run_animation_frames();
    w.run_tasks();
    // The pointerdown waits for the end of its press.
    assert_eq!(eval(&mut w, "seen.join()"), "");
    now.set(41.0);
    w.run_script("__bbTestDriver(b, 'pointerup', mouse); __bbTestDriver(b, 'click', mouse); b.click();");
    now.set(60.0);
    w.run_animation_frames();
    w.run_tasks();
    // Durations run to the rendering update, rounded to 8 ms; the untrusted click isn't
    // measured.
    assert_eq!(eval(&mut w, "seen.join()"), "pointerdown:32,pointerup:16,click:16");
    assert_eq!(
        eval(
            &mut w,
            "var f = performance.getEntriesByType('first-input'); \
             [f.length, f[0].name, f[0].duration, f[0].processingStart, f[0].target === b, \
              f[0].interactionId > 0, f[0] instanceof PerformanceEventTiming, f[0].targetSelector, \
              performance.getEntriesByType('event').length, performance.interactionCount, \
              performance.eventCounts.get('click'), performance.eventCounts.get('keydown'), \
              performance.eventCounts.size, performance.eventCounts === performance.eventCounts, \
              Object.keys(f[0].toJSON()).join(' ')].join('|')"
        ),
        "1|pointerdown|32|10|true|true|true|BUTTON#b|0|1|1|0|36|true|\
         name entryType startTime duration processingStart processingEnd cancelable targetSelector interactionId"
    );
    // A key press is another interaction; its keydown and keyup share an id.
    w.run_script(
        "var ids = {}; new PerformanceObserver(l => l.getEntries().forEach(e => ids[e.name] = e.interactionId)) \
           .observe({type: 'event', durationThreshold: 16}); \
         __bbTestDriver(b, 'keydown', {bubbles: true, code: 'KeyA', key: 'a'}); \
         __bbTestDriver(b, 'keyup', {bubbles: true, code: 'KeyA', key: 'a'});",
    );
    now.set(90.0);
    w.run_animation_frames();
    w.run_tasks();
    assert_eq!(
        eval(
            &mut w,
            "[ids.keydown > 0, ids.keydown === ids.keyup, ids.keydown !== performance.getEntriesByType('first-input')[0].interactionId, \
              performance.interactionCount].join()"
        ),
        "true,true,true,2"
    );
}

#[test]
fn short_events_need_a_lower_threshold_and_the_selector_is_a_path() {
    let now = Rc::new(Cell::new(1.0));
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page { now: now.clone() }));
    w.load_html("<!doctype html><body><p>a</p><p><span>x</span></p>");
    w.run_script(
        "var dflt = [], low = []; \
         new PerformanceObserver(l => l.getEntries().forEach(e => dflt.push(e.name))).observe({type: 'event'}); \
         new PerformanceObserver(l => l.getEntries().forEach(e => low.push(e.name + '@' + e.targetSelector))) \
           .observe({type: 'event', durationThreshold: 1}); \
         __bbTestDriver(document.querySelector('span'), 'mouseover', {bubbles: true});",
    );
    now.set(25.0);
    w.run_animation_frames();
    w.run_tasks();
    // 24 ms: under the default 104, over the least threshold (16, even when asked for 1).
    assert_eq!(
        eval(&mut w, "[dflt.join(), low.join()].join('|')"),
        "|mouseover@HTML > BODY:nth-child(2) > P:nth-child(2) > SPAN:nth-child(1)"
    );
    assert!(
        eval(&mut w, "String(PerformanceObserver.supportedEntryTypes)").starts_with("event,first-input,mark")
    );
}
