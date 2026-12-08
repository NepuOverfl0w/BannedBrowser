//! EventSource (HTML §9.2) over a scripted streaming network: events arrive as the body
//! streams, the connection is re-established with `Last-Event-ID` after the body ends,
//! a wrong Content-Type or a CORS failure fails it, and close() stops it.
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse, StreamEvent};
use bb_webapi::worker::WorkerNet;
use bb_webapi::{Embedder, Window};

/// `/stream` sends two events in two pieces, then (when reconnected with a Last-Event-ID)
/// echoes it; `/html` answers text/html; `/other` is on another origin without CORS headers.
/// Records each request's path and Last-Event-ID.
struct Network {
    log: Arc<Mutex<Vec<String>>>,
}

impl WorkerNet for Network {
    fn fetch(&self, _: HttpRequest) -> Result<HttpResponse, String> {
        Err("not streamed".into())
    }
    fn fetch_streaming(
        &self,
        req: HttpRequest,
        cancel: Arc<AtomicBool>,
        mut sink: Box<dyn FnMut(StreamEvent<'_>) -> bool + Send>,
    ) -> Result<(), String> {
        let header = |name: &str| {
            req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
        };
        let last_id = header("last-event-id");
        self.log.lock().unwrap().push(format!(
            "{} {} {}",
            req.url.pathname(),
            last_id.clone().unwrap_or_default(),
            header("accept").unwrap_or_default()
        ));
        let ct = if req.url.pathname() == "/html" { "text/html" } else { "text/event-stream; charset=utf-8" };
        let head = HttpResponse {
            url: req.url.clone(),
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), ct.into())],
            body: Vec::new(),
            body_error: None,
            timing: None,
        };
        if !sink(StreamEvent::Head(Box::new(head))) {
            return Ok(());
        }
        let pieces: Vec<Vec<u8>> = match last_id {
            // The UTF-8 bytes of the ID, one char per byte.
            Some(id) => vec![format!("data: again {}\n\n", id.chars().count()).into_bytes()],
            None => vec![
                b"retry: 10\nid: \xE2\x80\xA6\ndata: one\n".to_vec(),
                b"\nevent: custom\ndata: two\n\n".to_vec(),
            ],
        };
        for p in pieces {
            if cancel.load(Ordering::SeqCst) || !sink(StreamEvent::Data(&p)) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

struct Page {
    log: Arc<Mutex<Vec<String>>>,
}

impl Embedder for Page {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn worker_net(&self) -> Option<Arc<dyn WorkerNet>> {
        Some(Arc::new(Network { log: self.log.clone() }))
    }
}

fn run(src: &str) -> (String, Vec<String>) {
    let net = Arc::new(Mutex::new(Vec::new()));
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page { log: net.clone() }));
    w.load_html("<!doctype html><body>");
    w.run_script(&format!("var log = [], done = false; {src}"));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        w.run_tasks();
        if matches!(w.vm.run_script("done"), Ok(Value::Bool(true))) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out: {:?}", w.vm.run_script("log.join('|')"));
        std::thread::sleep(Duration::from_millis(1));
    }
    let log = match w.vm.run_script("log.join('|')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    };
    let net = net.lock().unwrap().clone();
    (log, net)
}

#[test]
fn messages_reconnection_and_close() {
    let (log, net) = run("var es = new EventSource('/stream');\
         log.push(es.readyState + ' ' + es.url + ' ' + es.withCredentials);\
         es.onopen = () => log.push('open ' + es.readyState);\
         es.onerror = () => log.push('error ' + es.readyState);\
         es.onmessage = e => {\
           log.push(e.type + ' ' + e.data + ' ' + e.lastEventId + ' ' + e.origin + ' ' + e.isTrusted);\
           if (e.data.startsWith('again')) { es.close(); log.push('closed ' + es.readyState); done = true; }\
         };\
         es.addEventListener('custom', e => log.push(e.type + ' ' + e.data + ' ' + e.lastEventId));");
    assert_eq!(
        log,
        "0 https://example.test/stream false|open 1|message one \u{2026} https://example.test true|\
         custom two \u{2026}|error 0|open 1|message again 3 \u{2026} https://example.test true|closed 2"
    );
    assert_eq!(net, ["/stream  text/event-stream", "/stream \u{e2}\u{80}\u{a6} text/event-stream"]);
}

#[test]
fn wrong_types_and_cors_failures_fail_the_connection() {
    let (log, _) = run("var pending = 2;\
         for (let u of ['/html', 'https://other.test/x']) {\
           let es = new EventSource(u, {withCredentials: true});\
           es.onopen = () => log.push('open ' + u);\
           es.onerror = () => { log.push('error ' + u + ' ' + es.readyState + ' ' + es.withCredentials);\
                                if (--pending === 0) done = true; };\
         }\
         try { new EventSource('https://[bad'); } catch (e) { log.push(e.name); }");
    let mut got: Vec<&str> = log.split('|').collect();
    got.sort();
    assert_eq!(got, ["SyntaxError", "error /html 2 true", "error https://other.test/x 2 true"]);
}
