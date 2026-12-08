//! CORS for fetch() and XHR (Fetch §3.2, §4.4, §4.7–§4.9): the CORS check, credentials,
//! preflights and their cache, redirects followed by the Fetch layer, and filtered responses.
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse, RedirectMode};
use bb_webapi::{Embedder, Window};

thread_local! {
    /// What the server saw: "METHOD URL origin=… acrm=… acrh=…".
    static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn header<'a>(req: &'a HttpRequest, name: &str) -> &'a str {
    req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v.as_str())
}

/// A server on other.test whose behaviour depends on the path.
fn serve(req: HttpRequest) -> HttpResponse {
    assert_eq!(req.redirect, RedirectMode::Manual, "the Fetch layer follows redirects itself");
    SEEN.with(|s| {
        s.borrow_mut().push(format!(
            "{} {} origin={} acrm={} acrh={}",
            req.method,
            req.url.href(),
            header(&req, "origin"),
            header(&req, "access-control-request-method"),
            header(&req, "access-control-request-headers")
        ))
    });
    let path = req.url.pathname();
    let mut headers: Vec<(String, String)> = vec![("content-type".into(), "text/plain".into())];
    let mut status = 200;
    let mut add = |k: &str, v: &str| headers.push((k.into(), v.into()));
    match path.as_str() {
        "/star" => {
            add("access-control-allow-origin", "*");
            add("x-secret", "hidden");
            add("x-shown", "shown");
            add("access-control-expose-headers", "x-shown");
        }
        "/creds" => {
            add("access-control-allow-origin", "https://page.test");
            add("access-control-allow-credentials", "true");
        }
        "/creds-star" => add("access-control-allow-origin", "*"),
        "/put" | "/put-cached" => {
            add("access-control-allow-origin", "https://page.test");
            if req.method == "OPTIONS" {
                add("access-control-allow-methods", "PUT");
                add("access-control-allow-headers", "x-custom");
                if path == "/put-cached" {
                    add("access-control-max-age", "600");
                }
            }
        }
        "/put-denied" => {
            add("access-control-allow-origin", "https://page.test");
            if req.method == "OPTIONS" {
                add("access-control-allow-methods", "GET");
            }
        }
        "/to-other" => {
            // A cors-tainted redirect must pass the CORS check too (Fetch §4.3 step 4.4).
            add("access-control-allow-origin", "*");
            status = 302;
            add("location", "https://other.test/star");
        }
        "/to-closed" => {
            // A cors-tainted redirect must pass the CORS check too (Fetch §4.3 step 4.4).
            add("access-control-allow-origin", "*");
            status = 302;
            add("location", "https://other.test/closed");
        }
        "/bare-redirect" => {
            status = 302;
            add("location", "https://other.test/star");
        }
        "/see-other" => {
            status = 303;
            add("location", "https://page.test/same");
        }
        _ => {}
    }
    HttpResponse {
        url: req.url,
        status,
        status_text: "OK".into(),
        headers,
        body: format!("body of {path}").into_bytes(),
        body_error: None,
        timing: None,
    }
}

struct Host;
impl Embedder for Host {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        Ok(serve(req))
    }
}

fn run(src: &str) -> (String, Vec<String>) {
    SEEN.with(|s| s.borrow_mut().clear());
    let mut w = Window::new(Url::parse("https://page.test/index.html").unwrap(), Rc::new(Host));
    w.load_html("<!doctype html><body>");
    if let Err(e) = w.vm.run_script(&format!("var result; {src}")) {
        panic!("{}", w.vm.describe(&e));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        w.run_tasks();
        match w.vm.run_script("result") {
            Ok(Value::Undefined) => {}
            Ok(Value::String(s)) => return (bb_js::vm::to_rust(&s), SEEN.with(|s| s.borrow().clone())),
            Ok(v) => panic!("result: {v:?}"),
            Err(e) => panic!("{}", w.vm.describe(&e)),
        }
        assert!(Instant::now() < deadline, "timed out");
    }
}

const NAME: &str =
    "function name(p) { return p.then(function(r) { return 'ok'; }, function(e) { return e.name; }); }";

#[test]
fn a_cross_origin_response_needs_the_server_s_permission_and_is_filtered() {
    let (out, seen) = run(&format!(
        "{NAME} (async function() {{
           var r = await fetch('https://other.test/star');
           var h = [r.type, r.headers.get('content-type'), r.headers.get('x-shown'), String(r.headers.get('x-secret')), await r.text()];
           h.push(await name(fetch('https://other.test/closed')));
           var opaque = await fetch('https://other.test/closed', {{ mode: 'no-cors' }});
           h.push(opaque.type + ' ' + opaque.status);
           h.push(await name(fetch('https://other.test/star', {{ mode: 'same-origin' }})));
           return h.join('|');
         }})().then(function(v) {{ result = v; }}, function(e) {{ result = 'failed: ' + e; }});"
    ));
    assert_eq!(out, "cors|text/plain|shown|null|body of /star|TypeError|opaque 0|TypeError");
    assert_eq!(seen[0], "GET https://other.test/star origin=https://page.test acrm= acrh=");
}

