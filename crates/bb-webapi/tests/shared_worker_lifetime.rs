//! A shared worker made with `extendedLifetime` outlives its last window for a while; one
//! without it closes when its last window goes (HTML §10.2.3, §10.2.6.4).
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::worker::WorkerNet;
use bb_webapi::{Embedder, Window};

/// Serves a worker that counts its connections.
struct Scripts;
impl WorkerNet for Scripts {
    fn fetch(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        Ok(HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/javascript".into())],
            body: b"var n = 0; onconnect = function (e) { n++; e.ports[0].postMessage(n); };".to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

struct Page;
impl Embedder for Page {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no window scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn worker_net(&self) -> Option<Arc<dyn WorkerNet>> {
        Some(Arc::new(Scripts))
    }
}

/// A new window connects to `url` with `options`: the worker's connection count, or
/// "error" (with the window, so it stays connected while the caller wants).
fn connect(url: &str, options: &str) -> (Window, String) {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.vm.run_script(&format!(
        "var result; var worker = new SharedWorker('{url}', {options});\
         worker.port.onmessage = function (e) {{ result = String(e.data); }};\
         worker.onerror = function () {{ result = 'error'; }};"
    ))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        w.run_tasks();
        if let Ok(Value::String(s)) = w.vm.run_script("result") {
            let s = bb_js::vm::to_rust(&s);
            return (w, s);
        }
        assert!(Instant::now() < deadline, "no answer from {url}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_extended_lifetime_keeps_the_worker_for_the_next_window() {
    let (first, n) = connect("/extended.js", "{extendedLifetime: true}");
    assert_eq!(n, "1");
    drop(first);
    // Longer than a worker without the option takes to notice its last window is gone.
    std::thread::sleep(Duration::from_millis(1000));
    let (second, n) = connect("/extended.js", "{extendedLifetime: true}");
    assert_eq!(n, "2");
    // Another lifetime than the running worker's is an error, as another type would be.
    let (_, n) = connect("/extended.js", "{}");
    assert_eq!(n, "error");
    drop(second);

    let (first, n) = connect("/plain.js", "{}");
    assert_eq!(n, "1");
    drop(first);
    std::thread::sleep(Duration::from_millis(1000));
    let (_, n) = connect("/plain.js", "{}");
    assert_eq!(n, "1");
}
