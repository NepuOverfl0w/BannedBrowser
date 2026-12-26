//! The wheel's events: who hears them, by which name, and who can cancel them.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::wheel::{heard, Hears, Wheel};
use bb_webapi::{Embedder, Window};

struct Plain;

impl Embedder for Plain {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
}

fn window() -> Window {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Plain));
    w.load_html(
        "<!doctype html><body><div id=a><div id=b></div></div><script>\
         var log = [], a = document.getElementById('a'), b = document.getElementById('b');</script>",
    );
    w.fire_load();
    w
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(&format!("String({src})")) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

/// Turn the wheel over #b after running `src`: whether the page leaves the scrolling to the
/// browser, and what it logged.
fn turn(src: &str) -> (bool, String) {
    let mut w = window();
    w.run_script(src);
    let b = w.host.docs.borrow()[w.host.main() as usize].get_element_by_id("b").unwrap();
    let wheel = Wheel { at: (30.0, 40.0), delta: (0.0, 48.0), shift: true, ..Default::default() };
    let proceed = w.wheel(b, &wheel);
    (proceed, eval(&mut w, "log.join(' ')"))
}

#[test]
fn the_event_says_what_the_wheel_did() {
    let (proceed, log) = turn(
        "a.onwheel = e => log.push(e.constructor.name, e.target.id, e.isTrusted, e.composed, e.clientX,\
         e.clientY, e.deltaX, e.deltaY, e.deltaMode, e.wheelDelta, e.wheelDeltaX, e.wheelDeltaY,\
         e.shiftKey, e.ctrlKey);",
    );
    assert_eq!(log, "WheelEvent b true true 30 40 0 48 0 -120 0 -120 true false");
    assert!(proceed);
}

#[test]
fn only_listeners_that_can_cancel_make_it_cancelable() {
    let listen = |on: &str, options: &str| {
        turn(&format!(
            "{on}.addEventListener('wheel', e => {{ e.preventDefault(); \
             log.push(e.cancelable, e.defaultPrevented); }}{options})"
        ))
    };
    assert_eq!(listen("a", ""), (false, "true true".into()));
    assert_eq!(listen("a", ", { passive: true }"), (true, "false false".into()));
    // The window, the document, its root element and body are passive unless they say otherwise.
    for on in ["window", "document", "document.documentElement", "document.body"] {
        assert_eq!(listen(on, ""), (true, "false false".into()), "{on}");
        assert_eq!(listen(on, ", { passive: false }"), (false, "true true".into()), "{on}");
    }
    let handler =
        |on: &str| turn(&format!("{on}.onwheel = e => {{ log.push(e.cancelable); return false; }}"));
    assert_eq!(handler("b"), (false, "true".into()));
    assert_eq!(handler("window"), (true, "false".into()));
}

#[test]
fn older_listeners_hear_it_by_the_older_name() {
    let (proceed, log) = turn(
        "for (const t of ['wheel', 'mousewheel']) b.addEventListener(t, e => log.push('b', e.type));\
         a.addEventListener('mousewheel', e => { log.push('a', e.type, e.wheelDelta); e.preventDefault(); });\
         window.addEventListener('wheel', e => log.push('window', e.type));",
    );
    assert_eq!(log, "b wheel a mousewheel -120 window wheel");
    assert!(!proceed);
    // Not the events of scripts.
    let (_, log) = turn(
        "b.addEventListener('mousewheel', e => log.push(e.isTrusted));\
         b.dispatchEvent(new WheelEvent('wheel', { bubbles: true }));",
    );
    assert_eq!(log, "true");
}

#[test]
fn the_browser_knows_whether_it_has_to_ask() {
    let mut w = window();
    assert_eq!(heard(&w.host), Hears::Nobody);
    w.run_script("addEventListener('click', () => {}); onwheel = () => {};");
    assert_eq!(heard(&w.host), Hears::Passively);
    w.run_script("a.addEventListener('mousewheel', () => {});");
    assert_eq!(heard(&w.host), Hears::MayCancel);
}
