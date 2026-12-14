//! Paint Timing: first-paint and first-contentful-paint entries, marked in the rendering
//! update once the document paints (here without computed styles: every element counts as
//! rendered).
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
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn contentful_paint_waits_for_content() {
    let now = Rc::new(Cell::new(1.0));
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page { now: now.clone() }));
    w.load_html("<!doctype html><body><div id=main>   </div>");
    w.run_script(
        "var seen = []; new PerformanceObserver(l => l.getEntries().forEach(e => seen.push(e.name + '@' + e.startTime))).observe({type: 'paint'});",
    );
    now.set(5.0);
    w.run_animation_frames();
    w.run_tasks();
    // Whitespace isn't contentful.
    assert_eq!(eval(&mut w, "performance.getEntriesByType('paint').length + '|' + seen.join()"), "0|");
    w.run_script("document.getElementById('main').textContent = 'text';");
    now.set(9.0);
    w.run_animation_frames();
    w.run_tasks();
    assert_eq!(
        eval(
            &mut w,
            "var e = performance.getEntriesByType('paint'); \
             [e.map(x => x.name + '@' + x.startTime).join(), e[1] instanceof PerformancePaintTiming, e[1].paintTime, String(e[1].presentationTime), seen.join(), JSON.stringify(e[0])].join('|')"
        ),
        "first-paint@9,first-contentful-paint@9|true|9|null|first-paint@9,first-contentful-paint@9|\
         {\"name\":\"first-paint\",\"entryType\":\"paint\",\"startTime\":9,\"duration\":0,\"paintTime\":9,\"presentationTime\":null}"
    );
    // Reported once.
    now.set(12.0);
    w.run_script("document.body.append('more');");
    w.run_animation_frames();
    assert_eq!(eval(&mut w, "String(performance.getEntriesByType('paint').length)"), "2");
}
