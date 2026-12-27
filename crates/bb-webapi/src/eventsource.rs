//! EventSource (HTML §9.2 "Server-sent events").
//!
//! Each EventSource runs its connection on a thread of its own: the thread fetches the
//! event stream through the embedder's network ([`crate::worker::WorkerNet::fetch_streaming`],
//! which hands over the body as it arrives), driving Fetch's CORS and redirect steps
//! (`cors::RequestState`) one hop at a time, parses the stream (§9.2.5, §9.2.6) and sends
//! what happens over a channel. [`poll`], called by the event loop, turns that into tasks.
//! The thread also waits out the reconnection time and reconnects with `Last-Event-ID`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::cors::{RequestState, Step};
use crate::exception::throw;
use crate::host::{dict_get, host, js, rstr, this_of, Host};
use crate::idl::{attr, constant, op};
use crate::net::{CacheMode, Credentials, HttpRequest, HttpResponse, RedirectMode, StreamEvent};

type R = JsResult<Value>;

const CONNECTING: u8 = 0;
const OPEN: u8 = 1;
const CLOSED: u8 = 2;

/// §9.2.3 "reconnection time": its initial value is user-agent-defined.
const DEFAULT_RETRY_MS: u64 = 3000;
/// How long after its last traffic an open stream counts as awaiting the network.
const QUIET: Duration = Duration::from_secs(2);

/// What the connection thread reports.
enum Report {
    /// "Announce the connection".
    Open,
    /// "Dispatch the event": a MessageEvent of this type.
    Message { ty: String, data: String, last_event_id: String, origin: String },
    /// "Reestablish the connection": readyState becomes CONNECTING and `error` fires; the
    /// thread waits for this task (its `resume`) before it reconnects.
    Reconnecting,
    /// "Fail the connection".
    Failed(String),
    /// A policy is violated by a URL that it was redirected to.
    Refused(crate::violation::Refusal),
}

/// An EventSource object's state in its Host.
pub struct SourceState {
    pub obj: ObjRef,
    url: String,
    with_credentials: bool,
    ready_state: u8,
    rx: Receiver<Report>,
    resume: Sender<()>,
    cancel: Arc<AtomicBool>,
    last_traffic: Instant,
    /// window.stop() terminated its fetch: what its thread still sends is dropped, and
    /// the connection fails once (`failed`).
    stopped: bool,
    failed: bool,
}

impl Drop for SourceState {
    fn drop(&mut self) {
        // The global went away: stop the connection.
        self.cancel.store(true, Ordering::SeqCst);
    }
}

pub fn trace(h: &Host, out: &mut Vec<ObjRef>) {
    // §9.2.7 "Garbage collection": while connecting or open, the object stays alive.
    out.extend(h.event_sources.borrow().iter().filter(|s| s.ready_state != CLOSED).map(|s| s.obj));
}

/// Whether an EventSource of this global is waiting on the network: connecting (or
/// waiting to reconnect), or open with traffic in the last [`QUIET`].
pub fn awaiting_network(h: &Host) -> bool {
    h.event_sources.borrow().iter().any(|s| match s.ready_state {
        CONNECTING => true,
        OPEN => s.last_traffic.elapsed() < QUIET,
        _ => false,
    })
}

