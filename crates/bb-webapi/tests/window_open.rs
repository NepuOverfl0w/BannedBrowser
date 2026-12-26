//! window.open, window.close and window.opener (HTML §7.2.2.1), the rules for choosing a
//! navigable (HTML §7.3.1.7) and user activation (HTML §6.4.3).
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, OpenDisposition, Window};

/// Serves small pages: /popup.html posts a message to its opener; /titled.html has a title;
/// anything else is an empty document. With `disposition` set, new windows go elsewhere.
#[derive(Default)]
struct Pages {
    disposition: Option<OpenDisposition>,
    asked: RefCell<Vec<(String, bool)>>,
    referrers: RefCell<Vec<Option<String>>>,
    now: Cell<f64>,
}

impl Embedder for Pages {
    fn now_ms(&self) -> f64 {
        self.now.get()
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        self.referrers.borrow_mut().push(req.referrer.as_ref().map(Url::href));
        let body = match req.url.pathname().as_str() {
            "/popup.html" => {
                "<!doctype html><title>popup</title><script>\
                 opener && opener.postMessage('hello from ' + location.pathname + ' ' + name, '*');\
                 </script>"
            }
            "/titled.html" => "<!doctype html><title>titled</title>",
            _ => "<!doctype html>",
        };
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/html".into())],
            body: body.as_bytes().to_vec(),
            body_error: None,
            timing: None,
        })
    }
    fn open_auxiliary(&self, url: &Url, activated: bool) -> OpenDisposition {
        self.asked.borrow_mut().push((url.href(), activated));
        match self.disposition {
            Some(OpenDisposition::Elsewhere) if !activated => OpenDisposition::Blocked,
            Some(d) => d,
            None => OpenDisposition::Window,
        }
    }
}

fn window_with(pages: Rc<Pages>) -> Window {
    let mut w = Window::new(Url::parse("https://example.test/page.html").unwrap(), pages);
    w.load_html("<!doctype html><body>");
    w
}

fn window() -> Window {
    window_with(Rc::new(Pages::default()))
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

/// Run tasks until `expr` is a string.
fn wait(w: &mut Window, expr: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        w.run_tasks();
        match w.vm.run_script(expr) {
            Ok(Value::Undefined) => {}
            Ok(Value::String(s)) => return bb_js::vm::to_rust(&s),
            Ok(v) => panic!("{expr}: {v:?}"),
            Err(e) => panic!("{}", w.vm.describe(&e)),
        }
        assert!(Instant::now() < deadline, "timed out waiting for {expr}");
    }
}

#[test]
fn an_empty_url_opens_a_scriptable_about_blank_window() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var w = open();\
         [w !== window, w.opener === window, w.location.href, w.document.URL, w.name === '',\
          w.closed, w.document.readyState, w.origin].join(' ')",
    );
    assert_eq!(out, "true true about:blank about:blank true false complete https://example.test");
    // The new window's document can be scripted like a same-origin frame's.
    let out = eval(&mut w, "w.document.body.textContent = 'x'; w.document.body.textContent + ' ' + w.length");
    assert_eq!(out, "x 0");
}

#[test]
fn a_url_loads_in_a_task_and_the_page_talks_to_its_opener() {
    let mut w = window();
    eval(
        &mut w,
        "var result, w = open('popup.html', 'pop');\
         var before = w.location.href;\
         onmessage = function(e) {\
           result = [before, e.data, e.source === w, w.document.title, w.name, w.opener === window].join('|');\
         };",
    );
    assert_eq!(wait(&mut w, "result"), "about:blank|hello from /popup.html pop|true|popup|pop|true");
}

#[test]
fn a_named_window_is_reused_and_navigated() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var a = open('', 'named'), b = open('', 'named'), c = open('', 'other');\
                            [a === b, a === c, a.name, c.name].join(' ')",
    );
    assert_eq!(out, "true false named other");
    eval(&mut w, "var result; open('titled.html', 'named');");
    // The named window navigated: its document is now the titled one.
    let out = wait(&mut w, "var t = open('', 'named').document.title; t || undefined");
    assert_eq!(out, "titled");
    // `_self`, `_top` and `_parent` choose this window.
    let out = eval(
        &mut w,
        "[open('', '_self') === window, open('', '_top') === window,\
                            open('', '_parent') === window].join(' ')",
    );
    assert_eq!(out, "true true true");
}

