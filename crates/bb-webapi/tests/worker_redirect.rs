//! HTML "run a worker": a worker global scope's URL is its script response's URL, so
//! `location` and relative URLs (importScripts) follow a same-origin redirect.
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::worker::WorkerNet;
use bb_webapi::{Embedder, Window};

/// `/a/start.js` redirects to `/b/worker.js` (the transport follows Follow-mode requests,
/// as `Embedder::fetch_sync` promises); `/b/helper.js` sets `self.helper`.
struct Network;
impl WorkerNet for Network {
    fn fetch(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let path = request.url.pathname();
        let (url, body) = match path.as_str() {
            "/a/start.js" => (
                request.url.join("/b/worker.js").unwrap(),
                "importScripts('helper.js');\
                 postMessage([location.pathname, location.hash, self.helper].join(' '));",
            ),
            "/b/helper.js" => (request.url.clone(), "self.helper = 'helper from b';"),
            _ => (request.url.clone(), "throw new Error('wrong script');"),
        };
        Ok(HttpResponse {
            url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/javascript".into())],
            body: body.as_bytes().to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

struct Host;
impl Embedder for Host {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("window scripts are not loaded".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn worker_net(&self) -> Option<Arc<dyn WorkerNet>> {
        Some(Arc::new(Network))
    }
}

#[test]
fn a_redirected_worker_takes_its_response_url() {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Host));
    w.vm.run_script(
        "var result; var worker = new Worker('/a/start.js#frag');\
         worker.onmessage = function(e) { result = e.data; };\
         worker.onerror = function() { result = 'error'; };",
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        w.run_tasks();
        if let Ok(Value::String(s)) = w.vm.run_script("result") {
            assert_eq!(bb_js::vm::to_rust(&s), "/b/worker.js #frag helper from b");
            return;
        }
        assert!(Instant::now() < deadline, "the worker didn't answer");
        std::thread::sleep(Duration::from_millis(1));
    }
}
