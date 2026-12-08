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
           if (log.length == 5) result = log.join(' ');\
         };\
         onpopstate = function () { log.push('popstate'); };\
         location.hash = 'one';\
         log.push(location.hash + ' ' + history.length);\
         location.hash = 'one';\
         log.push(history.length);\
         history.back();",
    );
    // Setting the same hash again does nothing; going back fires popstate, then hashchange.
    assert_eq!(wait(&mut w, "result"), "#one 2 2 page.html>page.html#one popstate page.html#one>page.html");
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