/// `new EventSource(url, eventSourceInitDict)` (§9.2.2).
pub fn ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("EventSource requires 'new'") };
    if c.args.is_empty() {
        return vm.type_error("EventSource needs a URL");
    }
    let h = host(vm)?;
    let url_arg = rstr(vm, &c.arg(0))?;
    let with_credentials = {
        let v = dict_get(vm, &c.arg(1), "withCredentials")?;
        vm.to_boolean(&v)
    };
    // Steps 3-4: encoding-parse the URL relative to the settings object.
    let base = crate::host::base_url(&h, h.main());
    let encoding = h.docs.borrow().get(h.main() as usize).map_or(encoding_rs::UTF_8, |d| d.encoding);
    let Ok(url) = Url::parse_with_base_and_encoding(&url_arg, Some(&base), encoding) else {
        return throw(vm, "SyntaxError", &format!("'{url_arg}' is not a valid URL"));
    };
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::EventSource),
    };
    let idx = h.event_sources.borrow().len() as u64;
    let o = vm.new_host_object(Some(proto), C::EventSource as u32, idx, false);

    // Steps 5-11: a potential-CORS request (mode "cors"; credentials "include" with
    // withCredentials, else "same-origin"), `Accept: text/event-stream`, no cache.
    let origin = crate::frames::origin(&h);
    let credentials = if with_credentials {
        Credentials::Include
    } else {
        match &origin {
            crate::frames::FrameOrigin::Tuple(o) => Credentials::SameOrigin(o.clone()),
            _ => Credentials::Omit,
        }
    };
    let request = HttpRequest {
        method: "GET".into(),
        url: url.clone(),
        headers: vec![("Accept".into(), "text/event-stream".into())],
        body: None,
        credentials,
        allowed_origin: None,
        redirect: RedirectMode::Follow,
        cache: CacheMode::NoStore,
        referrer: crate::net::client_referrer(&h),
        referrer_policy: crate::net::document_referrer_policy(&h).unwrap_or_default(),
        keepalive: false,
        site_for_cookies: crate::net::site_for_cookies(&h),
    };
    let (tx, rx) = channel();
    let blocked =
        crate::violation::blocks_request(vm, &h, &url, &crate::csp::Request::plain(&url, "", false));
    let (resume_tx, resume_rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let connection = Connection {
        csp: crate::violation::policies(&h),
        request,
        origin: origin.serialize(),
        include: with_credentials,
        partition: h.embedder.storage_partition(),
        net: h.embedder.worker_net(),
        wake: h.embedder.waker(),
        cancel: cancel.clone(),
        tx,
        resume: resume_rx,
    };
    // Step 15: fetch in parallel. Without a thread the report channel closes at once,
    // which `poll` takes as a failed connection.
    if blocked {
        connection.report(Report::Failed(crate::violation::BLOCKED.into()));
    } else {
        let _ = std::thread::Builder::new().name("eventsource".into()).spawn(move || connection.run());
    }
    h.event_sources.borrow_mut().push(SourceState {
        obj: o,
        url: url.href(),
        with_credentials,
        ready_state: CONNECTING,
        rx,
        resume: resume_tx,
        cancel,
        last_traffic: Instant::now(),
        stopped: false,
        failed: false,
    });
    Ok(Value::Object(o))
}

fn this_source(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, usize)> {
    let (_, id) = this_of(vm, &c.this, C::EventSource)?;
    Ok((host(vm)?, id as usize))
}

fn with_source<T>(h: &Host, idx: usize, f: impl FnOnce(&mut SourceState) -> T) -> Option<T> {
    h.event_sources.borrow_mut().get_mut(idx).map(f)
}

