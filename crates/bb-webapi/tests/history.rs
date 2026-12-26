//! Session history for scripts (HTML §7.2.4 History, §7.4.1 session history, §7.4.2.3.3
//! fragment navigation, §7.4.6 traversal).
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

/// Serves small documents, and records what the page tells the embedder about history.
#[derive(Default)]
struct Pages {
    changes: RefCell<Vec<(String, bool)>>,
}

impl Embedder for Pages {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let body = format!("<!doctype html><title>{}</title>", req.url.pathname());
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/html".into())],
            body: body.into_bytes(),
            body_error: None,
            timing: None,
        })
    }
    fn url_changed(&self, url: &Url, push: bool) {
        self.changes.borrow_mut().push((url.href(), push));
    }
}

fn window_with(pages: Rc<Pages>) -> Window {
    let mut w = Window::new(Url::parse("https://example.test/page.html").unwrap(), pages);
    w.load_html("<!doctype html><body>");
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
fn push_and_replace_state_change_the_url_the_state_and_the_length() {
    let pages = Rc::new(Pages::default());
    let mut w = window_with(pages.clone());
    let out = eval(
        &mut w,
        "var log = [history.length, String(history.state)];\
         var data = {n: 1};\
         history.pushState(data, '', 'two.html?x');\
         log.push(history.length, history.state.n, history.state !== data, location.href, document.URL === location.href);\
         history.replaceState('replaced', '', '#frag');\
         log.push(history.length, history.state, location.href, history.scrollRestoration);\
         log.join(' ')",
    );
    assert_eq!(
        out,
        "1 null 2 1 true https://example.test/two.html?x true 2 replaced https://example.test/two.html?x#frag auto"
    );
    // The embedder hears of each change of the page's history.
    assert_eq!(
        *pages.changes.borrow(),
        [
            ("https://example.test/two.html?x".to_string(), true),
            ("https://example.test/two.html?x#frag".to_string(), false),
        ]
    );
}

#[test]
fn urls_of_other_origins_and_unclonable_states_are_refused() {
    let mut w = window_with(Rc::new(Pages::default()));
    let out = eval(
        &mut w,
        "var r = [];\
         for (var u of ['https://other.test/', 'about:blank', 'data:text/html,', '//exa mple']) {\
           try { history.pushState(null, '', u); r.push('pushed'); } catch (e) { r.push(e.name); }\
         }\
         try { history.pushState(function () {}, ''); r.push('pushed'); } catch (e) { r.push(e.name); }\
         r.push(history.length);\
         r.join(' ')",
    );
    assert_eq!(out, "SecurityError SecurityError SecurityError SecurityError DataCloneError 1");
}

#[test]
fn back_and_forward_restore_states_with_popstate() {
    let mut w = window_with(Rc::new(Pages::default()));
    eval(
        &mut w,
        "var log = [], result;\
         history.pushState('a', '', 'a.html');\
         history.pushState('b', '', 'b.html');\
         onpopstate = function (e) {\
           log.push(e.state + ':' + location.pathname + ':' + history.state + ':' + (e instanceof PopStateEvent));\
           if (log.length == 1) history.back();\
           else if (log.length == 2) history.go(2);\
           else result = log.join(' ') + ' ' + history.length;\
         };\
         history.back();",
    );
    assert_eq!(wait(&mut w, "result"), "a:/a.html:a:true null:/page.html:null:true b:/b.html:b:true 3");
}

#[test]
fn a_hash_change_is_a_fragment_navigation_at_once_with_hashchange_after() {
    let mut w = window_with(Rc::new(Pages::default()));
    eval(
        &mut w,
        "var log = [], result;\
         onhashchange = function (e) {\
           log.push(e.oldURL.split('/').pop() + '>' + e.newURL.split('/').pop());\
           if (log.length == 6) result = log.join(' ');\
         };\
         onpopstate = function () { log.push('popstate'); };\
         location.hash = 'one';\
         log.push(location.hash + ' ' + history.length);\
         location.hash = 'one';\
         log.push(history.length);\
         history.back();",
    );
    // It fires popstate at once. Setting the same hash again does nothing; going back fires
    // popstate, then hashchange.
    assert_eq!(
        wait(&mut w, "result"),
        "popstate #one 2 2 page.html>page.html#one popstate page.html#one>page.html"
    );
}

#[test]
fn frame_navigations_are_steps_of_the_joint_session_history() {
    let mut w = window_with(Rc::new(Pages::default()));
    eval(
        &mut w,
        "var f = document.createElement('iframe'); document.body.appendChild(f);\
         var start = history.length; f.src = 'one.html';",
    );
    w.settle_frames();
    // The first navigation away from the initial about:blank replaces it.
    assert_eq!(eval(&mut w, "String(history.length - start)"), "0");
    eval(&mut w, "f.src = 'two.html';");
    w.settle_frames();
    eval(&mut w, "f.contentWindow.history.pushState('s', '', 'three.html');");
    assert_eq!(eval(&mut w, "[history.length - start, f.contentWindow.history.length].join(' ')"), "2 3");
    // Going back twice: the frame's pushed entry, then its first document again.
    eval(&mut w, "var result; f.onload = function () { result = f.contentDocument.title; }; history.go(-2);");
    for _ in 0..4 {
        w.run_tasks();
        w.settle_frames();
    }
    assert_eq!(wait(&mut w, "result"), "/one.html");
}

#[test]
fn location_replace_keeps_the_length() {
    let mut w = window_with(Rc::new(Pages::default()));
    eval(
        &mut w,
        "var f = document.createElement('iframe'); document.body.appendChild(f); f.src = 'one.html';",
    );
    w.settle_frames();
    eval(&mut w, "var start = history.length; f.contentWindow.location.replace('two.html');");
    w.run_tasks();
    w.settle_frames();
    assert_eq!(eval(&mut w, "[history.length - start, f.contentDocument.title].join(' ')"), "0 /two.html");
}

#[test]
fn a_removed_frames_history_throws() {
    let mut w = window_with(Rc::new(Pages::default()));
    let out = eval(
        &mut w,
        "var f = document.createElement('iframe'); document.body.appendChild(f);\
         var h = f.contentWindow.history; f.remove();\
         var r; try { h.length; r = 'read'; } catch (e) { r = e.name; } r",
    );
    assert_eq!(out, "SecurityError");
}

#[test]
fn following_a_fragment_link_is_a_fragment_navigation() {
    let mut w = window_with(Rc::new(Pages::default()));
    eval(
        &mut w,
        "var result; onhashchange = function (e) { result = e.newURL.split('/').pop() + ' ' + history.length; };\
         var a = document.createElement('a'); a.href = '#there'; document.body.append(a); a.click();\
         var now = location.hash; ''",
    );
    // HTML §4.6.4 follow the hyperlink → §7.4.2.2 navigate: the URL changes at once, the
    // hashchange event comes in a task.
    assert_eq!(eval(&mut w, "now"), "#there");
    assert_eq!(wait(&mut w, "result"), "page.html#there 2");
}

/// Load `frame.html` in a frame of a page that has loaded, run `code` in the frame's window
/// `when` (one of its events), and tell how many entries that added, and where the frame is.
fn added(when: &str, code: &str) -> String {
    let mut w = window_with(Rc::new(Pages::default()));
    eval(
        &mut w,
        "var f = document.createElement('iframe'), n; f.src = 'frame.html'; document.body.append(f); ''",
    );
    eval(
        &mut w,
        &format!(
            "function go(w) {{ n = history.length; with (w) {{ {code} }} }}\
             function link(w, href) {{\
               var a = w.document.createElement('a'); a.href = href; w.document.body.append(a); a.click(); }}\
             function submit(w, action, method) {{\
               var m = w.document.createElement('form'); m.action = action; m.method = method || 'get';\
               w.document.body.append(m); m.submit(); }}\
             if ('{when}' == 'loaded') f.onload = () => setTimeout(() => {{ f.onload = null; go(f.contentWindow) }});\
             else f.contentWindow.addEventListener('{when}', () => go(f.contentWindow), {{once: true}}); ''"
        ),
    );
    for _ in 0..20 {
        w.run_tasks();
    }
    eval(&mut w, "(history.length - n) + ' ' + f.contentWindow.location.href.split('/').pop()")
}

#[test]
fn a_document_that_is_not_completely_loaded_is_replaced() {
    // By its own location, its own form and its frame's src; not once it is loaded.
    for (code, end) in [
        ("w.location.href = 'x.html'", "x.html"),
        ("w.location.assign('x.html')", "x.html"),
        ("w.location.hash = 'x'", "frame.html#x"),
        ("submit(w, 'x.html')", "x.html?"),
        ("f.src = 'x.html'", "x.html"),
        ("f.srcdoc = 'x'", "about:srcdoc"),
    ] {
        for when in ["DOMContentLoaded", "load", "pageshow"] {
            assert_eq!(added(when, code), format!("0 {end}"), "{when}: {code}");
        }
        assert_eq!(added("loaded", code), format!("1 {end}"), "{code}");
    }
    // A link, window.open and pushState() add an entry all the same.
    for (code, end) in [
        ("link(w, 'x.html')", "x.html"),
        ("link(w, '#x')", "frame.html#x"),
        ("w.open('x.html', '_self')", "x.html"),
        ("w.history.pushState(0, '', 'x.html')", "x.html"),
    ] {
        for when in ["DOMContentLoaded", "load", "pageshow", "loaded"] {
            assert_eq!(added(when, code), format!("1 {end}"), "{when}: {code}");
        }
    }
}

#[test]
fn a_navigation_to_the_documents_own_url_replaces_it() {
    for (code, count) in [
        ("w.location.href = 'frame.html'", 0),
        ("link(w, 'frame.html')", 0),
        ("f.src = 'frame.html'", 0),
        // (Its URL has a query then.)
        ("submit(w, 'frame.html')", 1),
        ("submit(w, 'frame.html', 'post')", 1),
        // Of two navigations at once, only the last one happens.
        ("w.location.href = 'x.html'; w.location.href = 'y.html'", 1),
    ] {
        let out = added("loaded", code);
        assert_eq!(out.split(' ').next(), Some(&*count.to_string()), "{code}: {out}");
    }
}

#[test]
fn the_initial_blank_document_is_always_replaced() {
    let mut w = window_with(Rc::new(Pages::default()));
    let out = eval(
        &mut w,
        "var f = document.createElement('iframe'), log = [], loads = 0;\
         f.onload = () => loads++;\
         f.src = 'about:blank?a#b';\
         document.body.append(f);\
         var d = f.contentDocument, l = f.contentWindow.location;\
         log.push(loads, l.href);\
         l.hash = 'c'; log.push(l.href, history.length);\
         f.contentWindow.history.pushState(1, '', 'about:blank?a#d'); log.push(l.href, history.length);\
         f.src = 'about:blank?a#e'; log.push(l.href, history.length, d === f.contentDocument);\
         f.src = 'x.html'; log.join(' ')",
    );
    assert_eq!(out, "1 about:blank?a#b about:blank?a#c 1 about:blank?a#d 1 about:blank?a#e 1 true");
    let out = wait(&mut w, "loads == 2 ? history.length + f.contentWindow.location.pathname : undefined");
    assert_eq!(out, "1/x.html");
}

#[test]
fn a_document_on_its_way_out_has_no_load_event() {
    let mut w = window_with(Rc::new(Pages::default()));
    // The frame goes elsewhere before it loads: only the other document's events fire, and
    // pagehide only follows a pageshow.
    eval(
        &mut w,
        "var log = [], f = document.createElement('iframe'); f.src = 'a.html';\
         function watch(w, name) {\
           for (let type of ['load', 'pageshow', 'pagehide', 'unload'])\
             w.addEventListener(type, e => log.push(name + type + (e.persisted === false) + (e.target === w.document)));\
           w.addEventListener('DOMContentLoaded', () => { w.location = 'b.html' }, {once: true}); }\
         f.onload = () => log.push('frame ' + f.contentWindow.location.pathname);\
         document.body.append(f); watch(f.contentWindow, ''); ''",
    );
    for _ in 0..20 {
        w.run_tasks();
    }
    assert_eq!(eval(&mut w, "log.join()"), "unloadfalsetrue,frame /b.html");
    // window.stop() keeps it: its load events come after all.
    eval(
        &mut w,
        "log = []; f.remove(); f = document.createElement('iframe'); f.src = 'a.html';\
         f.onload = () => log.push('frame ' + f.contentWindow.location.pathname);\
         document.body.append(f); watch(f.contentWindow, '');\
         f.contentWindow.addEventListener('DOMContentLoaded', () => f.contentWindow.stop()); ''",
    );
    for _ in 0..20 {
        w.run_tasks();
    }
    let out = "loadfalsetrue,pageshowtruetrue,frame /a.html";
    assert_eq!(eval(&mut w, "log.join()"), out);
}

#[test]
fn only_a_frame_of_another_origin_loads_for_a_new_fragment() {
    for (src, loads) in [("frame.html", 1), ("https://other.test/frame.html", 2)] {
        let mut w = window_with(Rc::new(Pages::default()));
        eval(
            &mut w,
            &format!(
                "var f = document.createElement('iframe'), loads = 0; f.src = '{src}';\
                 f.onload = () => {{ if (++loads == 1) f.src += '#x'; }}; document.body.append(f); ''"
            ),
        );
        for _ in 0..20 {
            w.run_tasks();
        }
        assert_eq!(eval(&mut w, "loads + ' ' + history.length"), format!("{loads} 2"), "{src}");
    }
}
