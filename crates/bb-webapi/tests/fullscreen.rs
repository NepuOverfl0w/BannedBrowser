//! The Fullscreen API: requests need transient activation and consume it, the standard's
//! "in parallel" steps run in a task, the events wait for the rendering update, and frames'
//! containers become fullscreen with them.
use std::cell::Cell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::class::C;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

struct Screen {
    supported: bool,
    now: Cell<f64>,
}

impl Embedder for Screen {
    fn now_ms(&self) -> f64 {
        self.now.get()
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fullscreen(&self) -> bool {
        self.supported
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/html".into())],
            body: b"<!doctype html><body><div id=inner></div>".to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

fn window(supported: bool) -> Window {
    window_with(Rc::new(Screen { supported, now: Cell::new(0.0) }))
}

fn window_with(screen: Rc<Screen>) -> Window {
    let mut w = Window::new(Url::parse("https://example.test/page.html").unwrap(), screen);
    w.load_html("<!doctype html><body><div id=d></div><dialog id=dlg></dialog><svg><rect id=r /></svg>");
    w.fire_load();
    w
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

/// A trusted mousedown: the window gets transient activation (HTML §6.4.3).
fn activate(w: &mut Window) {
    w.dispatch_ui(C::MouseEvent, "mousedown", None, true, true, &[]);
}

/// Promise reactions, tasks (the requests' steps), then a rendering update (the events).
fn settle(w: &mut Window) {
    w.vm.run_jobs();
    while w.run_tasks() {}
    w.run_animation_frames();
    while w.run_tasks() {}
}

const LOG: &str = "var log = [];\
    document.addEventListener('fullscreenchange', function (e) {\
      log.push('change:' + (e.target.id || e.target.nodeName) + ':' + e.bubbles + ':' + e.composed + ':' + !!document.fullscreenElement);\
    });\
    document.addEventListener('fullscreenerror', function (e) { log.push('error:' + (e.target.id || e.target.nodeName)); });";

#[test]
fn a_request_needs_transient_activation_and_consumes_it() {
    let mut w = window(true);
    eval(&mut w, LOG);
    eval(&mut w, "d.requestFullscreen().then(function () { log.push('resolved'); }, function (e) { log.push('rejected:' + e.name); });");
    settle(&mut w);
    assert_eq!(eval(&mut w, "log.join(' ')"), "rejected:TypeError error:d");
    activate(&mut w);
    let out = eval(
        &mut w,
        "log = []; var p = d.requestFullscreen();\
         p.then(function () { log.push('resolved:' + (document.fullscreenElement === d)); });\
         [String(document.fullscreenElement), navigator.userActivation.isActive, navigator.userActivation.hasBeenActive].join(' ')",
    );
    // The element isn't fullscreen until the request's steps run; activation is consumed at once.
    assert_eq!(out, "null false true");
    while w.run_tasks() {}
    assert_eq!(
        eval(&mut w, "[log.join(' '), document.fullscreen, d.matches(':fullscreen'), document.querySelector(':fullscreen') === d].join(' ')"),
        "resolved:true true true true"
    );
    // The event waits for the rendering update; it bubbles and is composed.
    w.run_animation_frames();
    assert_eq!(eval(&mut w, "log.join(' ')"), "resolved:true change:d:true:true:true");
    // A second request has no activation left.
    eval(&mut w, "log = []; document.body.requestFullscreen().catch(function (e) { log.push(e.name); });");
    settle(&mut w);
    assert_eq!(
        eval(&mut w, "[log.join(' '), document.fullscreenElement.id].join(' ')"),
        "TypeError error:BODY d"
    );
}

#[test]
fn exit_fullscreen_takes_effect_in_a_task() {
    let mut w = window(true);
    activate(&mut w);
    eval(&mut w, "d.requestFullscreen();");
    settle(&mut w);
    eval(&mut w, LOG);
    let out = eval(
        &mut w,
        "var p = document.exitFullscreen(); p.then(function () { log.push('exited:' + document.fullscreenElement); });\
         String(document.fullscreenElement === d)",
    );
    assert_eq!(out, "true");
    settle(&mut w);
    assert_eq!(
        eval(&mut w, "log.join(' ') + ' ' + d.matches(':fullscreen')"),
        "exited:null change:d:true:true:false false"
    );
    // Nothing is fullscreen any more: exitFullscreen() rejects.
    eval(&mut w, "log = []; document.exitFullscreen().catch(function (e) { log.push(e.name); });");
    settle(&mut w);
    assert_eq!(eval(&mut w, "log.join(' ')"), "TypeError");
}

#[test]
fn removing_the_fullscreen_element_exits_and_fires_at_the_document() {
    let mut w = window(true);
    activate(&mut w);
    eval(&mut w, "d.requestFullscreen();");
    settle(&mut w);
    eval(&mut w, LOG);
    eval(&mut w, "d.onfullscreenchange = function () { log.push('handler'); }; d.remove();");
    assert_eq!(eval(&mut w, "String(document.fullscreenElement)"), "null");
    settle(&mut w);
    assert_eq!(eval(&mut w, "log.join(' ')"), "change:#document:true:true:false");
}

#[test]
fn dialogs_non_svg_root_svg_elements_and_unsupported_embedders_fail() {
    let mut w = window(true);
    eval(&mut w, LOG);
    for target in ["dlg", "document.getElementById('r')", "document.createElement('div')"] {
        activate(&mut w);
        eval(&mut w, &format!("{target}.requestFullscreen().catch(function (e) {{ log.push(e.name); }});"));
        settle(&mut w);
    }
    // A disconnected element's error goes to its document only if it is that document's.
    assert_eq!(
        eval(&mut w, "log.join(' ')"),
        "TypeError error:dlg TypeError error:r TypeError error:#document"
    );
    assert_eq!(eval(&mut w, "String(document.fullscreenEnabled)"), "true");
    let mut w = window(false);
    eval(&mut w, LOG);
    activate(&mut w);
    eval(&mut w, "d.requestFullscreen().catch(function (e) { log.push(e.name); });");
    settle(&mut w);
    assert_eq!(
        eval(&mut w, "[document.fullscreenEnabled, log.join(' ')].join(' ')"),
        "false TypeError error:d"
    );
}

#[test]
fn a_frames_element_makes_its_container_fullscreen() {
    let mut w = window(true);
    eval(&mut w, "var f = document.createElement('iframe'); f.id = 'f'; document.body.appendChild(f); f.src = 'frame.html';");
    w.settle_frames();
    eval(&mut w, LOG);
    eval(
        &mut w,
        "var inner = f.contentDocument.getElementById('inner'); var innerLog = [];\
         f.contentDocument.onfullscreenchange = function (e) { innerLog.push(e.target.id); };",
    );
    activate(&mut w);
    eval(&mut w, "inner.requestFullscreen();");
    settle(&mut w);
    assert_eq!(
        eval(&mut w, "[document.fullscreenElement.id, f.contentDocument.fullscreenElement.id, log.join(' '), innerLog.join(' '), f.matches(':fullscreen')].join(' ')"),
        "f inner change:f:true:true:true inner true"
    );
    // Exiting from the top-level document leaves fullscreen everywhere.
    eval(&mut w, "document.exitFullscreen();");
    settle(&mut w);
    assert_eq!(
        eval(
            &mut w,
            "[document.fullscreenElement, f.contentDocument.fullscreenElement, innerLog.length].join(' ')"
        ),
        "  2"
    );
}

#[test]
fn the_attributes_are_lenient_and_fullscreen_is_unscopable() {
    let mut w = window(true);
    let out = eval(
        &mut w,
        "document.fullscreenEnabled = false; document.fullscreen = true; document.fullscreenElement = d;\
         var u = Document.prototype[Symbol.unscopables];\
         [document.fullscreenEnabled, document.fullscreen, document.fullscreenElement, u.fullscreen,\
          Object.getPrototypeOf(u), typeof Element.prototype.requestFullscreen, 'onfullscreenchange' in window,\
          'onfullscreenerror' in d, 'fullscreenElement' in ShadowRoot.prototype,\
          document.implementation.createHTMLDocument('').fullscreenEnabled].join(' ')",
    );
    assert_eq!(out, "true false  true  function false true true false");
}

fn escape(w: &mut Window, ty: &str) {
    w.dispatch_ui(C::KeyboardEvent, ty, None, true, true, &[("key", Value::str("Escape"))]);
}

#[test]
fn escape_exits_fullscreen_unless_the_keyboard_is_locked_then_holding_it_does() {
    let screen = Rc::new(Screen { supported: true, now: Cell::new(0.0) });
    let mut w = window_with(screen.clone());
    activate(&mut w);
    eval(&mut w, "d.requestFullscreen();");
    settle(&mut w);
    // The page canceling the keydown doesn't keep it fullscreen.
    eval(&mut w, "addEventListener('keydown', function (e) { e.preventDefault(); });");
    escape(&mut w, "keydown");
    settle(&mut w);
    assert_eq!(eval(&mut w, "String(document.fullscreenElement)"), "null");
    // With keyboardLock: "browser", a tap doesn't exit; holding the key for two seconds does.
    activate(&mut w);
    eval(&mut w, "d.requestFullscreen({keyboardLock: 'browser'});");
    settle(&mut w);
    escape(&mut w, "keydown");
    escape(&mut w, "keyup");
    settle(&mut w);
    assert_eq!(eval(&mut w, "document.fullscreenElement.id"), "d");
    for t in [5000.0, 6000.0, 7000.0] {
        screen.now.set(t);
        escape(&mut w, "keydown");
        settle(&mut w);
    }
    assert_eq!(eval(&mut w, "String(document.fullscreenElement)"), "null");
    // An unknown keyboardLock value rejects the request.
    activate(&mut w);
    eval(&mut w, "var e; d.requestFullscreen({keyboardLock: 'all'}).catch(function (x) { e = x.name; });");
    settle(&mut w);
    assert_eq!(eval(&mut w, "e"), "TypeError");
}
