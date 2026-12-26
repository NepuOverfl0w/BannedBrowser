//! The Navigation API (HTML §7.2.6): entries, the navigate event and what listeners make of it.
use std::rc::Rc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::form_submission::NavSource;
use bb_webapi::navigation::UserNavigation;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

/// Serves small documents.
struct Pages;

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
}

fn window() -> Window {
    let mut w = Window::new(Url::parse("https://example.test/page.html").unwrap(), Rc::new(Pages));
    w.load_html("<!doctype html><body><p id=there>");
    w.fire_load();
    w
}

fn eval(w: &mut Window, src: &str) -> String {
    let r = w.vm.run_script(src);
    w.vm.run_jobs();
    match r {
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
        w.vm.run_jobs();
        match w.vm.run_script(expr) {
            Ok(Value::Undefined) => {}
            Ok(Value::String(s)) => return bb_js::vm::to_rust(&s),
            Ok(v) => panic!("{expr}: {v:?}"),
            Err(e) => panic!("{}", w.vm.describe(&e)),
        }
        assert!(Instant::now() < deadline, "timed out waiting for {expr}");
    }
}

/// The part of an entry's URL after the last slash, and `log`.
const NAME: &str = "var file = u => u.split('/').pop(), log = [];";

/// A page with a loaded frame `f` in it.
fn window_with_frame() -> Window {
    let mut w = window();
    eval(&mut w, NAME);
    eval(&mut w, "var f = document.createElement('iframe'); f.src = 'one.html'; document.body.append(f); ''");
    w.settle_frames();
    w
}

#[test]
fn entries_follow_the_session_history() {
    let mut w = window();
    eval(&mut w, NAME);
    let out = eval(
        &mut w,
        "var first = navigation.currentEntry;\
         navigation.updateCurrentEntry({ state: { n: 1 } });\
         history.pushState(null, '', 'two.html');\
         var second = navigation.currentEntry;\
         history.replaceState(null, '', 'three.html');\
         var third = navigation.currentEntry;\
         location.hash = 'there';\
         [navigation.entries().map(e => file(e.url)), first.index, second.index, third.index,\
          second.key == third.key, second.id == third.id, first.getState().n, first === navigation.entries()[0],\
          navigation.canGoBack, navigation.canGoForward].join(' ')",
    );
    assert_eq!(out, "page.html,three.html,three.html#there 0 -1 1 true false 1 true true false");
    // Back by key, over two entries; the state it was given is still there.
    eval(
        &mut w,
        "var result; navigation.traverseTo(first.key).finished.then(e => {\
           result = [e === first, file(location.href), navigation.canGoForward].join(' '); }); ''",
    );
    assert_eq!(wait(&mut w, "result"), "true page.html true");
    // A new entry ends the ones after it.
    let out = eval(
        &mut w,
        "third.ondispose = () => log.push('dispose'); history.pushState(null, '', 'four.html');\
         [navigation.entries().map(e => file(e.url)), third.index, log].join(' ')",
    );
    assert_eq!(out, "page.html,four.html -1 dispose");
}

#[test]
fn a_listener_can_handle_a_navigation() {
    let mut w = window();
    eval(&mut w, NAME);
    eval(
        &mut w,
        "var result, done;\
         for (const t of ['currententrychange', 'navigatesuccess', 'navigateerror'])\
           navigation.addEventListener(t, () => log.push(t));\
         navigation.onnavigate = e => { log.push(e.navigationType, String(e.canIntercept), e.info);\
           e.intercept({ handler: () => { log.push('handler', file(location.href));\
             return new Promise(r => done = r); } }); };\
         var r = navigation.navigate('app/', { info: 'why', state: 7 });\
         r.committed.then(e => { log.push('committed ' + e.getState());\
           log.push(navigation.transition.navigationType); done(); });\
         r.finished.then(() => { log.push('finished ' + navigation.transition); result = log.join(' '); }); ''",
    );
    assert_eq!(
        wait(&mut w, "result"),
        "push true why currententrychange handler  committed 7 push navigatesuccess finished null"
    );
    // The page has not gone anywhere else.
    assert!(w.host.pending_navigation.borrow().is_none());
    assert_eq!(w.host.url.borrow().href(), "https://example.test/app/");
}

#[test]
fn a_listener_can_cancel_a_navigation() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var log = []; navigation.onnavigateerror = e => log.push(e.error.name);\
         navigation.onnavigate = e => { e.signal.onabort = () => log.push('abort'); e.preventDefault(); };\
         location.href = 'two.html'; location.hash = 'there'; history.pushState(null, '', 'three.html');\
         navigation.reload().committed.catch(() => {});\
         log.join(' ') + location.pathname",
    );
    assert_eq!(out, format!("{}/page.html", ["abort AbortError"; 4].join(" ")));
    assert!(w.host.pending_navigation.borrow().is_none());
}

#[test]
fn a_later_navigation_aborts_the_one_going_on() {
    let mut w = window();
    eval(
        &mut w,
        "var result, log = []; navigation.onnavigate = e => e.intercept({ handler: () => new Promise(() => {}) });\
         var one = navigation.navigate('#one'); one.finished.catch(e => log.push(e.name));\
         one.committed.then(() => { navigation.onnavigate = null; navigation.navigate('#two').finished.then(() => {\
           result = [log, location.hash, navigation.entries().length].join(' '); }); }); ''",
    );
    assert_eq!(wait(&mut w, "result"), "AbortError #two 3");
}

