//! The WebSocket interface (WebSockets Standard) over a scripted connection: constructor
//! checks, the event order of open, message, close and error, binaryType, bufferedAmount,
//! close() before and after the connection is established, and CloseEvent.
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::websocket::{Command, Connection, ConnectionEvent, Established, Request};
use bb_webapi::worker::WorkerNet;
use bb_webapi::{Embedder, Window};

/// Connects `/echo` (echoes messages; on a close command, answers with the same code and
/// reason) and `/bye` (the server closes with 4000 "bye" at once); refuses the rest.
/// Records each request's URL, protocols and origin, and the commands it got.
#[derive(Default)]
struct Network {
    log: Arc<Mutex<Vec<String>>>,
}

struct Scripted {
    path: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl Connection for Scripted {
    fn run(
        self: Box<Self>,
        next: &mut dyn FnMut() -> Result<Option<Command>, ()>,
        emit: &mut dyn FnMut(ConnectionEvent),
    ) {
        if self.path == "/bye" {
            emit(ConnectionEvent::ClosingStarted);
            emit(ConnectionEvent::Closed { clean: true, code: 4000, reason: b"bye".to_vec(), failed: false });
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match next() {
                Ok(Some(Command::Text(s))) => {
                    self.log.lock().unwrap().push(format!("text {s}"));
                    emit(ConnectionEvent::Sent(s.len()));
                    emit(ConnectionEvent::Message { text: true, data: s.into_bytes() });
                }
                Ok(Some(Command::Binary(b))) => {
                    self.log.lock().unwrap().push(format!("binary {b:?}"));
                    emit(ConnectionEvent::Sent(b.len()));
                    emit(ConnectionEvent::Message { text: false, data: b });
                }
                Ok(Some(Command::Close(code, reason))) => {
                    self.log
                        .lock()
                        .unwrap()
                        .push(format!("close {code:?} {}", String::from_utf8_lossy(&reason)));
                    emit(ConnectionEvent::Closed {
                        clean: true,
                        code: code.unwrap_or(1005),
                        reason,
                        failed: false,
                    });
                    return;
                }
                Ok(Some(Command::Fail)) | Err(()) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }
}

impl WorkerNet for Network {
    fn fetch(&self, _: HttpRequest) -> Result<HttpResponse, String> {
        Err("no fetches".into())
    }
    fn websocket(&self, req: &Request) -> Result<(Box<dyn Connection>, Established), String> {
        self.log.lock().unwrap().push(format!(
            "connect {} [{}] {}",
            req.url.href(),
            req.protocols.join(","),
            req.origin
        ));
        let path = req.url.pathname();
        if path != "/echo" && path != "/bye" {
            return Err("refused".into());
        }
        let log = self.log.clone();
        let est = Established {
            protocol: req.protocols.first().cloned().unwrap_or_default(),
            extensions: String::new(),
            on_open: Some(Box::new(move || log.lock().unwrap().push("cookies stored".into()))),
        };
        Ok((Box::new(Scripted { path, log: self.log.clone() }), est))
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

/// Run `src` in a page at `page`, then the event loop until `done` is true; returns the
/// page's `log` joined with `|`, and the network's log.
fn run(page: &str, src: &str) -> (String, Vec<String>) {
    let net_log = Arc::new(Mutex::new(Vec::new()));
    let mut w = Window::new(Url::parse(page).unwrap(), Rc::new(Page { log: net_log.clone() }));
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
    let net = net_log.lock().unwrap().clone();
    (log, net)
}

#[test]
fn constructor_checks() {
    let (log, _) = run(
        "https://example.test/dir/page.html",
        "function t(f) { try { f(); log.push('ok'); } catch (e) { log.push(e.name); } }\
         t(() => new WebSocket('wss://example.test/a#frag'));\
         t(() => new WebSocket('ftp://example.test/'));\
         t(() => new WebSocket('wss://[bad'));\
         t(() => new WebSocket('wss://example.test/', ['a', 'A']));\
         t(() => new WebSocket('wss://example.test/', 'a b'));\
         t(() => new WebSocket('wss://example.test/', ['\\u00e9']));\
         t(() => new WebSocket('wss://example.test/', {protocols: 7}));\
         var ws = new WebSocket('echo', ['chat', 'x']);\
         log.push(ws.url, ws.readyState, ws.protocol === '', ws.binaryType, ws.bufferedAmount);\
         log.push(WebSocket.CONNECTING, ws.CLOSED, Object.getPrototypeOf(WebSocket.prototype) === EventTarget.prototype);\
         t(() => ws.send('early'));\
         var h = new WebSocket('https://example.test/echo');\
         log.push(h.url);\
         done = true;",
    );
    assert_eq!(
        log,
        "SyntaxError|SyntaxError|SyntaxError|SyntaxError|SyntaxError|SyntaxError|ok|\
         wss://example.test/dir/echo|0|true|blob|0|0|3|true|InvalidStateError|wss://example.test/echo"
    );
}

#[test]
fn open_message_and_clean_close() {
    let (log, net) = run(
        "https://example.test/",
        "var ws = new WebSocket('/echo', 'chat');\
         ws.onopen = e => {\
           log.push('open ' + ws.readyState + ' ' + ws.protocol + ' ' + e.isTrusted);\
           ws.send('hi'); ws.send(new Uint8Array([1, 2, 3])); ws.binaryType = 'nonsense';\
           log.push('buffered ' + ws.bufferedAmount + ' ' + ws.binaryType);\
           ws.binaryType = 'arraybuffer';\
         };\
         ws.onmessage = e => {\
           var d = e.data instanceof ArrayBuffer ? 'ab' + new Uint8Array(e.data).join(',') : e.data;\
           log.push('message ' + d + ' ' + e.origin + ' ' + (e instanceof MessageEvent));\
           if (d === 'ab1,2,3') { log.push('buffered ' + ws.bufferedAmount); ws.close(3001, 'done'); log.push('state ' + ws.readyState); }\
         };\
         ws.onerror = () => log.push('error');\
         ws.onclose = e => {\
           log.push('close ' + e.wasClean + ' ' + e.code + ' ' + e.reason + ' ' + ws.readyState + ' ' + (e instanceof CloseEvent));\
           ws.send('late'); log.push('buffered ' + ws.bufferedAmount); done = true;\
         };",
    );
    assert_eq!(
        log,
        "open 1 chat true|buffered 5 blob|message hi wss://example.test true|message ab1,2,3 wss://example.test true|\
         buffered 0|state 2|close true 3001 done 3 true|buffered 4"
    );
    assert_eq!(
        net,
        [
            "connect wss://example.test/echo [chat] https://example.test",
            "cookies stored",
            "text hi",
            "binary [1, 2, 3]",
            "close Some(3001) done"
        ]
    );
}

#[test]
fn server_close_failures_and_close_while_connecting() {
    let (log, _) = run(
        "https://example.test/",
        "var pending = 3;\
         function finish() { if (--pending === 0) done = true; }\
         var bye = new WebSocket('/bye');\
         bye.onopen = () => log.push('bye open');\
         bye.onclose = e => { log.push('bye close ' + e.wasClean + ' ' + e.code + ' ' + e.reason); finish(); };\
         var refused = new WebSocket('/nowhere');\
         refused.onopen = () => log.push('refused open');\
         refused.onerror = e => log.push('refused error ' + refused.readyState);\
         refused.onclose = e => { log.push('refused close ' + e.wasClean + ' ' + e.code); finish(); };\
         var early = new WebSocket('/echo');\
         early.onopen = () => log.push('early open');\
         early.onerror = () => log.push('early error');\
         early.onclose = e => { log.push('early close ' + e.wasClean + ' ' + e.code); finish(); };\
         early.close(); log.push('early state ' + early.readyState);\
         try { early.close(1001); } catch (e) { log.push(e.name); }\
         try { early.close(1000, 'x'.repeat(124)); } catch (e) { log.push(e.name); }\
         var ev = new CloseEvent('close', {wasClean: true, code: 65537, reason: 'r'});\
         log.push('ev ' + ev.wasClean + ' ' + ev.code + ' ' + ev.reason);",
    );
    let mut parts: Vec<&str> = log.split('|').collect();
    // The three connections' events interleave as their threads report; each one's own order
    // is fixed.
    let first: Vec<&str> = parts.drain(..4).collect();
    assert_eq!(first, ["early state 2", "InvalidAccessError", "SyntaxError", "ev true 1 r"]);
    let of = |name: &str| parts.iter().filter(|p| p.starts_with(name)).copied().collect::<Vec<_>>();
    assert_eq!(of("bye"), ["bye open", "bye close true 4000 bye"]);
    assert_eq!(of("refused"), ["refused error 3", "refused close false 1006"]);
    assert_eq!(of("early"), ["early error", "early close false 1006"]);
}

#[test]
fn mixed_content_and_blocked_ports_fail_without_connecting() {
    let (log, net) = run(
        "https://example.test/",
        "var pending = 2;\
         for (var u of ['ws://example.test/echo', 'wss://example.test:25/echo']) {\
           let ws = new WebSocket(u);\
           ws.onerror = () => log.push('error ' + ws.url);\
           ws.onclose = e => { log.push('close ' + e.code); if (--pending === 0) done = true; };\
         }",
    );
    let mut got: Vec<&str> = log.split('|').collect();
    got.sort();
    assert_eq!(
        got,
        ["close 1006", "close 1006", "error ws://example.test/echo", "error wss://example.test:25/echo"]
    );
    assert!(net.is_empty(), "{net:?}");
}
