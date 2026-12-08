//! HTML §8.1.4.7 unhandled promise rejections: `unhandledrejection` after the microtask
//! checkpoint for promises still without handlers, `rejectionhandled` for those handled
//! later, and the PromiseRejectionEvent interface.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Page;
impl Embedder for Page {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
}

fn run(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body>");
    w.run_script(src);
    for _ in 0..6 {
        w.run_tasks();
    }
    match w.vm.run_script("log.join('|')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn unhandled_rejections_fire_events_and_late_handlers_fire_rejectionhandled() {
    let got = run("var log = [];\
         addEventListener('unhandledrejection', e => {\
           log.push('unhandled ' + e.reason + ' ' + (e.promise instanceof Promise) + ' ' + e.cancelable);\
           if (e.reason === 'quiet') e.preventDefault();\
         });\
         onrejectionhandled = e => log.push('handled ' + e.reason + ' ' + e.cancelable);\
         var late = Promise.reject('late');\
         Promise.reject('quiet');\
         Promise.reject('caught').catch(() => {});\
         var soon = Promise.reject('soon'); Promise.resolve().then(() => soon.catch(() => {}));\
         setTimeout(() => late.catch(() => {}), 0);\
         var e = new PromiseRejectionEvent('x', {promise: late, reason: 1});\
         log.push(e.type + ' ' + (e.promise === late) + ' ' + e.reason);\
         try { new PromiseRejectionEvent('x', {}); } catch (err) { log.push(err.name); }");
    assert_eq!(
        got,
        "x true 1|TypeError|unhandled late true true|unhandled quiet true true|handled late false"
    );
}
