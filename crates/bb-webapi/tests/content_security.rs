//! Content Security Policy (CSP Level 3) in a window: what its policies refuse doesn't run, style,
//! load or navigate, and each violation is an event and a report.
use std::cell::RefCell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{integrity_policy, Embedder, Window};

/// Answers everything with a small text (`/x.js` with a script, frames with a page) and keeps the
/// requests: "METHOD path body".
#[derive(Default)]
struct Net {
    requests: RefCell<Vec<String>>,
}

impl Embedder for Net {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("scripts are fetched with fetch_sync".into())
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let body = String::from_utf8_lossy(&req.body.clone().unwrap_or_default()).into_owned();
        self.requests.borrow_mut().push(format!("{} {} {body}", req.method, req.url.href()));
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: String::new(),
            headers: vec![
                ("Content-Type".to_string(), "text/html".to_string()),
                ("Access-Control-Allow-Origin".to_string(), "*".to_string()),
            ],
            body: b"<!doctype html><title>here</title>".to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

/// A window at https://a.test/page whose response had the headers `policies`, with `html`.
fn window(policies: &[(&str, &str)], html: &str) -> (Window, Rc<Net>) {
    let net = Rc::new(Net::default());
    let mut w = Window::new(Url::parse("https://a.test/page").unwrap(), net.clone());
    let headers: Vec<_> = policies.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    integrity_policy::declare(&w.host, &headers);
    w.load_html(&format!(
        "<!doctype html><script nonce=test>var ran = [], seen = [];\
         document.addEventListener('securitypolicyviolation', e => seen.push(\
         [e.effectiveDirective, e.blockedURI, e.disposition, e.sample].join(' ').trim()));</script>{html}"
    ));
    settle(&mut w);
    (w, net)
}

fn settle(w: &mut Window) {
    for _ in 0..20 {
        w.run_tasks();
    }
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

const CSP: &str = "Content-Security-Policy";

#[test]
fn inline_code_needs_a_nonce_or_a_hash() {
    // (The digest of "ran.push('hash')", by Python's hashlib.)
    let policy = "script-src 'nonce-test' 'sha256-lgdR4sEBnD7ZkQoMPAzp8tJ1c+Doj8U0FeymphFBRXU=' 'report-sample'; style-src 'none'";
    let (mut w, _) = window(
        &[(CSP, policy)],
        "<script>ran.push('bare')</script><script nonce=test>ran.push('nonce')</script>\
         <script>ran.push('hash')</script><body onclick=\"ran.push('handler')\"><p id=p style='color: red'>x</p>\
         <style>p { top: 1px }</style><a id=a href=\"javascript:ran.push('url')\">x</a>\
         <script nonce=test>document.body.click(); a.click();\
         try { eval('ran.push(1)') } catch (e) { ran.push(e.name) }\
         try { new Function('ran.push(2)') } catch (e) { ran.push(e.name) }\
         ran.push(setTimeout('ran.push(3)', 0)); p.setAttribute('style', 'left: 1px'); p.style.top = '3px'</script>",
    );
    assert_eq!(eval(&mut w, "ran.join()"), "nonce,hash,EvalError,EvalError,0");
    let seen = eval(&mut w, "seen.join('|')");
    for violation in [
        "script-src-elem inline enforce ran.push('bare')",
        "script-src-attr inline enforce ran.push('handler')",
        "script-src-elem inline enforce javascript:ran.push('url')",
        "script-src eval enforce ran.push(1)",
        "style-src-elem inline enforce",
        "style-src-attr inline enforce",
    ] {
        assert!(seen.split('|').any(|s| s == violation), "{violation} in {seen}");
    }
    assert_eq!(eval(&mut w, "p.style.top"), "3px", "script may style elements one property at a time");
}

#[test]
fn requests_go_where_the_policy_lets_them() {
    let policy = "connect-src 'self' https://b.test/api/; frame-src 'none'; form-action 'none'; \
                  object-src 'none'; report-uri /reports";
    let (mut w, net) = window(&[(CSP, policy)], "<body>");
    eval(
        &mut w,
        "var get = u => fetch(u).then(r => ran.push(u + ' ' + r.status), e => ran.push(u + ' ' + e.name));\
         get('/own'); get('https://b.test/api/x'); get('https://b.test/other'); get('https://c.test/');\
         var x = new XMLHttpRequest; x.open('GET', 'https://c.test/xhr'); x.onerror = () => ran.push('xhr');\
         x.send(); new EventSource('https://c.test/events').onerror = () => ran.push('events');\
         document.body.innerHTML = '<iframe src=https://c.test/frame></iframe><form action=/post></form>';\
         document.forms[0].submit(); ''",
    );
    settle(&mut w);
    assert_eq!(
        eval(&mut w, "ran.sort().join('|')"),
        "/own 200|events|https://b.test/api/x 200|https://b.test/other TypeError|https://c.test/ TypeError|xhr"
    );
    let seen = eval(&mut w, "seen.sort().join('|')");
    assert_eq!(
        seen,
        "connect-src https://b.test/other enforce|connect-src https://c.test/ enforce|\
         connect-src https://c.test/events enforce|connect-src https://c.test/xhr enforce|\
         form-action https://a.test/post? enforce|frame-src https://c.test enforce"
    );
    let requests = net.requests.borrow();
    let (reports, others): (Vec<&String>, Vec<&String>) =
        requests.iter().partition(|r| r.starts_with("POST https://a.test/reports "));
    assert_eq!(others, ["GET https://a.test/own ", "GET https://b.test/api/x "]);
    assert_eq!(reports.len(), 6, "{reports:#?}");
    assert!(reports.iter().any(|r| r.contains("\"blocked-uri\":\"https://c.test/xhr\"")), "{reports:#?}");
}

#[test]
fn a_report_only_policy_only_reports() {
    let (mut w, _) = window(
        &[("Content-Security-Policy-Report-Only", "script-src 'nonce-test'; connect-src 'none'")],
        "<script>ran.push('bare')</script><script nonce=test>ran.push(eval('1'));\
         fetch('/own').then(() => ran.push('fetched'))</script>",
    );
    assert_eq!(eval(&mut w, "ran.join()"), "bare,1,fetched");
    assert_eq!(
        eval(&mut w, "seen.join('|')"),
        "script-src-elem inline report|script-src eval report|connect-src https://a.test/own report"
    );
}

#[test]
fn a_meta_element_adds_a_policy_and_frames_inherit_it() {
    let (mut w, _) = window(
        &[],
        "<script>ran.push('before')</script>\
         <meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-test'; frame-ancestors 'none'\">\
         <script>ran.push('after')</script>\
         <body><iframe srcdoc='<script>top.ran.push(1)</script><script nonce=test>top.ran.push(2)</script>'>\
         </iframe><meta http-equiv=Content-Security-Policy content=\"script-src 'none'\">\
         <script nonce=test>ran.push('late')</script>",
    );
    assert_eq!(eval(&mut w, "ran.sort().join()"), "2,before,late", "a meta in the body is no policy");
    // The nonce of a script can't be read out of markup, but only by script.
    let (mut w, _) = window(&[(CSP, "script-src 'nonce-test'")], "");
    let script = "document.querySelector('script')";
    assert_eq!(eval(&mut w, &format!("{script}.getAttribute('nonce') + {script}.nonce")), "test");
}

#[test]
fn strict_dynamic_trusts_what_trusted_scripts_add() {
    let (mut w, _) = window(
        &[(CSP, "script-src 'nonce-test' 'strict-dynamic' https:")],
        "<template id=t><script>ran.push('template')</script></template><script id=empty></script>\
         <script>ran.push('parsed')</script><script nonce=test>\
         var s = document.createElement('script'); s.textContent = 'ran.push(\"made\")'; document.head.append(s);\
         document.head.append(t.content); empty.textContent = 'ran.push(\"filled\")';\
         document.head.innerHTML += '<script>ran.push(\"markup\")<\\/script>'</script>",
    );
    assert_eq!(eval(&mut w, "ran.join()"), "made,template,filled");
}