#[test]
fn close_marks_a_window_closed_at_once_and_destroys_it_in_a_task() {
    let mut w = window();
    let out = eval(&mut w, "var w = open(); var before = w.closed; w.close(); [before, w.closed].join(' ')");
    assert_eq!(out, "false true");
    w.run_tasks();
    let out = eval(&mut w, "[w.closed, open('', '') === w].join(' ')");
    assert_eq!(out, "true false");
    assert_eq!(w.host.frames.borrow().popups.borrow().len(), 1);
    // The page's own window isn't script-closable here.
    eval(&mut w, "close()");
    w.run_tasks();
    assert_eq!(eval(&mut w, "String(closed)"), "false");
    assert!(w.take_console().iter().any(|m| m.contains("Scripts may close only the windows")));
}

#[test]
fn a_window_closes_itself_and_its_name_is_free_again() {
    let mut w = window();
    eval(&mut w, "var w = open('', 'self-closing'); w.eval('close()');");
    assert_eq!(eval(&mut w, "String(w.closed)"), "true");
    w.run_tasks();
    assert_eq!(eval(&mut w, "String(open('', 'self-closing') === w)"), "false");
}

#[test]
fn noopener_and_noreferrer_return_null_and_sever_the_opener() {
    let pages = Rc::new(Pages::default());
    let mut w = window_with(pages.clone());
    let out = eval(
        &mut w,
        "[open('popup.html', 'a', 'noopener'), open('popup.html', 'b', 'noreferrer'),\
          open('popup.html', 'c', 'noopener=0')].map(String).join(' ')",
    );
    assert_eq!(out, "null null [object Window]");
    for _ in 0..4 {
        w.run_tasks();
    }
    // Windows opened with noopener are in other browsing context groups: names don't find
    // them, and their pages see no opener.
    let out = eval(
        &mut w,
        "var result = []; onmessage = function(e) { result.push(e.data); };\
                            [open('', 'a').opener === window, open('', 'b').opener === window].join(' ')",
    );
    assert_eq!(out, "true true");
    assert_eq!(bb_webapi::frames::family(&w.host).len(), 6);
    // Only the noreferrer request went without a referrer.
    let refs = pages.referrers.borrow();
    assert_eq!(refs.iter().filter(|r| r.is_none()).count(), 1, "{refs:?}");
}

#[test]
fn the_features_argument_is_tokenized_as_html_says() {
    use bb_webapi::auxiliary::tokenize_features;
    let t = |s: &str| {
        tokenize_features(s).into_iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join(";")
    };
    assert_eq!(t("noopener"), "noopener=");
    assert_eq!(t("  NoOpener = YES , width=200"), "noopener=yes;width=200");
    assert_eq!(t("screenX=10,innerHeight=5,screeny=1"), "left=10;height=5;top=1");
    assert_eq!(t("a b=1,,c"), "a=;b=1;c=");
    assert_eq!(t("noopener=0,noopener"), "noopener=");
    assert_eq!(t("=,= ,"), "");
}

#[test]
fn opener_can_be_disowned_or_shadowed() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var w = open(); w.opener = null; var a = w.opener;\
         w.opener = 5; [String(a), w.opener, Object.getOwnPropertyDescriptor(w, 'opener').writable].join(' ')",
    );
    assert_eq!(out, "null 5 true");
    assert_eq!(eval(&mut w, "String(opener)"), "null");
}

#[test]
fn a_cross_origin_window_is_reached_through_its_wrapper() {
    let mut w = window();
    eval(&mut w, "var w = open('https://other.test/popup.html');");
    for _ in 0..3 {
        w.run_tasks();
    }
    let out = eval(
        &mut w,
        "var r; try { w.document; r = 'readable'; } catch (e) { r = e.name; }\
         [r, w.closed, w.opener === window].join(' ')",
    );
    assert_eq!(out, "SecurityError false true");
    // Its opener may navigate and close it.
    eval(&mut w, "w.location.href = 'https://other.test/titled.html'; w.close();");
    assert_eq!(eval(&mut w, "String(w.closed)"), "true");
}

#[test]
fn a_bad_url_throws_a_syntax_error() {
    let mut w = window();
    let out = eval(&mut w, "var r; try { open('https://['); } catch (e) { r = e.name; } r");
    assert_eq!(out, "SyntaxError");
}

