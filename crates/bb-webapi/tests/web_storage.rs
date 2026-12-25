//! Web storage (HTML §12.2): sessionStorage belongs to the top-level traversable, so it
//! lasts across a popup's navigations and starts as a copy of the opener's; `storage` events
//! go to the other windows that share an area. And declarative refresh (HTML §4.2.5.3) in
//! frames and popups, with `document.referrer`.
use std::cell::Cell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

struct Pages(Cell<f64>);

impl Embedder for Pages {
    fn now_ms(&self) -> f64 {
        self.0.get()
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let mut headers = vec![("content-type".to_string(), "text/html".to_string())];
        let body = match req.url.pathname().as_str() {
            "/first.html" => {
                "<script>opener.log.push('first ' + sessionStorage.a);\
                 sessionStorage.a = 'popup'; location.href = 'second.html';</script>"
            }
            "/second.html" => "<script>opener.log.push('second ' + sessionStorage.a);</script>",
            "/meta.html" => {
                "<meta http-equiv=refresh content='2; url=done.html?meta'>\
                 <meta http-equiv=refresh content='0; url=done.html?later'>"
            }
            "/header.html" => {
                headers.push(("Refresh".into(), "1;url=done.html?header".into()));
                "<meta http-equiv=refresh content='0; url=done.html?meta'>"
            }
            "/done.html" => "<script>parent.log.push(location.search + ' ' + document.referrer)</script>",
            _ => "",
        };
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers,
            body: body.as_bytes().to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

/// Run `src` in a page for `ms` milliseconds; what it logged, by each time given.
fn run(src: &str, ms: u32) -> String {
    let pages = Rc::new(Pages(Cell::new(1000.0)));
    let mut w = Window::new(Url::parse("https://example.test/page").unwrap(), pages.clone());
    w.load_html("<!doctype html><body>");
    w.run_script(&format!("var log = []; {src}"));
    for _ in 0..ms / 50 {
        w.run_tasks();
        pages.0.set(pages.0.get() + 50.0);
    }
    match w.vm.run_script("log.join('|')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn session_storage_lasts_across_a_popups_navigations() {
    let got = run(
        "sessionStorage.a = 'opener'; open('first.html'); sessionStorage.a = 'changed';\
         setTimeout(() => log.push('opener ' + sessionStorage.a), 500);",
        1000,
    );
    assert_eq!(got, "first opener|second popup|opener changed");
}

#[test]
fn storage_events_go_to_the_other_windows_of_the_area() {
    let got = run(
        "const f = document.createElement('iframe'); document.body.append(f);\
         const on = (name, w) => w.addEventListener('storage', e => log.push([name, e.key, e.oldValue,\
           e.newValue, e.url, e.storageArea === w.localStorage, e.storageArea === w.sessionStorage].join()));\
         on('page', window); on('frame', f.contentWindow);\
         localStorage.x = '1'; localStorage.x = '1'; localStorage.x = '2';\
         f.contentWindow.sessionStorage.setItem('y', 'z'); localStorage.removeItem('x');\
         localStorage.removeItem('x'); sessionStorage.clear(); sessionStorage.clear();",
        200,
    );
    let mut got: Vec<&str> = got.split('|').collect();
    got.sort();
    assert_eq!(
        got,
        [
            "frame,,,,https://example.test/page,false,true",
            "frame,x,,1,https://example.test/page,true,false",
            "frame,x,1,2,https://example.test/page,true,false",
            "frame,x,2,,https://example.test/page,true,false",
            "page,y,,z,about:blank,false,true",
        ]
    );
}

#[test]
fn a_frames_refresh_navigates_it_when_due() {
    // The first <meta> counts, and a Refresh header comes before any.
    let frame = "const f = document.createElement('iframe'); document.body.append(f);";
    let src = format!("{frame} f.src = 'meta.html'; setTimeout(() => log.push('1.5 s'), 1500);");
    assert_eq!(run(&src, 3000), "1.5 s|?meta https://example.test/meta.html");
    let src = format!("{frame} f.src = 'header.html';");
    assert_eq!(run(&src, 3000), "?header https://example.test/header.html");
    // Not once the frame is gone, or has gone elsewhere.
    let src = format!("{frame} f.src = 'meta.html'; setTimeout(() => f.remove(), 1000);");
    assert_eq!(run(&src, 3000), "");
    let src = format!("{frame} f.src = 'meta.html'; setTimeout(() => f.src = 'other.html', 1000);");
    assert_eq!(run(&src, 3000), "");
}

#[test]
fn quota_exceeded_error_is_an_interface() {
    let got = run(
        "try { localStorage.big = 'x'.repeat(6000000); } catch (e) {\
           log.push(e.constructor === QuotaExceededError, e instanceof DOMException, e.name, e.code,\
             e.quota, e.requested); }\
         const e = new QuotaExceededError('m', { quota: 1, requested: 2.5 });\
         log.push(e.message, e.quota, e.requested);\
         for (const o of [{ quota: -1 }, { quota: 2, requested: 1 }, { quota: NaN }])\
           try { new QuotaExceededError('', o); } catch (x) { log.push(x.name); }",
        50,
    );
    assert_eq!(got, "true|true|QuotaExceededError|22|||m|1|2.5|RangeError|RangeError|TypeError");
}
