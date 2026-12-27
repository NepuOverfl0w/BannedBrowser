//! The WebSocket interface (WebSockets Standard, websockets.spec.whatwg.org) and CloseEvent
//! (§"The CloseEvent interface").
//!
//! Each WebSocket's connection runs on a thread of its own: it asks the embedder's network
//! ([`crate::worker::WorkerNet::websocket`]) to establish the connection (Fetch §7.1), then
//! drives it with [`Connection::run`]. What happens comes back over a channel and is turned
//! into tasks by [`poll`], which the event loop calls; the embedder's waker wakes the loop
//! when something arrived.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::exception::throw;
use crate::host::{dict_get, host, js, rstr, this_of, Host};
use crate::idl::{attr, constant, op};

type R = JsResult<Value>;

/// A WebSocket connection to establish (Fetch §7.1 "establish a WebSocket connection": a
/// GET with credentials, no cache, no redirects and no referrer).
#[derive(Debug, Clone)]
pub struct Request {
    /// A `ws:` or `wss:` URL.
    pub url: Url,
    /// The subprotocols to offer, in order.
    pub protocols: Vec<String>,
    /// The serialized origin of the client (the `Origin` header).
    pub origin: String,
    /// The site for cookies (SameSite rules); None: none (an opaque or non-HTTP top level).
    pub site_for_cookies: Option<Url>,
    /// Set when the page no longer wants the connection (close() while connecting).
    pub cancel: Arc<AtomicBool>,
}

/// What the server agreed to.
#[derive(Default)]
pub struct Established {
    pub protocol: String,
    pub extensions: String,
    /// Run in the task that announces the connection, before `open` fires: storing the
    /// handshake response's cookies, which so appear then and not in the middle of a task
    /// (as WPT websockets/cookies/007 checks).
    pub on_open: Option<Box<dyn FnOnce() + Send>>,
}

/// A command for an established connection.
#[derive(Debug)]
pub enum Command {
    Text(String),
    Binary(Vec<u8>),
    /// Start the closing handshake with this code and reason (RFC 6455 §7.1.2).
    Close(Option<u16>, Vec<u8>),
    /// Fail the connection (RFC 6455 §7.1.7).
    Fail,
}

/// What happened on an established connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionEvent {
    /// A message; text is valid UTF-8.
    Message { text: bool, data: Vec<u8> },
    /// This many bytes of one message's data went to the network.
    Sent(usize),
    /// The server started the closing handshake.
    ClosingStarted,
    /// The connection closed (the last event); `failed`: it had to be failed.
    Closed { clean: bool, code: u16, reason: Vec<u8>, failed: bool },
}

/// An established connection, run on its WebSocket's thread.
pub trait Connection: Send {
    /// Run until the connection closes. `next` gives the next command (`Ok(None)`: none
    /// now; `Err(())`: the page went away, so close with 1001 and report nothing more).
    fn run(
        self: Box<Self>,
        next: &mut dyn FnMut() -> Result<Option<Command>, ()>,
        emit: &mut dyn FnMut(ConnectionEvent),
    );
}

use ConnectionEvent as WsEvent;

const CONNECTING: u8 = 0;
const OPEN: u8 = 1;
const CLOSING: u8 = 2;
const CLOSED: u8 = 3;

/// What a connection thread reports.
enum Report {
    /// The connection is established (§"Feedback from the protocol": "When the WebSocket
    /// connection is established").
    Open(Established),
    Event(WsEvent),
    /// The connection could not be established: fail the WebSocket connection.
    Failed(String),
}

/// A WebSocket object's state in its Host.
pub struct SocketState {
    pub obj: ObjRef,
    url: String,
    /// The serialization of the URL's origin (MessageEvent.origin).
    origin: String,
    ready_state: u8,
    buffered: f64,
    protocol: String,
    extensions: String,
    binary_arraybuffer: bool,
    tx: Sender<Command>,
    rx: Receiver<Report>,
    cancel: Arc<AtomicBool>,
    /// When data last went either way.
    last_traffic: std::time::Instant,
}

