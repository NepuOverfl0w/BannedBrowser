//! Requests execute outside the worker VM and can outlive close()/owner teardown.
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::worker::WorkerNet;
use bb_webapi::{Embedder, Window};

struct Network {
    received: mpsc::Sender<HttpRequest>,
    release: Mutex<mpsc::Receiver<()>>,
    completed: mpsc::Sender<()>,
}
impl WorkerNet for Network {
    fn fetch(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let body = if request.url.pathname() == "/beacon" {
            self.received.send(request.clone()).unwrap();
            self.release.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
            self.completed.send(()).unwrap();
            vec![]
        } else {
            let send = "fetch('/beacon',{method:'POST',body:'payload',keepalive:true});";
            if request.url.pathname() == "/shared.js" {
                format!("onconnect=function(event){{{send}event.ports[0].postMessage('started');close()}}")
                    .into_bytes()
            } else {
                format!("{send}postMessage('started');close()").into_bytes()
            }
        };
        Ok(HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/javascript".into())],
            body,
            body_error: None,
            timing: None,
        })
    }
}
struct Host(Arc<Network>);
impl Embedder for Host {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no window scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn worker_net(&self) -> Option<Arc<dyn WorkerNet>> {
        Some(self.0.clone())
    }
}

#[test]
fn dedicated_and_shared_worker_keepalive_transports_survive_close_and_window_drop() {
    for shared in [false, true] {
        let (received_tx, received_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (completed_tx, completed_rx) = mpsc::channel();
        let network = Arc::new(Network {
            received: received_tx,
            release: Mutex::new(release_rx),
            completed: completed_tx,
        });
        let mut window =
            Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Host(network.clone())));
        let source = if shared {
            "var result;var worker=new SharedWorker('/shared.js');worker.port.onmessage=function(event){result=event.data};"
        } else {
            "var result;var worker=new Worker('/dedicated.js');worker.onmessage=function(event){result=event.data};"
        };
        window.vm.run_script(source).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            window.run_tasks();
            if matches!(window.vm.run_script("result==='started'"), Ok(Value::Bool(true)))
                && !window.has_live_workers()
            {
                break;
            }
            assert!(Instant::now() < deadline, "worker did not close while its request was blocked");
            std::thread::sleep(Duration::from_millis(2));
        }
        let request = received_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(request.keepalive);
        assert_eq!(request.body.as_deref(), Some(&b"payload"[..]));
        assert!(request.headers.iter().any(|(name, value)| name == "accept" && value == "*/*"));
        let weak = Arc::downgrade(&network);
        drop(window);
        drop(network);
        assert!(weak.upgrade().is_some(), "the request must own its network client");
        release_tx.send(()).unwrap();
        completed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}