#[test]
fn the_embedder_places_windows_and_blocks_popups_without_activation() {
    let pages = Rc::new(Pages { disposition: Some(OpenDisposition::Elsewhere), ..Default::default() });
    let mut w = window_with(pages.clone());
    // No user activation: blocked.
    assert_eq!(eval(&mut w, "String(open('titled.html'))"), "null");
    assert!(w.host.pending_popups.borrow().is_empty());
    // A trusted mousedown gives the window transient activation; one popup consumes it.
    w.dispatch_ui(bb_webapi::class::C::MouseEvent, "mousedown", None, true, true, &[]);
    assert_eq!(eval(&mut w, "[open('titled.html'), open('popup.html')].map(String).join(' ')"), "null null");
    let shown: Vec<String> = w.host.pending_popups.borrow().iter().map(|(u, _)| u.href()).collect();
    assert_eq!(shown, ["https://example.test/titled.html"]);
    assert_eq!(
        *pages.asked.borrow(),
        [
            ("https://example.test/titled.html".to_string(), false),
            ("https://example.test/titled.html".to_string(), true),
            ("https://example.test/popup.html".to_string(), false),
        ]
    );
    // Transient activation expires; Escape doesn't activate.
    w.dispatch_ui(bb_webapi::class::C::KeyboardEvent, "keydown", None, true, true, &[]);
    pages.now.set(10_000.0);
    assert_eq!(eval(&mut w, "String(open('titled.html'))"), "null");
    w.dispatch_ui(
        bb_webapi::class::C::KeyboardEvent,
        "keydown",
        None,
        true,
        true,
        &[("key", Value::str("Escape"))],
    );
    assert_eq!(eval(&mut w, "String(open('titled.html'))"), "null");
    assert_eq!(w.host.pending_popups.borrow().len(), 1);
}

#[test]
fn every_way_to_reach_a_window_gives_its_one_window_proxy() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var seen = [];\
         addEventListener('ping', function(e) { seen.push(this === window, e.currentTarget === window,\
                                                         e.target === self, e.composedPath()[0] === window); });\
         dispatchEvent(new Event('ping'));\
         [this === window, globalThis === window, window === self, self === frames, top === window,\
          parent === window, document.defaultView === window, new UIEvent('x', {view: window}).view === window]\
           .concat(seen).join(' ')",
    );
    assert_eq!(out, "true true true true true true true true true true true true");
    // A WindowProxy is not the Window: it can't be frozen, and its prototype is fixed.
    let out = eval(
        &mut w,
        "var r = [];\
         try { Object.preventExtensions(window); r.push('extensible'); } catch (e) { r.push(e.name); }\
         r.push(Reflect.setPrototypeOf(window, null), Reflect.setPrototypeOf(window, Object.getPrototypeOf(window)),\
                window instanceof Window, typeof window);\
         r.join(' ')",
    );
    assert_eq!(out, "TypeError false true true object");
}

#[test]
fn a_frames_window_proxy_survives_its_navigations() {
    let mut w = window();
    eval(
        &mut w,
        "var f = document.createElement('iframe'); document.body.appendChild(f); var cw = f.contentWindow;",
    );
    eval(&mut w, "f.src = 'titled.html';");
    w.settle_frames();
    let out = eval(
        &mut w,
        "[f.contentWindow === cw, cw.document.title, cw.closed, cw.parent === window].join(' ')",
    );
    assert_eq!(out, "true titled false true");
    // Navigated to another origin, the same object becomes a cross-origin window.
    eval(&mut w, "f.src = 'https://other.test/titled.html';");
    w.settle_frames();
    let out = eval(
        &mut w,
        "var r; try { cw.document; r = 'readable'; } catch (e) { r = e.name; }\
         [f.contentWindow === cw, r, cw.closed, cw.window === cw, cw.top === window].join(' ')",
    );
    assert_eq!(out, "true SecurityError false true true");
    // Removing the frame closes it; the proxy reports that.
    let out = eval(&mut w, "f.remove(); [cw.closed, f.contentWindow].join(' ')");
    assert_eq!(out, "true ");
}

#[test]
fn what_script_put_on_a_new_window_survives_its_first_same_origin_load() {
    let mut w = window();
    eval(
        &mut w,
        "var result, w = open('titled.html');\
         w.expando = 'kept'; w.addEventListener('load', function() { w.listened = true; });\
         w.onload = function() { result = [w.document.title, w.expando, w.listened, this === w].join(' '); };",
    );
    assert_eq!(wait(&mut w, "result"), "titled kept true true");
    // Not across origins: the other origin's window starts afresh.
    eval(&mut w, "var x = open('https://other.test/titled.html'); x.expando = 1;");
    for _ in 0..3 {
        w.run_tasks();
    }
    let out = eval(&mut w, "var r; try { r = String(x.expando); } catch (e) { r = e.name; } r");
    assert_eq!(out, "SecurityError");
}