pub fn setup(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for (n, v) in [("CONNECTING", 0.0), ("OPEN", 1.0), ("CLOSED", 2.0)] {
        constant(vm, ctor, n, Value::Number(v));
        constant(vm, proto, n, Value::Number(v));
    }
    attr(
        vm,
        proto,
        "url",
        |vm, c| {
            let (h, i) = this_source(vm, &c)?;
            Ok(js(&with_source(&h, i, |s| s.url.clone()).unwrap_or_default()))
        },
        None,
    );
    attr(
        vm,
        proto,
        "withCredentials",
        |vm, c| {
            let (h, i) = this_source(vm, &c)?;
            Ok(Value::Bool(with_source(&h, i, |s| s.with_credentials).unwrap_or(false)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "readyState",
        |vm, c| {
            let (h, i) = this_source(vm, &c)?;
            Ok(Value::Number(with_source(&h, i, |s| s.ready_state).unwrap_or(CLOSED) as f64))
        },
        None,
    );
    crate::events::setup_named_handlers(vm, proto, &["onopen", "onmessage", "onerror"]);
    // §9.2.2 close(): abort the fetch and set readyState to CLOSED.
    op(vm, proto, "close", 0, |vm, c| {
        let (h, i) = this_source(vm, &c)?;
        with_source(&h, i, |s| {
            s.cancel.store(true, Ordering::SeqCst);
            s.ready_state = CLOSED;
        });
        Ok(Value::Undefined)
    });
}

/// HTML §7.4.2.? "abort a document" (window.stop()): each open or connecting EventSource's
/// fetch is terminated, which fails its connection (§9.2.4: readyState CLOSED, an `error`
/// event, in a task).
pub fn stop_all(h: &Host) {
    for s in h.event_sources.borrow_mut().iter_mut() {
        if s.ready_state != CLOSED && !s.stopped {
            s.cancel.store(true, Ordering::SeqCst);
            s.stopped = true;
        }
    }
}

/// Turn what the connection threads reported into tasks; returns whether any ran.
pub fn poll(vm: &mut Vm, h: &Host) -> bool {
    let mut got: Vec<(usize, Report)> = Vec::new();
    {
        let mut sources = h.event_sources.borrow_mut();
        for (i, s) in sources.iter_mut().enumerate() {
            if s.stopped {
                while s.rx.try_recv().is_ok() {}
                if !s.failed {
                    s.failed = true;
                    got.push((i, Report::Failed("the document's fetches were stopped".into())));
                }
                continue;
            }
            if s.ready_state == CLOSED {
                // Drain what a closed source's thread still sent.
                while s.rx.try_recv().is_ok() {}
                continue;
            }
            loop {
                match s.rx.try_recv() {
                    Ok(r) => got.push((i, r)),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        got.push((i, Report::Failed("the connection thread ended".into())));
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
    let Some((obj, state)) = with_source(h, i, |s| {
        s.last_traffic = Instant::now();
        (s.obj, s.ready_state)
    }) else {
        return Ok(());
    };
    let target = Value::Object(obj);
    match report {
        Report::Refused(r) => crate::violation::refused(vm, h, r),
        // §9.2.4 "announce the connection".
        Report::Open => {
            if state != CLOSED {
                with_source(h, i, |s| s.ready_state = OPEN);
                crate::events::fire(vm, h, target, "open", false, false)?;
            }
        }
        // §9.2.6 "dispatch the event", step 9: only while not closed.
        Report::Message { ty, data, last_event_id, origin } => {
            if state != CLOSED {
                let e = crate::events::trusted_event(vm, h, C::MessageEvent, &ty, false, false);
                crate::events::set_field(vm, e, "data", js(&data));
                crate::worker::set_event_origin(vm, e, &origin);
                crate::events::set_field(vm, e, "lastEventId", js(&last_event_id));
                crate::events::set_field(vm, e, "source", Value::Null);
                let ports = crate::worker::frozen_ports(vm, Vec::new());
                crate::events::set_field(vm, e, "ports", ports);
                crate::events::dispatch(vm, h, e, target)?;
            }
        }
        // §9.2.4 "reestablish the connection", step 2.
        Report::Reconnecting => {
            if state != CLOSED {
                with_source(h, i, |s| s.ready_state = CONNECTING);
                crate::events::fire(vm, h, target, "error", false, false)?;
            }
            with_source(h, i, |s| {
                let _ = s.resume.send(());
            });
        }
        // §9.2.4 "fail the connection".
        Report::Failed(msg) => {
            if state != CLOSED {
                h.console.borrow_mut().push(format!("EventSource failed: {msg}"));
                with_source(h, i, |s| s.ready_state = CLOSED);
                crate::events::fire(vm, h, target, "error", false, false)?;
            }
        }
    }
    Ok(())
}

/// The connection thread's state.
struct Connection {
    /// The policies of whoever made it.
    csp: crate::csp::List,
    request: HttpRequest,
    origin: String,
    include: bool,
    partition: String,
    net: Option<Arc<dyn crate::worker::WorkerNet>>,
    wake: Option<crate::worker::Waker>,
    cancel: Arc<AtomicBool>,
    tx: Sender<Report>,
    resume: Receiver<()>,
}

/// What one connection attempt came to.
enum Outcome {
    /// The stream ended, or a network error: reconnect.
    Reestablish,
    /// Fail the connection.
    Fail(String),
}

/// The stream's state that outlives a connection: §9.2.3's "last event ID string" and
/// "reconnection time".
struct Shared {
    last_event_id: String,
    retry_ms: u64,
}

impl Connection {
    fn report(&self, r: Report) {
        let _ = self.tx.send(r);
        if let Some(w) = &self.wake {
            w();
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn run(self) {
        let Some(net) = self.net.clone() else {
            self.report(Report::Failed("no network".into()));
            return;
        };
        let shared =
            Arc::new(Mutex::new(Shared { last_event_id: String::new(), retry_ms: DEFAULT_RETRY_MS }));
        loop {
            if self.cancelled() {
                return;
            }
            match self.connect(&net, &shared) {
                Outcome::Fail(e) => {
                    if !self.cancelled() {
                        self.report(Report::Failed(e));
                    }
                    return;
                }
                Outcome::Reestablish => {
                    if self.cancelled() {
                        return;
                    }
                    // §9.2.4 "reestablish the connection": the task (step 2), the
                    // reconnection time (step 3), and that task having run (step 5).
                    self.report(Report::Reconnecting);
                    let retry = shared.lock().map_or(DEFAULT_RETRY_MS, |s| s.retry_ms);
                    let until = Instant::now() + Duration::from_millis(retry);
                    while Instant::now() < until {
                        if self.cancelled() {
                            return;
                        }
                        std::thread::sleep((until - Instant::now()).min(Duration::from_millis(20)));
                    }
                    loop {
                        match self.resume.recv_timeout(Duration::from_millis(50)) {
                            Ok(()) => break,
                            Err(RecvTimeoutError::Timeout) if !self.cancelled() => {}
                            _ => return,
                        }
                    }
                }
            }
        }
    }

    /// One attempt: the request (with `Last-Event-ID` once there is one, step 6), its
    /// redirects and CORS checks, then the event stream until it ends.
    fn connect(&self, net: &Arc<dyn crate::worker::WorkerNet>, shared: &Arc<Mutex<Shared>>) -> Outcome {
        let mut request = self.request.clone();
        let last_id = shared.lock().map(|s| s.last_event_id.clone()).unwrap_or_default();
        if !last_id.is_empty() {
            // Step 6.2: the last event ID string, UTF-8 encoded (header values are byte
            // strings, kept here as one char per byte).
            let value: String = last_id.bytes().map(char::from).collect();
            request.headers.push(("Last-Event-ID".into(), value));
        }
        let state = match RequestState::new(
            request,
            self.origin.clone(),
            "cors",
            self.include,
            self.partition.clone(),
        ) {
            Ok(s) => Arc::new(Mutex::new(s)),
            Err(e) => return Outcome::Fail(e),
        };
        loop {
            if self.cancelled() {
                return Outcome::Reestablish;
            }
            let preflight = state.lock().ok().and_then(|mut s| {
                // `Last-Event-ID` alone doesn't make a reconnection preflight: engines send
                // it to other origins without one (WPT eventsource/request-credentials).
                let unsafe_names = crate::cors::unsafe_header_names(&s.req.headers);
                if unsafe_names.iter().all(|n| n == "last-event-id")
                    && crate::cors::safelisted_method(&s.req.method)
                {
                    s.preflight = false;
                }
                std::mem::take(&mut s.preflight).then(|| s.preflight_request())
            });
            if let Some(p) = preflight {
                match net.fetch(p) {
                    Ok(resp) => {
                        let allowed =
                            state.lock().map_err(|_| String::new()).and_then(|s| s.preflight_allows(&resp));
                        if let Err(e) = allowed {
                            return Outcome::Fail(format!("CORS preflight: {e}"));
                        }
                    }
                    Err(e) => return Outcome::Fail(format!("CORS preflight: {e}")),
                }
            }
            let outgoing = match state.lock() {
                Ok(s) => s.outgoing(),
                Err(_) => return Outcome::Fail("internal error".into()),
            };
            #[derive(PartialEq)]
            enum Hop {
                Waiting,
                Redirect,
                Failed(String),
                Streaming,
            }
            let hop = Arc::new(Mutex::new(Hop::Waiting));
            let sink_hop = hop.clone();
            let sink_state = state.clone();
            let tx = self.tx.clone();
            let wake = self.wake.clone();
            let cancel = self.cancel.clone();
            let mut parser = Parser::new(shared.clone(), last_id.clone());
            let sink = Box::new(move |event: StreamEvent<'_>| -> bool {
                if cancel.load(Ordering::SeqCst) {
                    return false;
                }
                let notify = |r: Report| {
                    let _ = tx.send(r);
                    if let Some(w) = &wake {
                        w();
                    }
                };
                match event {
                    StreamEvent::Head(resp) => {
                        let step = match sink_state.lock() {
                            Ok(mut s) => s.on_response(*resp),
                            Err(_) => return false,
                        };
                        let next = match step {
                            Step::Redirect => Hop::Redirect,
                            Step::Done(r) => match *r {
                                Err(e) => Hop::Failed(e),
                                Ok(resp) => match check_response(&resp) {
                                    Err(e) => Hop::Failed(e),
                                    Ok(()) => {
                                        // §9.2.6 step 4: the origin of the final URL.
                                        parser.origin = resp.url.origin().serialize();
                                        notify(Report::Open);
                                        Hop::Streaming
                                    }
                                },
                            },
                        };
                        let streaming = next == Hop::Streaming;
                        if let Ok(mut h) = sink_hop.lock() {
                            *h = next;
                        }
                        streaming
                    }
                    StreamEvent::Data(bytes) => {
                        parser.feed(bytes, &mut |r| notify(r));
                        true
                    }
                }
            });
            let result = net.fetch_streaming(outgoing, self.cancel.clone(), sink);
            let hop = std::mem::replace(&mut *hop.lock().unwrap_or_else(|e| e.into_inner()), Hop::Waiting);
            match hop {
                Hop::Redirect => {
                    let Some(url) = state.lock().ok().map(|s| s.req.url.clone()) else {
                        return Outcome::Fail("internal error".into());
                    };
                    let request = crate::csp::Request::plain(&url, "", true);
                    let tell = |r| self.report(Report::Refused(r));
                    if crate::violation::refuses(&self.csp, &self.request.url, &request, &tell) {
                        return Outcome::Fail(crate::violation::BLOCKED.into());
                    }
                }
                Hop::Failed(e) => return Outcome::Fail(e),
                // The body ended (or broke): §9.2.2 step 14, "reestablish the connection".
                Hop::Streaming => return Outcome::Reestablish,
                // A network error before a response: reconnect (step 12.2), unless it's
                // one that will only happen again.
                Hop::Waiting => {
                    return match result {
                        Err(e) if e.contains("blocked") || e.contains("scheme") => Outcome::Fail(e),
                        _ => Outcome::Reestablish,
                    }
                }
            }
        }
    }
}

/// §9.2.2 step 12.3: the response must be a 200 with a `text/event-stream` Content-Type.
fn check_response(resp: &HttpResponse) -> Result<(), String> {
    if resp.status != 200 {
        return Err(format!("the event stream's status is {}", resp.status));
    }
    let ty = resp
        .headers
        .iter()
        .rfind(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.split(';').next().unwrap_or("").trim_matches([' ', '\t']).to_ascii_lowercase());
    if ty.as_deref() != Some("text/event-stream") {
        return Err(format!("the event stream's Content-Type is {}", ty.unwrap_or_default()));
    }
    Ok(())
}

/// §9.2.5 and §9.2.6: the event stream parser (UTF-8 decoding, lines, fields, dispatch).
struct Parser {
    shared: Arc<Mutex<Shared>>,
    /// Bytes of the line being received.
    line: Vec<u8>,
    /// Whether the BOM check at the start of the stream is done (only bytes so far that
    /// could still be a BOM are held in `line`).
    started: bool,
    /// The last byte was a CR: an LF right after it ends the same line.
    after_cr: bool,
    data: String,
    event_type: String,
    last_event_id: String,
    origin: String,
}

impl Parser {
    fn new(shared: Arc<Mutex<Shared>>, last_event_id: String) -> Self {
        Parser {
            shared,
            line: Vec::new(),
            started: false,
            after_cr: false,
            data: String::new(),
            event_type: String::new(),
            last_event_id,
            origin: String::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8], out: &mut dyn FnMut(Report)) {
        for &b in bytes {
            if !self.started {
                // §9.2.5: one leading U+FEFF BOM is skipped.
                self.line.push(b);
                const BOM: &[u8] = b"\xEF\xBB\xBF";
                if BOM.starts_with(&self.line) {
                    if self.line.len() == BOM.len() {
                        self.line.clear();
                        self.started = true;
                    }
                    continue;
                }
                self.started = true;
                let held = std::mem::take(&mut self.line);
                for b in held {
                    self.byte(b, out);
                }
                continue;
            }
            self.byte(b, out);
        }
    }

    fn byte(&mut self, b: u8, out: &mut dyn FnMut(Report)) {
        match b {
            b'\n' if self.after_cr => self.after_cr = false,
            b'\r' | b'\n' => {
                self.after_cr = b == b'\r';
                let line = std::mem::take(&mut self.line);
                self.process_line(&String::from_utf8_lossy(&line), out);
            }
            _ => {
                self.after_cr = false;
                self.line.push(b);
            }
        }
    }

    /// §9.2.6: one line.
    fn process_line(&mut self, line: &str, out: &mut dyn FnMut(Report)) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event_type = value.to_string(),
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "id" if !value.contains('\0') => self.last_event_id = value.to_string(),
            "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                let ms = value.parse::<u64>().unwrap_or(u64::MAX);
                if let Ok(mut s) = self.shared.lock() {
                    s.retry_ms = ms;
                }
            }
            _ => {}
        }
    }

    /// §9.2.6 "dispatch the event".
    fn dispatch(&mut self, out: &mut dyn FnMut(Report)) {
        if let Ok(mut s) = self.shared.lock() {
            s.last_event_id = self.last_event_id.clone();
        }
        if self.data.is_empty() {
            self.event_type.clear();
            return;
        }
        if self.data.ends_with('\n') {
            self.data.pop();
        }
        let ty = if self.event_type.is_empty() {
            "message".to_string()
        } else {
            std::mem::take(&mut self.event_type)
        };
        out(Report::Message {
            ty,
            data: std::mem::take(&mut self.data),
            last_event_id: self.last_event_id.clone(),
            origin: self.origin.clone(),
        });
        self.event_type.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(chunks: &[&[u8]]) -> (Vec<String>, Shared) {
        let shared = Arc::new(Mutex::new(Shared { last_event_id: String::new(), retry_ms: 0 }));
        let mut p = Parser::new(shared.clone(), String::new());
        let mut got = Vec::new();
        for c in chunks {
            p.feed(c, &mut |r| {
                if let Report::Message { ty, data, last_event_id, .. } = r {
                    got.push(format!("{ty}|{data}|{last_event_id}"));
                }
            });
        }
        let s = shared.lock().unwrap();
        (got, Shared { last_event_id: s.last_event_id.clone(), retry_ms: s.retry_ms })
    }

    #[test]
    fn fields_lines_and_dispatch() {
        // The HTML §9.2.5 examples, and CR, LF and CRLF line ends split across chunks.
        let (got, s) = parse(&[
            b"\xEF\xBB",
            b"\xBFdata: YHOO\ndata: +2\ndata: 10\n\n",
            b": comment\r\nevent: add\rdata:  73857293\r",
            b"\n\r\nid: 7\ndata\ndata\n\ndata: lost at the end",
        ]);
        assert_eq!(got, ["message|YHOO\n+2\n10|", "add| 73857293|", "message|\n|7"]);
        assert_eq!(s.last_event_id, "7");
        // retry takes digits only; an id with NUL is ignored; an empty data buffer still
        // sets the last event ID; unknown fields and a second BOM are ignored.
        let (got, s) =
            parse(&[b"retry: 15\nretry: 1x\nid: a\0b\nid: x\n\n\xEF\xBB\xBFdata: no\n\nfoo: bar\n\n"]);
        assert!(got.is_empty(), "{got:?}");
        assert_eq!((s.retry_ms, s.last_event_id.as_str()), (15, "x"));
    }
}
