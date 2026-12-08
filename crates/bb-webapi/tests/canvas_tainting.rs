//! CORS-mode image requests (the crossorigin attribute, HTML §2.5.4) and canvas
//! origin-clean flags (HTML §4.12.5.1.15, §4.12.5.1.16, §8.10).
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

/// Serves the red PNG on every host: `/red.png` without CORS headers, `/cors.png` allowing
/// https://example.test (with credentials).
struct Host;
impl Embedder for Host {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let headers = match request.url.pathname().as_str() {
            "/cors.png" => vec![
                ("access-control-allow-origin".into(), "https://example.test".into()),
                ("access-control-allow-credentials".into(), "true".into()),
            ],
            _ => Vec::new(),
        };
        Ok(HttpResponse {
            url: request.url,
            status: 200,
            status_text: String::new(),
            headers,
            body: RED_PNG.to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

fn run(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/page.html").unwrap(), Rc::new(Host));
    w.load_html("<!doctype html><body>");
    if let Err(e) = w.vm.run_script(src) {
        panic!("{}", w.vm.describe(&e));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        w.vm.run_jobs();
        w.run_tasks();
        match w.vm.run_script("result") {
            Ok(Value::Undefined) => {}
            Ok(Value::String(s)) => return bb_js::vm::to_rust(&s),
            Ok(v) => panic!("{v:?}"),
            Err(e) => panic!("{}", w.vm.describe(&e)),
        }
        assert!(Instant::now() < deadline, "timed out");
    }
}

const PRELUDE: &str = "var result;\
    function load(url, cors) {\
      return new Promise(res => {\
        var img = new Image();\
        if (cors !== undefined) img.crossOrigin = cors;\
        img.onload = () => res(img); img.onerror = () => res(null);\
        img.src = url;\
      });\
    }\
    function canvas() { var c = document.createElement('canvas'); c.width = c.height = 4; return c; }\
    function read(ctx) { try { ctx.getImageData(0, 0, 1, 1); return 'clean'; } catch (e) { return e.name; } }\
    function attempt(f) { try { f(); return 'ok'; } catch (e) { return e.name; } }";

#[test]
fn cross_origin_images_taint_canvases_unless_cors_allows_them() {
    let got = run(&format!(
        "{PRELUDE} (async () => {{\
           var r = [];\
           for (var [url, cors] of [['/red.png'], ['https://other.test/red.png'],\
                                    ['https://other.test/red.png', 'anonymous'],\
                                    ['https://other.test/cors.png', 'anonymous'],\
                                    ['https://other.test/cors.png', 'use-credentials'],\
                                    ['data:image/png;base64,' + btoa(String.fromCharCode(...[{png}]))]]) {{\
             var img = await load(url, cors);\
             if (!img) {{ r.push('error'); continue; }}\
             var c = canvas(), ctx = c.getContext('2d');\
             ctx.drawImage(img, 0, 0);\
             r.push(read(ctx));\
           }}\
           var tainted = await load('https://other.test/red.png');\
           var c = canvas(), ctx = c.getContext('2d');\
           ctx.drawImage(tainted, 0, 0);\
           r.push(attempt(() => c.toDataURL()), attempt(() => c.toBlob(() => {{}})));\
           var copy = canvas(), copyCtx = copy.getContext('2d');\
           copyCtx.drawImage(c, 0, 0); r.push(read(copyCtx));\
           result = r.join('|');\
         }})().catch(e => {{ result = 'error ' + e; }});",
        png = RED_PNG.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",")
    ));
    assert_eq!(got, "clean|SecurityError|error|clean|clean|clean|SecurityError|SecurityError|SecurityError");
}

#[test]
fn patterns_bitmaps_and_offscreen_canvases_carry_the_flag() {
    let got = run(&format!(
        "{PRELUDE} (async () => {{\
           var r = [];\
           var img = await load('https://other.test/red.png');\
           var ctx = canvas().getContext('2d');\
           var pattern = ctx.createPattern(img, 'repeat');\
           r.push(read(ctx));\
           ctx.fillStyle = pattern; r.push(read(ctx));\
           var bitmap = await createImageBitmap(img);\
           var bctx = canvas().getContext('2d'); bctx.drawImage(bitmap, 0, 0); r.push(read(bctx));\
           r.push(attempt(() => structuredClone(bitmap)));\
           var clean = await createImageBitmap(await load('/red.png'));\
           r.push(attempt(() => structuredClone(clean)));\
           var off = new OffscreenCanvas(4, 4), octx = off.getContext('2d');\
           octx.drawImage(img, 0, 0); r.push(read(octx));\
           try {{ await off.convertToBlob(); r.push('blob'); }} catch (e) {{ r.push(e.name); }}\
           var moved = off.transferToImageBitmap();\
           var mctx = canvas().getContext('2d'); mctx.drawImage(moved, 0, 0); r.push(read(mctx));\
           var rc = canvas(), renderer = rc.getContext('bitmaprenderer');\
           renderer.transferFromImageBitmap(await createImageBitmap(img));\
           r.push(attempt(() => rc.toDataURL()));\
           renderer.transferFromImageBitmap(null); r.push(attempt(() => rc.toDataURL()));\
           result = r.join('|');\
         }})().catch(e => {{ result = 'error ' + e; }});"
    ));
    assert_eq!(
        got,
        "clean|SecurityError|SecurityError|DataCloneError|ok|SecurityError|SecurityError|SecurityError|SecurityError|ok"
    );
}
