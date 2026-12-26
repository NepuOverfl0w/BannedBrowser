//! Sandboxing (HTML §7.1.5): iframe `sandbox`, Content-Security-Policy's `sandbox` directive,
//! and `document.domain` (HTML §7.1.1.1).
use std::cell::RefCell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{sandbox, Embedder, OpenDisposition, Window};

/// Serves small pages: /csp.html is sandboxed by its policy (without scripts), /file is a
/// download, and /empty has no content.
#[derive(Default)]
struct Pages {
    elsewhere: bool,
    fetched: RefCell<Vec<String>>,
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
        let path = req.url.pathname();
        self.fetched.borrow_mut().push(path.clone());
        let header = |k: &str, v: &str| (k.to_string(), v.to_string());
        let mut headers = vec![header("content-type", "text/html")];
        let mut status = 200;
        match path.as_str() {
            "/csp.html" => headers.push(header("Content-Security-Policy", "sandbox allow-same-origin")),
            "/file" => headers.push(header("Content-Disposition", "attachment; filename=x")),
            "/empty" => status = 204,
            _ => {}
        }
        Ok(HttpResponse {
            url: req.url,
            status,
            status_text: String::new(),
            headers,
            body: b"<!doctype html><body><script>document.title = 'ran'</script><noscript><p></p></noscript>"
                .to_vec(),
            body_error: None,
            timing: None,
        })
    }
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        let of = |u: &Url| u.hostname().ends_with("example.test");
        of(a) && of(b)
    }
    fn open_auxiliary(&self, _: &Url, _: bool) -> OpenDisposition {
        if self.elsewhere {
            OpenDisposition::Elsewhere
        } else {
            OpenDisposition::Window
        }
    }
}

fn window_with(pages: Rc<Pages>) -> Window {
    let mut w = Window::new(Url::parse("https://www.example.test/page.html").unwrap(), pages);
    w.load_html("<!doctype html><body>");
    eval(
        &mut w,
        "var got = []; onmessage = e => got.push(e.data);\
         function frame(sandbox, code) {\
           var f = document.createElement('iframe'); f.sandbox = sandbox;\
           f.srcdoc = '<body><script>var r = [], say = f => { try { r.push(f()) } catch (e) { r.push(e.name) } };' +\
             code + '; parent.postMessage(r.join(), \"*\")<\\/script>';\
           document.body.append(f); return f; } ''",
    );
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

fn settle(w: &mut Window) {
    for _ in 0..20 {
        w.run_tasks();
    }
}

/// What `code`'s say() calls answered in a frame with these `sandbox` tokens.
fn run(w: &mut Window, tokens: &str, code: &str) -> String {
    eval(w, &format!("got = []; frame({tokens:?}, {code:?}); ''"));
    settle(w);
    eval(w, "got.join('|')")
}

#[test]
fn a_sandboxed_origin_is_opaque_and_has_no_storage() {
    let mut w = window();
    let code = "say(() => origin); say(() => parent.document); say(() => localStorage);\
                say(() => sessionStorage); say(() => document.cookie); say(() => { document.cookie = 'a=1' });\
                say(() => navigator.serviceWorker); say(() => document.domain === '')";
    assert_eq!(
        run(&mut w, "allow-scripts", code),
        "null,SecurityError,SecurityError,SecurityError,SecurityError,SecurityError,SecurityError,true"
    );
    let code = "say(() => origin); say(() => parent.document.nodeName); say(() => typeof localStorage)";
    assert_eq!(
        run(&mut w, "allow-scripts allow-same-origin", code),
        "https://www.example.test,#document,object"
    );
    assert_eq!(eval(&mut w, "String(document.querySelector('iframe').contentDocument)"), "null");
}

#[test]
fn without_allow_scripts_nothing_of_the_frame_runs() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var clicks = 0, f = document.createElement('iframe'); f.sandbox = 'allow-same-origin';\
         f.srcdoc = '<body onclick=\"top.clicks += 10\"><script>top.clicks += 100<\\/script><noscript><p></p></noscript>';\
         document.body.append(f); ''",
    );
    assert_eq!(out, "");
    settle(&mut w);
    // The parent's listeners still run, and noscript's contents are parsed as elements.
    let out = eval(
        &mut w,
        "var d = f.contentDocument; d.body.addEventListener('click', () => clicks++); d.body.click();\
         f.contentWindow.setTimeout('top.clicks += 1000', 0);\
         [clicks, d.body.onclick, d.querySelector('noscript p') !== null].join()",
    );
    assert_eq!(out, "1,,true");
    settle(&mut w);
    assert_eq!(eval(&mut w, "String(clicks)"), "1");
}

#[test]
fn navigation_popups_and_dialogs() {
    let mut w = window();
    let code = "say(() => { top.location = '/x' }); say(() => { parent.location.replace('/x') });\
                say(() => String(open('/popup'))); say(() => String(confirm('?')))";
    assert_eq!(run(&mut w, "allow-scripts", code), "SecurityError,SecurityError,null,false");
    // A popup keeps the sandbox, unless it may escape.
    let code = "say(() => { var w = open(); return w.origin === origin && w !== null });\
                say(() => { try { open().document.domain = 'example.test' } catch (e) { return e.name } })";
    assert_eq!(run(&mut w, "allow-scripts allow-popups allow-same-origin", code), "true,SecurityError");
    // allow-top-navigation lets a frame's script navigate the page.
    assert!(w.host.pending_navigation.borrow().is_none());
    assert_eq!(run(&mut w, "allow-scripts allow-top-navigation", "say(() => { top.location = '/x' })"), "");
    let to = w.host.pending_navigation.borrow_mut().take();
    assert_eq!(to.map(|t| t.0).as_deref(), Some("https://www.example.test/x"));
}