#[test]
fn a_precommit_handler_can_redirect() {
    let mut w = window();
    eval(
        &mut w,
        "var result; navigation.onnavigate = e => e.intercept({ precommitHandler: async c => {\
             await null; var before = location.pathname;\
             c.redirect('login.html', { history: 'replace', state: before }); } });\
         navigation.navigate('secret.html').finished.then(e => {\
           result = [location.pathname, e.getState(), history.length].join(' '); }); ''",
    );
    assert_eq!(wait(&mut w, "result"), "/login.html /page.html 1");
}

#[test]
fn a_frames_documents_have_their_entries_and_activation() {
    let mut w = window_with_frame();
    eval(
        &mut w,
        "f.contentWindow.navigation.onnavigate = e => log.push(e.navigationType, file(e.destination.url));\
         f.contentWindow.location.href = 'two.html'; ''",
    );
    w.settle_frames();
    let out = eval(
        &mut w,
        "var n = f.contentWindow.navigation;\
         [log, n.entries().map(e => file(e.url)), n.currentEntry.index, n.activation.navigationType,\
          file(n.activation.from.url), n.activation.entry === n.currentEntry].join(' ')",
    );
    assert_eq!(out, "push,two.html one.html,two.html 1 push one.html true");
    // Back in the frame alone, though the page has moved since: the nearest step.
    eval(
        &mut w,
        "location.hash = 'there'; var result;\
         f.onload = () => { n = f.contentWindow.navigation;\
           result = [file(n.currentEntry.url), n.entries().length, n.activation.navigationType,\
                     location.hash].join(' '); };\
         n.back(); ''",
    );
    for _ in 0..4 {
        w.run_tasks();
        w.settle_frames();
    }
    assert_eq!(wait(&mut w, "result"), "one.html 2 traverse ");
}

#[test]
fn a_removed_frames_navigation_is_aborted() {
    let mut w = window_with_frame();
    let out = eval(
        &mut w,
        "var n = f.contentWindow.navigation, signal;\
         n.onnavigate = e => { signal = e.signal; e.intercept({ handler: () => new Promise(() => {}) }); };\
         n.onnavigateerror = e => log.push(e.error.name);\
         n.navigate('#x'); f.remove();\
         [log, signal.aborted, n.currentEntry, n.entries().length, n.canGoBack].join(' ')",
    );
    assert_eq!(out, "AbortError true  0 false");
}

#[test]
fn an_endless_navigate_listener_ends() {
    // Each navigation aborts the one before it, whose listener starts another.
    let mut w = window();
    let out = eval(
        &mut w,
        "var n = 0; navigation.onnavigate = () => { n++; history.replaceState(null, '', '#' + n); };\
         try { location.hash = 'x'; } catch (e) {}\
         navigation.onnavigate = null; navigation.onnavigateerror = () => { location.hash = 'e' + n++; };\
         navigation.addEventListener('navigate', e => e.preventDefault()); location.hash = 'y';\
         String(n > 1)",
    );
    assert_eq!(out, "true");
}

#[test]
fn a_pages_files_stay_closed_to_the_network() {
    let mut w = window();
    eval(
        &mut w,
        "var result; navigation.navigate('file:///etc/passwd').committed.catch(e => { result = e.name; });\
         location.href = 'file:///etc/passwd'; ''",
    );
    assert_eq!(wait(&mut w, "result"), "AbortError");
    assert!(w.host.pending_navigation.borrow().is_none());
}

#[test]
fn the_user_follows_links_through_the_page() {
    let mut w = window();
    eval(
        &mut w,
        "var log = []; navigation.onnavigate = e => { log.push([e.userInitiated, e.sourceElement.id,\
           e.destination.url.split('/').pop(), e.hashChange, e.formData && e.formData.get('q')].join());\
           if (e.destination.url.endsWith('app')) e.intercept(); }; ''",
    );
    let host = w.host.clone();
    let element = w.document().get_element_by_id("there");
    let mut follow = |url: &str, entries: Option<Vec<_>>| {
        let url = Url::parse("https://example.test/").unwrap().join(url).unwrap();
        let post = entries.is_some();
        w.user_navigates(&host, &host, &url, post, NavSource { element, entries })
    };
    assert_eq!(follow("next.html", None), UserNavigation::Continue);
    assert_eq!(follow("page.html#there", None), UserNavigation::Fragment);
    assert_eq!(follow("app", None), UserNavigation::Handled);
    let entries = vec![("q".to_string(), bb_dom::form_data::EntryValue::Text("x".into()))];
    assert_eq!(follow("search", Some(entries)), UserNavigation::Continue);
    assert_eq!(
        eval(&mut w, "log.join(' ') + ' ' + location.pathname"),
        "true,there,next.html,false, true,there,page.html#there,true, true,there,app,false, \
         true,there,search,false,x /app"
    );
}

#[test]
fn events_made_by_script_are_not_navigations() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var real; navigation.onnavigate = e => { real = e; e.preventDefault(); }; location.hash = 'x';\
         var made = new NavigateEvent('navigate', { destination: real.destination, signal: real.signal,\
           canIntercept: true });\
         [() => made.intercept(), () => new NavigateEvent('navigate'),\
          () => new NavigateEvent('navigate', { destination: {}, signal: real.signal }), () => new Navigation(),\
          () => real.intercept()]\
           .map(f => { try { f(); return 'ok'; } catch (e) { return e.name; } }).join(' ')",
    );
    assert_eq!(out, "SecurityError TypeError TypeError TypeError InvalidStateError");
}