impl SocketState {
    pub fn live(&self) -> bool {
        self.ready_state != CLOSED
    }
}

pub fn trace(h: &Host, out: &mut Vec<ObjRef>) {
    // §"Garbage collection": a WebSocket that may still fire events stays alive.
    out.extend(h.sockets.borrow().iter().filter(|s| s.live()).map(|s| s.obj));
}

/// How long after its last traffic an open connection counts as awaiting the network.
const QUIET: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a WebSocket of this global is waiting on the network: connecting, closing, or
/// open with traffic in the last [`QUIET`] (an idle open connection can stay quiet for
/// ever, and an embedder with a virtual clock, a test runner, may let time pass then).
pub fn awaiting_network(h: &Host) -> bool {
    h.sockets.borrow().iter().any(|s| match s.ready_state {
        CONNECTING | CLOSING => true,
        OPEN => s.last_traffic.elapsed() < QUIET,
        _ => false,
    })
}

/// Hosts and ports with a connection being established, process-wide.
static ESTABLISHING: (Mutex<Vec<String>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// RFC 6455 §4.1, client requirement 2: one connection in the CONNECTING state per remote
/// host and port; the next waits until it is established or has failed. Holding the
/// returned guard marks `key` as connecting. None if `cancel` was set while waiting.
fn claim_connecting(key: String, cancel: &AtomicBool) -> Option<ConnectingGuard> {
    let (lock, cv) = &ESTABLISHING;
    let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
    while busy.contains(&key) {
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        busy =
            cv.wait_timeout(busy, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
    }
    busy.push(key.clone());
    Some(ConnectingGuard(key))
}

struct ConnectingGuard(String);

impl Drop for ConnectingGuard {
    fn drop(&mut self) {
        let (lock, cv) = &ESTABLISHING;
        let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        busy.retain(|k| *k != self.0);
        cv.notify_all();
    }
}

fn syntax_error(vm: &mut Vm, msg: &str) -> R {
    throw(vm, "SyntaxError", msg)
}

/// RFC 6455 §4.1: a subprotocol is a token (RFC 2616 §2.2): printable ASCII but separators.
fn valid_protocol(p: &str) -> bool {
    !p.is_empty() && p.bytes().all(|b| (0x21..=0x7e).contains(&b) && !b"()<>@,;:\\\"/[]?={}".contains(&b))
}

/// `new WebSocket(url, protocols)` (§"The WebSocket interface", constructor steps).
pub fn ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("WebSocket requires 'new'") };
    if c.args.is_empty() {
        return vm.type_error("WebSocket needs a URL");
    }
    let h = host(vm)?;
    let url_arg = rstr(vm, &c.arg(0))?;
    // (DOMString or sequence<DOMString> or WebSocketInit): an iterable object is a
    // sequence, another object the dictionary, anything else a string.
    let protocols_arg = c.arg(1);
    let protocols: Vec<String> = match &protocols_arg {
        Value::Undefined => Vec::new(),
        Value::Object(_) if crate::host::is_iterable(vm, &protocols_arg) => {
            let items = crate::host::sequence(vm, &protocols_arg)?;
            items.iter().map(|v| rstr(vm, v)).collect::<JsResult<_>>()?
        }
        Value::Object(_) | Value::Null => {
            let p = dict_get(vm, &protocols_arg, "protocols")?;
            match &p {
                Value::Undefined => Vec::new(),
                Value::Object(_) if crate::host::is_iterable(vm, &p) => {
                    let items = crate::host::sequence(vm, &p)?;
                    items.iter().map(|v| rstr(vm, v)).collect::<JsResult<_>>()?
                }
                Value::Object(_) => return vm.type_error("protocols must be a string or a sequence"),
                v => vec![rstr(vm, v)?],
            }
        }
        v => vec![rstr(vm, v)?],
    };
    // Steps 1-2: parse the URL against the API base URL.
    let base = crate::host::base_url(&h, h.main());
    let Ok(parsed) = Url::parse_with_base(&url_arg, Some(&base)) else {
        return syntax_error(vm, &format!("'{url_arg}' is not a valid URL"));
    };
    // Steps 3-4: http(s) becomes ws(s); other schemes are an error.
    let href = parsed.href();
    let href = match parsed.scheme() {
        "http" => format!("ws{}", &href[4..]),
        "https" => format!("wss{}", &href[5..]),
        "ws" | "wss" => href,
        s => return syntax_error(vm, &format!("{s}: URLs can't be WebSocket URLs")),
    };
    let Ok(url) = Url::parse(&href) else { return syntax_error(vm, "invalid WebSocket URL") };
    // Step 5: no fragments.
    if url.fragment().is_some() {
        return syntax_error(vm, "WebSocket URLs can't have fragments");
    }
    // Step 7: protocols are distinct tokens (compared without regard to ASCII case, as
    // every engine does: tokens are ASCII).
    for (i, p) in protocols.iter().enumerate() {
        if !valid_protocol(p) {
            return syntax_error(vm, &format!("'{p}' is not a valid subprotocol"));
        }
        if protocols[..i].iter().any(|q| q.eq_ignore_ascii_case(p)) {
            return syntax_error(vm, &format!("subprotocol '{p}' is repeated"));
        }
    }
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::WebSocket),
    };
    let idx = h.sockets.borrow().len() as u64;
    let o = vm.new_host_object(Some(proto), C::WebSocket as u32, idx, false);

    // Step 10: establish the connection in parallel.
    let (out_tx, out_rx) = channel();
    let (rep_tx, rep_rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let req = Request {
        url: url.clone(),
        protocols,
        origin: crate::frames::origin(&h).serialize(),
        site_for_cookies: crate::net::site_for_cookies(&h),
        cancel: cancel.clone(),
    };
    let mut blocked = blocked_reason(&h, &url);
    // CSP3 §4.1.2, for the request of WebSockets §"establish a WebSocket connection": reports name
    // its http(s) URL.
    if let Ok(http) = Url::parse(&href.replacen("ws", "http", 1)) {
        let request = crate::csp::Request::plain(&url, "", false);
        if crate::violation::blocks_request(vm, &h, &http, &request) {
            blocked = Some(crate::violation::BLOCKED.into());
        }
    }
    let net = h.embedder.worker_net();
    let wake = h.embedder.waker();
    // Without a thread the report channel closes at once, which `poll` takes as a failure.
    let _ = std::thread::Builder::new().name("websocket".into()).spawn(move || {
        let notify = || {
            if let Some(w) = &wake {
                w();
            }
        };
        let key = format!(
            "{}:{}",
            req.url.host().map(|h| h.serialize()).unwrap_or_default(),
            req.url.port_or_default().unwrap_or(0)
        );
        let result = match (blocked, net) {
            (Some(reason), _) => Err(reason),
            (None, None) => Err("no network".to_string()),
            (None, Some(net)) => match claim_connecting(key, &req.cancel) {
                Some(_connecting) => net.websocket(&req),
                None => Err("cancelled".to_string()),
            },
        };
        match result {
            Err(e) => {
                let _ = rep_tx.send(Report::Failed(e));
                notify();
            }
            Ok(_) if req.cancel.load(Ordering::SeqCst) => {
                let _ = rep_tx.send(Report::Failed("cancelled".into()));
                notify();
            }
            Ok((socket, established)) => {
                let _ = rep_tx.send(Report::Open(established));
                notify();
                let mut next = || match out_rx.try_recv() {
                    Ok(c) => Ok(Some(c)),
                    Err(TryRecvError::Empty) => Ok(None),
                    Err(TryRecvError::Disconnected) => Err(()),
                };
                socket.run(&mut next, &mut |e| {
                    let _ = rep_tx.send(Report::Event(e));
                    notify();
                });
            }
        }
    });
    let origin = url.origin().serialize();
    h.sockets.borrow_mut().push(SocketState {
        obj: o,
        url: url.href(),
        origin,
        ready_state: CONNECTING,
        buffered: 0.0,
        protocol: String::new(),
        extensions: String::new(),
        binary_arraybuffer: false,
        tx: out_tx,
        rx: rep_rx,
        cancel,
        last_traffic: std::time::Instant::now(),
    });
    Ok(Value::Object(o))
}