#[test]
fn popups_shown_elsewhere_say_what_sandbox_they_get() {
    let pages = Rc::new(Pages { elsewhere: true, ..Default::default() });
    let mut w = window_with(pages);
    run(&mut w, "allow-scripts allow-popups", "open('https://a.test/')");
    run(&mut w, "allow-scripts allow-popups allow-popups-to-escape-sandbox", "open('https://b.test/')");
    let popups = w.host.pending_popups.borrow();
    assert_eq!(popups.len(), 2);
    assert_eq!(popups[0].1, sandbox::parse("allow-scripts allow-popups"));
    assert_eq!(popups[1].1, 0);
}

#[test]
fn forms_need_allow_forms() {
    let pages = Rc::new(Pages::default());
    let mut w = window_with(pages.clone());
    let code = "document.body.innerHTML = '<form action=/sent></form>';\
                document.forms[0].onsubmit = () => { r.push('submit') };\
                document.forms[0].requestSubmit(); document.forms[0].submit()";
    assert_eq!(run(&mut w, "allow-scripts", code), "");
    assert!(pages.fetched.borrow().is_empty());
    assert_eq!(run(&mut w, "allow-scripts allow-forms", code), "submit");
    assert_eq!(*pages.fetched.borrow(), ["/sent"]);
}

#[test]
fn a_policy_sandboxes_the_document() {
    let mut w = window();
    eval(
        &mut w,
        "var f = document.createElement('iframe'); f.src = '/csp.html'; document.body.append(f); ''",
    );
    settle(&mut w);
    let title = "f.contentDocument.title + f.contentDocument.querySelectorAll('noscript p').length";
    assert_eq!(eval(&mut w, title), "1", "its script didn't run");
    // The flags are the document's, not the frame's: the next one has none.
    eval(&mut w, "f.src = '/plain.html'; ''");
    settle(&mut w);
    assert_eq!(eval(&mut w, title), "ran0");
}

#[test]
fn flags_are_taken_when_the_navigation_is_asked_for() {
    let mut w = window();
    eval(&mut w, "var f = frame('allow-scripts', 'say(() => origin)'); f.removeAttribute('sandbox'); ''");
    settle(&mut w);
    assert_eq!(eval(&mut w, "got.join()"), "null");
}

#[test]
fn responses_that_make_no_document_leave_the_frame_alone() {
    let mut w = window();
    eval(
        &mut w,
        "var f = document.createElement('iframe'); f.src = '/plain.html'; document.body.append(f); ''",
    );
    settle(&mut w);
    eval(&mut w, "var before = f.contentWindow.document; ''");
    for path in ["/empty", "/file"] {
        eval(&mut w, &format!("f.contentWindow.location = '{path}'; ''"));
        settle(&mut w);
        assert_eq!(eval(&mut w, "String(f.contentDocument === before)"), "true", "{path}");
    }
}

#[test]
fn a_reload_shows_srcdoc_again() {
    let mut w = window();
    run(&mut w, "allow-scripts allow-same-origin", "say(() => location.href)");
    eval(&mut w, "document.querySelector('iframe').contentWindow.location.reload(); ''");
    settle(&mut w);
    assert_eq!(eval(&mut w, "got.join()"), "about:srcdoc,about:srcdoc");
    // Only the attribute makes such a document.
    eval(
        &mut w,
        "var g = document.createElement('iframe'); g.src = 'about:srcdoc'; document.body.append(g); ''",
    );
    settle(&mut w);
    assert_eq!(eval(&mut w, "String(g.contentDocument)"), "null");
}

#[test]
fn the_sandbox_attribute_is_a_token_list() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var f = document.createElement('iframe'), s = f.sandbox;\
         f.sandbox = 'allow-forms  allow-forms'; s.add('allow-scripts');\
         [s === f.sandbox, s instanceof DOMTokenList, f.getAttribute('sandbox'), s.supports('ALLOW-popups'),\
          s.supports('allow-magic')].join()",
    );
    assert_eq!(out, "true,true,allow-forms allow-scripts,true,false");
}

#[test]
fn document_domain_relaxes_the_origin_of_both_sides() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var r = [document.domain], set = v => { try { document.domain = v; r.push(document.domain) }\
           catch (e) { r.push(e.name) } };\
         set(''); set('test'); set('ample.test'); set('sub.www.example.test'); set('example.test/x');\
         set('EXAMPLE.test'); r.join()",
    );
    let refused = ["SecurityError"; 5].join(",");
    assert_eq!(out, format!("www.example.test,{refused},example.test"));
    // A same-origin frame that hasn't set it is out of reach now; one that has isn't.
    eval(
        &mut w,
        "var f = document.createElement('iframe'); f.src = '/plain.html'; document.body.append(f); ''",
    );
    settle(&mut w);
    assert_eq!(eval(&mut w, "String(f.contentDocument)"), "null");
    assert_eq!(
        run(&mut w, "allow-scripts allow-same-origin", "say(() => { document.domain = 'example.test' })"),
        "SecurityError"
    );
}
