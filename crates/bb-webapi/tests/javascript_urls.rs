//! `javascript:` URLs (HTML §7.4.2.3.2) in frames, opened windows and the page itself.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, OpenDisposition, Window};

/// Every URL is a small page; windows open in the same VM, or `elsewhere`.
#[derive(Default)]
struct Pages {
    elsewhere: bool,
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
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: String::new(),
            headers: vec![("content-type".into(), "text/html".into())],
            body: b"<!doctype html><body>page".to_vec(),
            body_error: None,
            timing: None,
        })
    }
    fn open_auxiliary(&self, _: &Url, _: bool) -> OpenDisposition {
        if self.elsewhere {
            OpenDisposition::Elsewhere
        } else {
            OpenDisposition::Window
        }
    }
}

fn window_with(pages: Pages) -> Window {
    let mut w = Window::new(Url::parse("https://www.example.test/page.html").unwrap(), Rc::new(pages));
    w.load_html("<!doctype html><body>");
    eval(
        &mut w,
        "var log = [];\
         function frame(src) {\
           var f = document.createElement('iframe'); f.onload = () => log.push('load'); f.src = src;\
           document.body.append(f); return f; } ''",
    );
    w
}

fn window() -> Window {
    window_with(Pages::default())
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

/// Run `src`, then the tasks it queues, then `result`.
fn after(w: &mut Window, src: &str, result: &str) -> String {
    eval(w, src);
    for _ in 0..20 {
        w.run_tasks();
    }
    eval(w, result)
}

#[test]
fn a_frames_src_runs_in_a_task_in_the_frame() {
    let mut w = window();
    // Not at once, in the frame's window, percent-decoded, with one load event for the frame.
    let src = "var f = frame('javascript:void(parent.log.push(this === parent[0], \"%C3%A9%20#?x\"))');\
               log.push('sync')";
    assert_eq!(after(&mut w, src, "log.join()"), "sync,true,é #?x,load");
    assert_eq!(eval(&mut w, "f.contentWindow.location.href"), "about:blank");
    // Later ones have no load event, and leave the document as it is.
    let src = "log = []; var d = f.contentDocument; f.src = 'javascript:void parent.log.push(1)'";
    assert_eq!(after(&mut w, src, "log.join() + (d === f.contentDocument)"), "1true");
}

#[test]
fn a_string_becomes_the_document() {
    let mut w = window();
    let src = "var f = frame('/a.html')";
    assert_eq!(after(&mut w, src, "log.join()"), "load");
    let src = "var n = history.length, old = f.contentDocument; old.domain;\
               f.contentWindow.location = 'javascript:\"<title>T</title><p>\" + document.URL'";
    let out = "[log, f.contentDocument.title, f.contentDocument.querySelector('p').textContent,\
                f.contentDocument.URL, f.contentDocument.contentType, f.contentDocument === old,\
                history.length - n].join()";
    let url = "https://www.example.test/a.html";
    assert_eq!(after(&mut w, src, out), format!("load,load,T,{url},{url},text/html,false,0"));
    // Anything else doesn't, and an error is the frame's to report.
    let src = "var d = f.contentDocument; f.contentWindow.onerror = m => { log = [m] };\
               f.src = 'javascript:42'; f.src = 'javascript:throw 1'";
    assert_eq!(after(&mut w, src, "log.length + '' + (d === f.contentDocument)"), "1true");
}

#[test]
fn a_navigation_the_script_starts_wins() {
    let mut w = window();
    let src = "var f = frame('javascript:location = \"/b.html\"; \"string\"')";
    let out = "f.contentWindow.location.pathname + f.contentDocument.body.textContent + log";
    assert_eq!(after(&mut w, src, out), "/b.htmlpageload");
    // And a script that removes its frame ends there.
    let src = "log = []; var f = frame('javascript:frameElement.remove(); \"string\"')";
    assert_eq!(after(&mut w, src, "log.length + '' + f.contentWindow"), "0null");
}

#[test]
fn another_origin_or_a_scriptless_sandbox_is_not_reached() {
    let mut w = window();
    let src = "var f = frame('https://other.test/');";
    assert_eq!(after(&mut w, src, "log.join()"), "load");
    let src = "f.src = 'javascript:void parent.postMessage(1)'; onmessage = () => log.push('ran')";
    assert_eq!(after(&mut w, src, "log.join()"), "load");
    let src = "log = []; var g = document.createElement('iframe'); g.sandbox = 'allow-same-origin';\
               g.src = 'javascript:void parent.log.push(1)'; document.body.append(g)";
    assert_eq!(after(&mut w, src, "log.join()"), "");
}

#[test]
fn opened_windows_links_and_forms_run_them() {
    let mut w = window();
    let src = "var p = open('javascript:\"<p>\" + (opener.log.push(1), 2)', 'p')";
    assert_eq!(after(&mut w, src, "log + p.document.querySelector('p').textContent"), "12");
    let src = "log = []; document.body.insertAdjacentHTML('beforeend',\
                 '<a target=p href=\"javascript:void opener.log.push(name)\"></a>\
                  <form action=\"javascript:void log.push(document.forms.length)\"><input name=a></form>');\
               document.querySelector('a').click(); document.forms[0].submit()";
    assert_eq!(after(&mut w, src, "log.sort().join()"), "1,p");
}

#[test]
fn the_page_itself_hands_its_document_to_the_embedder() {
    let mut w = window();
    assert_eq!(after(&mut w, "location = 'javascript:void log.push(1)'", "log.join()"), "1");
    assert!(w.host.pending_document.borrow().is_none());
    assert_eq!(after(&mut w, "location.href = 'javascript:\"<p>new\"'", "log.join()"), "1");
    assert_eq!(w.host.pending_document.borrow_mut().take().as_deref(), Some("<p>new"));
    assert!(w.host.pending_navigation.borrow().is_none(), "nothing is loaded");
    // Going elsewhere wins.
    after(&mut w, "location.href = 'javascript:location = \"/b.html\"; \"<p>new\"'", "''");
    assert!(w.host.pending_document.borrow().is_none());
    assert!(w.host.pending_navigation.borrow().is_some());
}

#[test]
fn windows_outside_the_page_run_nothing() {
    let mut w = window_with(Pages { elsewhere: true });
    assert_eq!(
        after(&mut w, "var p = open('javascript:opener.log.push(1)')", "log.length + '' + p"),
        "0null"
    );
    assert!(w.host.pending_popups.borrow().is_empty());
}

#[test]
fn a_scriptless_document_cannot_have_a_popup_run_them() {
    let mut w = window();
    let src = "var f = document.createElement('iframe');\
               f.sandbox = 'allow-same-origin allow-popups allow-popups-to-escape-sandbox';\
               f.srcdoc = '<a target=_blank rel=opener href=\"javascript:void opener.parent.log.push(1)\">x</a>';\
               document.body.append(f)";
    assert_eq!(after(&mut w, src, "log.join()"), "");
    assert_eq!(after(&mut w, "f.contentDocument.links[0].click()", "log.join()"), "");
    let src = "f.sandbox = 'allow-scripts ' + f.sandbox; f.srcdoc += ' '";
    after(&mut w, src, "''");
    assert_eq!(after(&mut w, "f.contentDocument.links[0].click()", "log.join()"), "1");
}