/// Why Fetch would refuse the connection before any transport: a blocked port (Fetch
/// §2.9), or mixed content (Mixed Content §4.4: a ws: URL that isn't potentially
/// trustworthy from a secure context).
fn blocked_reason(h: &Host, url: &Url) -> Option<String> {
    let href = url.href();
    let http = Url::parse(&format!("http{}", href.strip_prefix("ws").unwrap_or(&href))).ok()?;
    if bb_url::port::is_bad_port(&http) {
        return Some("request blocked: restricted port".into());
    }
    let secure_context = matches!(h.url.borrow().scheme(), "https" | "wss");
    let trustworthy = url.scheme() == "wss"
        || url.host().is_some_and(|host| host.is_loopback() || host.serialize() == "[::1]");
    (secure_context && !trustworthy).then(|| "blocked: insecure WebSocket from a secure context".into())
}

fn this_socket(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, usize)> {
    let (_, id) = this_of(vm, &c.this, C::WebSocket)?;
    Ok((host(vm)?, id as usize))
}

fn with_socket<T>(h: &Host, idx: usize, f: impl FnOnce(&mut SocketState) -> T) -> Option<T> {
    h.sockets.borrow_mut().get_mut(idx).map(f)
}

/// WebIDL `[Clamp] unsigned short`.
fn clamp_u16(vm: &mut Vm, v: &Value) -> JsResult<u16> {
    let n = vm.to_number(v)?;
    if n.is_nan() {
        return Ok(0);
    }
    let n = n.clamp(0.0, 65535.0);
    // Round half to even.
    let r = n.round();
    let r = if (n - n.trunc()) == 0.5 && r % 2.0 != 0.0 { r - 1.0 } else { r };
    Ok(r as u16)
}

