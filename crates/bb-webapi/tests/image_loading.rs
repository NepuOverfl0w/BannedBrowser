//! The img element's image loading (HTML §4.8.4.3–§4.8.4.4): load and error events,
//! complete, natural size, decode(), the load event delay, and canvas use.
use std::rc::Rc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

/// A 3x2 opaque red PNG.
const RED_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 3, 0, 0, 0, 2, 8, 6, 0, 0, 0, 157,
    116, 102, 26, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 134, 25, 144, 57, 0,
    155, 126, 11, 245, 114, 176, 185, 60, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

/// Serves the red PNG at /red.png, bytes that aren't an image at /text.png, and 404s.
struct Host;
impl Embedder for Host {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let (status, body) = match request.url.pathname().as_str() {
            "/red.png" => (200, RED_PNG.to_vec()),
            "/text.png" => (200, b"not an image".to_vec()),
            _ => (404, Vec::new()),
        };
        Ok(HttpResponse {
            url: request.url,
            status,
            status_text: String::new(),
            headers: Vec::new(),
            body,
            body_error: None,
            timing: None,
        })
    }
}

fn window(html: &str) -> Window {
    let mut w = Window::new(Url::parse("https://example.test/page.html").unwrap(), Rc::new(Host));
    w.load_html(html);
    w
}

fn run(w: &mut Window, src: &str) -> String {
    if let Err(e) = w.vm.run_script(src) {
        panic!("{}", w.vm.describe(&e));
    }
    wait(w, "result")
}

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
fn an_image_loads_and_reports_its_state() {
    let mut w = window("<!doctype html><body>");
    let out = run(
        &mut w,
        "var result, log = [];\
         var img = new Image();\
         log.push(img.complete + ' ' + img.naturalWidth + ' ' + img.width);\
         img.onload = function() {\
           log.push('load ' + img.complete + ' ' + img.naturalWidth + 'x' + img.naturalHeight + ' ' +\
                    img.width + ' ' + img.currentSrc);\
           result = log.join('|');\
         };\
         img.onerror = function() { result = 'error'; };\
         img.src = 'red.png';\
         log.push(img.complete + ' ' + img.currentSrc);",
    );
    assert_eq!(
        out,
        "true 0 0|false https://example.test/red.png|load true 3x2 3 https://example.test/red.png"
    );
}

#[test]
fn missing_and_empty_sources_fire_error_and_no_source_fires_nothing() {
    let mut w = window("<!doctype html><body>");
    let out = run(
        &mut w,
        "var result, log = [];\
         var missing = new Image(); missing.onerror = function() { log.push('missing ' + missing.complete); };\
         missing.src = 'gone.png';\
         var junk = new Image(); junk.onerror = function() { log.push('junk'); };\
         junk.src = 'text.png';\
         var empty = new Image(); empty.onerror = function() { log.push('empty'); };\
         empty.src = '';\
         var none = new Image(); none.onerror = none.onload = function() { log.push('none'); };\
         none.setAttribute('alt', 'x');\
         setTimeout(function() { result = log.sort().join('|') + ' ' + none.complete; }, 0);",
    );
    assert_eq!(out, "empty|junk|missing true true");
}

#[test]
fn decode_resolves_once_loaded_and_rejects_when_broken() {
    let mut w = window("<!doctype html><body>");
    let out = run(
        &mut w,
        "var result;\
         var ok = new Image(); ok.src = 'red.png';\
         var bad = new Image(); bad.src = 'gone.png';\
         Promise.all([\
           ok.decode().then(function() { return 'decoded ' + ok.naturalWidth; }),\
           bad.decode().then(function() { return 'decoded'; }, function(e) { return e.name; }),\
         ]).then(function(r) { result = r.join('|'); });",
    );
    assert_eq!(out, "decoded 3|EncodingError");
}

#[test]
fn the_window_load_event_waits_for_parsed_images() {
    let mut w = window(
        "<!doctype html><img id=i src=red.png>\
         <script>var result; onload = function() {\
           var i = document.getElementById('i'); result = i.complete + ' ' + i.naturalWidth; };</script>",
    );
    w.fire_load();
    assert_eq!(wait(&mut w, "result"), "true 3");
}

#[test]
fn a_new_source_supersedes_the_previous_load() {
    let mut w = window("<!doctype html><body>");
    let out = run(
        &mut w,
        "var result, loads = 0, errors = 0;\
         var img = new Image();\
         img.onload = function() { loads++; };\
         img.onerror = function() { errors++; };\
         img.src = 'gone.png';\
         img.src = 'red.png';\
         setTimeout(function() { result = loads + ' ' + errors + ' ' + img.naturalWidth; }, 0);",
    );
    assert_eq!(out, "1 0 3");
}

#[test]
fn a_canvas_draws_an_image_only_once_it_is_loaded() {
    let mut w = window("<!doctype html><body>");
    let out = run(
        &mut w,
        "var result;\
         var c = document.createElement('canvas'); c.width = 4; c.height = 4;\
         var ctx = c.getContext('2d');\
         var img = new Image(); img.src = 'red.png';\
         ctx.drawImage(img, 0, 0);\
         var before = ctx.getImageData(0, 0, 1, 1).data[0];\
         img.onload = function() {\
           ctx.drawImage(img, 0, 0);\
           result = before + ' ' + Array.from(ctx.getImageData(0, 0, 1, 1).data).join(',');\
         };",
    );
    assert_eq!(out, "0 255,0,0,255");
}

#[test]
fn an_emptied_source_draws_nothing_at_once_and_is_broken_after_its_task() {
    let mut w = window("<!doctype html><body>");
    let out = run(
        &mut w,
        "var result;\
         var c = document.createElement('canvas'); c.width = 4; c.height = 4;\
         var ctx = c.getContext('2d');\
         var img = new Image();\
         img.onload = function() {\
           img.onload = null;\
           img.onerror = function() {\
             var later;\
             try { ctx.drawImage(img, 0, 0); later = 'drawn'; } catch (e) { later = e.name; }\
             result = at_once + ' ' + later + ' ' + img.complete;\
           };\
           img.src = '';\
           var at_once;\
           try { ctx.drawImage(img, 0, 0); at_once = ctx.getImageData(0, 0, 1, 1).data[0]; }\
           catch (e) { at_once = e.name; }\
         };\
         img.src = 'red.png';",
    );
    assert_eq!(out, "0 InvalidStateError true");
}