#[test]
fn credentials_need_an_exact_origin_and_allow_credentials() {
    let (out, _) = run(&format!(
        "{NAME} Promise.all([
           name(fetch('https://other.test/creds', {{ credentials: 'include' }})),
           name(fetch('https://other.test/creds-star', {{ credentials: 'include' }})),
           name(fetch('https://other.test/creds-star')),
         ]).then(function(v) {{ result = v.join('|'); }});"
    ));
    assert_eq!(out, "ok|TypeError|ok");
}

#[test]
fn requests_that_aren_t_simple_are_preflighted_and_cached() {
    let (out, seen) = run(&format!(
        "{NAME} (async function() {{
           var init = {{ method: 'PUT', headers: {{ 'x-custom': '1' }} }};
           var a = await name(fetch('https://other.test/put', init));
           var b = await name(fetch('https://other.test/put-denied', init));
           var c = await name(fetch('https://other.test/put-cached', init));
           var d = await name(fetch('https://other.test/put-cached', init));
           return [a, b, c, d].join('|');
         }})().then(function(v) {{ result = v; }});"
    ));
    assert_eq!(out, "ok|TypeError|ok|ok");
    assert_eq!(
        seen,
        vec![
            "OPTIONS https://other.test/put origin=https://page.test acrm=PUT acrh=x-custom",
            "PUT https://other.test/put origin=https://page.test acrm= acrh=",
            // Denied: the PUT itself is never sent.
            "OPTIONS https://other.test/put-denied origin=https://page.test acrm=PUT acrh=x-custom",
            "OPTIONS https://other.test/put-cached origin=https://page.test acrm=PUT acrh=x-custom",
            "PUT https://other.test/put-cached origin=https://page.test acrm= acrh=",
            // Access-Control-Max-Age: the second time needs no preflight.
            "PUT https://other.test/put-cached origin=https://page.test acrm= acrh=",
        ]
    );
}

#[test]
fn redirects_are_followed_and_checked_hop_by_hop() {
    let (out, seen) = run(&format!(
        "{NAME} (async function() {{
           var r = await fetch('https://other.test/to-other');
           var out = [r.url, r.redirected, r.type, await r.text()];
           out.push(await name(fetch('https://other.test/to-closed')));
           out.push(await name(fetch('https://other.test/to-other', {{ redirect: 'error' }})));
           var post = await fetch('/see-other', {{ method: 'POST', body: 'x' }});
           out.push(post.url + ' ' + post.redirected);
           return out.join('|');
         }})().then(function(v) {{ result = v; }}, function(e) {{ result = 'failed: ' + e; }});"
    ));
    assert_eq!(
        out,
        "https://other.test/star|true|cors|body of /star|TypeError|TypeError|https://page.test/same true"
    );
    // A 303 turns the POST into a GET; same-origin GETs carry no Origin header.
    assert!(
        seen.contains(&"POST https://page.test/see-other origin=https://page.test acrm= acrh=".to_string())
    );
    assert!(seen.contains(&"GET https://page.test/same origin= acrm= acrh=".to_string()));
}

#[test]
fn synchronous_xhr_follows_the_same_rules() {
    let (out, _) =
        run("var x = new XMLHttpRequest(); x.open('GET', 'https://other.test/star', false); x.send();\
         var shown = x.status + ' ' + x.getResponseHeader('x-shown') + ' ' + x.getResponseHeader('x-secret');\
         var y = new XMLHttpRequest(); y.open('GET', 'https://other.test/closed', false);\
         var denied; try { y.send(); denied = 'sent ' + y.status; } catch (e) { denied = e.name; }\
         result = shown + '|' + denied;");
    assert_eq!(out, "200 shown null|NetworkError");
}

#[test]
fn a_redirect_without_cors_permission_fails() {
    // The cross-origin 302 itself lacks Access-Control-Allow-Origin.
    let (out, seen) = run(&format!(
        "{NAME} name(fetch('https://other.test/bare-redirect')).then(function(v) {{ result = v; }});"
    ));
    assert_eq!(out, "TypeError");
    assert_eq!(seen.len(), 1, "the redirect isn't followed: {seen:?}");
}