pub fn setup(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for (n, v) in [("CONNECTING", 0.0), ("OPEN", 1.0), ("CLOSING", 2.0), ("CLOSED", 3.0)] {
        constant(vm, ctor, n, Value::Number(v));
        constant(vm, proto, n, Value::Number(v));
    }
    attr(
        vm,
        proto,
        "url",
        |vm, c| {
            let (h, i) = this_socket(vm, &c)?;
            let u = with_socket(&h, i, |s| s.url.clone()).unwrap_or_default();
            Ok(js(&u))
        },
        None,
    );
    attr(
        vm,
        proto,
        "readyState",
        |vm, c| {
            let (h, i) = this_socket(vm, &c)?;
            Ok(Value::Number(with_socket(&h, i, |s| s.ready_state).unwrap_or(CLOSED) as f64))
        },
        None,
    );
    attr(
        vm,
        proto,
        "bufferedAmount",
        |vm, c| {
            let (h, i) = this_socket(vm, &c)?;
            Ok(Value::Number(with_socket(&h, i, |s| s.buffered).unwrap_or(0.0)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "extensions",
        |vm, c| {
            let (h, i) = this_socket(vm, &c)?;
            Ok(js(&with_socket(&h, i, |s| s.extensions.clone()).unwrap_or_default()))
        },
        None,
    );
    attr(
        vm,
        proto,
        "protocol",
        |vm, c| {
            let (h, i) = this_socket(vm, &c)?;
            Ok(js(&with_socket(&h, i, |s| s.protocol.clone()).unwrap_or_default()))
        },
        None,
    );
    attr(
        vm,
        proto,
        "binaryType",
        |vm, c| {
            let (h, i) = this_socket(vm, &c)?;
            let ab = with_socket(&h, i, |s| s.binary_arraybuffer).unwrap_or(false);
            Ok(js(if ab { "arraybuffer" } else { "blob" }))
        },
        Some(|vm, c| {
            let (h, i) = this_socket(vm, &c)?;
            // A WebIDL enumeration attribute ignores values outside the enumeration.
            let v = rstr(vm, &c.arg(0))?;
            let ab = match v.as_str() {
                "arraybuffer" => true,
                "blob" => false,
                _ => return Ok(Value::Undefined),
            };
            with_socket(&h, i, |s| s.binary_arraybuffer = ab);
            Ok(Value::Undefined)
        }),
    );
    crate::events::setup_named_handlers(vm, proto, &["onopen", "onerror", "onclose", "onmessage"]);
    // §"close(code, reason)".
    op(vm, proto, "close", 0, |vm, c| {
        let (h, i) = this_socket(vm, &c)?;
        let code = match c.arg(0) {
            Value::Undefined => None,
            v => Some(clamp_u16(vm, &v)?),
        };
        let reason = match c.arg(1) {
            Value::Undefined => None,
            v => Some(rstr(vm, &v)?),
        };
        // Step 1.
        if let Some(code) = code {
            if code != 1000 && !(3000..=4999).contains(&code) {
                return throw(vm, "InvalidAccessError", &format!("{code} is not a valid close code"));
            }
        }
        // Step 2.
        let reason = reason.unwrap_or_default().into_bytes();
        if reason.len() > 123 {
            return syntax_error(vm, "the close reason is longer than 123 bytes");
        }
        // Step 3.
        with_socket(&h, i, |s| match s.ready_state {
            CLOSING | CLOSED => {}
            CONNECTING => {
                // Fail the WebSocket connection.
                s.cancel.store(true, Ordering::SeqCst);
                let _ = s.tx.send(Command::Fail);
                s.ready_state = CLOSING;
            }
            _ => {
                let _ = s.tx.send(Command::Close(code, reason));
                s.ready_state = CLOSING;
            }
        });
        Ok(Value::Undefined)
    });
    // §"send(data)".
    op(vm, proto, "send", 1, |vm, c| {
        let (h, i) = this_socket(vm, &c)?;
        if c.args.is_empty() {
            return vm.type_error("send needs data");
        }
        if with_socket(&h, i, |s| s.ready_state).unwrap_or(CLOSED) == CONNECTING {
            return throw(vm, "InvalidStateError", "the WebSocket is still connecting");
        }
        let data = c.arg(0);
        let message = if let Some(bytes) = vm.buffer_source_bytes(&data) {
            Command::Binary(bytes)
        } else if let Some((bytes, _, _)) = crate::blob::blob_data(vm, &data) {
            Command::Binary(bytes)
        } else {
            Command::Text(rstr(vm, &data)?)
        };
        let len = match &message {
            Command::Binary(b) => b.len(),
            Command::Text(t) => t.len(),
            _ => 0,
        };
        with_socket(&h, i, |s| {
            // Sent only while the connection is open and not closing; bufferedAmount grows
            // either way.
            if s.ready_state == OPEN {
                let _ = s.tx.send(message);
                s.last_traffic = std::time::Instant::now();
            }
            s.buffered += len as f64;
        });
        Ok(Value::Undefined)
    });
}

/// CloseEvent (§"The CloseEvent interface"): wasClean, code, reason.
pub fn setup_close_event(vm: &mut Vm, proto: ObjRef) {
    crate::events::define_fields(vm, proto, C::CloseEvent, &[]);
}

/// Turn what the connection threads reported into tasks; returns whether any ran.
pub fn poll(vm: &mut Vm, h: &Host) -> bool {
    let mut got: Vec<(usize, Report)> = Vec::new();
    {
        let sockets = h.sockets.borrow();
        for (i, s) in sockets.iter().enumerate() {
            if !s.live() {
                continue;
            }
            loop {
                match s.rx.try_recv() {
                    Ok(r) => got.push((i, r)),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        // The thread ended without a final report (it panicked): closed.
                        got.push((
                            i,
                            Report::Event(WsEvent::Closed {
                                clean: false,
                                code: 1006,
                                reason: Vec::new(),
                                failed: true,
                            }),
                        ));
                        break;
                    }
                }
            }
        }
    }
    let any = !got.is_empty();
    for (i, report) in got {
        if let Err(e) = handle(vm, h, i, report) {
            if vm.terminated {
                return any;
            }
            crate::events::report_exception(vm, e);
        }
        vm.run_jobs();
    }
    any
}

fn handle(vm: &mut Vm, h: &Host, i: usize, report: Report) -> JsResult<()> {
    let Some((obj, state)) = with_socket(h, i, |s| {
        s.last_traffic = std::time::Instant::now();
        (s.obj, s.ready_state)
    }) else {
        return Ok(());
    };
    if state == CLOSED {
        return Ok(());
    }
    let target = Value::Object(obj);
    match report {
        Report::Open(est) => {
            // §"When the WebSocket connection is established": unless close() failed it
            // meanwhile (the thread then sees Fail and reports the close).
            if state != CONNECTING {
                return Ok(());
            }
            if let Some(f) = est.on_open {
                f();
            }
            with_socket(h, i, |s| {
                s.ready_state = OPEN;
                s.extensions = est.extensions;
                s.protocol = est.protocol;
            });
            crate::events::fire(vm, h, target, "open", false, false)?;
        }
        Report::Event(WsEvent::Message { text, data }) => {
            // §"When a WebSocket message has been received": only while open.
            if state != OPEN {
                return Ok(());
            }
            let (arraybuffer, origin) = with_socket(h, i, |s| (s.binary_arraybuffer, s.origin.clone()))
                .unwrap_or((false, String::new()));
            let value = if text {
                js(&String::from_utf8_lossy(&data))
            } else if arraybuffer {
                Value::Object(vm.new_array_buffer(data))
            } else {
                Value::Object(crate::blob::new_blob(vm, h, data, "", None, None))
            };
            crate::worker::fire_message_from(vm, h, target, "message", value, &origin)?;
        }
        Report::Event(WsEvent::Sent(n)) => {
            with_socket(h, i, |s| s.buffered = (s.buffered - n as f64).max(0.0));
        }
        Report::Event(WsEvent::ClosingStarted) => {
            // §"When the WebSocket closing handshake is started".
            with_socket(h, i, |s| s.ready_state = CLOSING);
        }
        Report::Event(WsEvent::Closed { clean, code, reason, failed }) => {
            closed(vm, h, i, target, failed, clean, code, &String::from_utf8_lossy(&reason))?;
        }
        Report::Failed(msg) => {
            h.console.borrow_mut().push(format!("WebSocket connection failed: {msg}"));
            closed(vm, h, i, target, true, false, 1006, "")?;
        }
    }
    Ok(())
}

/// §"When the WebSocket connection is closed, possibly cleanly": readyState becomes CLOSED,
/// error fires if the connection had to be failed, then close.
#[allow(clippy::too_many_arguments)]
fn closed(
    vm: &mut Vm,
    h: &Host,
    i: usize,
    target: Value,
    failed: bool,
    clean: bool,
    code: u16,
    reason: &str,
) -> JsResult<()> {
    with_socket(h, i, |s| s.ready_state = CLOSED);
    if failed {
        crate::events::fire(vm, h, target.clone(), "error", false, false)?;
    }
    let e = crate::events::trusted_event(vm, h, C::CloseEvent, "close", false, false);
    crate::events::set_field(vm, e, "wasClean", Value::Bool(clean));
    crate::events::set_field(vm, e, "code", Value::Number(code as f64));
    crate::events::set_field(vm, e, "reason", js(reason));
    crate::events::dispatch(vm, h, e, target)?;
    Ok(())
}
