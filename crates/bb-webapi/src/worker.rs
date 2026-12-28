//! Dedicated workers (HTML §10.2): `new Worker(url)` runs a classic script on its own thread
//! with its own VM and a DedicatedWorkerGlobalScope; messages cross as structured clones
//! (HTML §2.7). Also MessageEvent, `window.postMessage` (HTML §9.3.3) and
//! `structuredClone` (HTML §2.7.10).
//!
//! The parent learns of a worker's messages through a channel it polls in its event loop;
//! the embedder's waker wakes that loop when one arrives.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bb_js::vm::clone::{HostSer, Serialized};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::exception::throw;
use crate::host::{dict_get, host, js, rstr, this_of, Embedder, Host};
use crate::idl::{attr, attr_with, op};
use crate::net::{HttpRequest, HttpResponse};
use crate::trusted_types::{compliant, Input, Type};
use crate::violation::Refusal;

type R = JsResult<Value>;

/// Network access a worker thread can use (the embedder's client, which is `Send`).
pub trait WorkerNet: Send + Sync {
    fn fetch(&self, req: HttpRequest) -> Result<HttpResponse, String>;
    /// How fast workers' clocks run against real time. A test runner that slows its pages'
    /// clocks on a slow machine slows its workers' by as much, so they agree.
    fn clock_rate(&self) -> f64 {
        1.0
    }
    /// Fetch `req` without following redirects in it (the caller does), handing the
    /// response to `sink` as it arrives: its head, then its body piece by piece; the sink
    /// returns false to stop. Blocks until the body ends (Ok), the fetch fails (Err), the
    /// sink stops it, or `cancel` is set. Called on a thread of the caller's (an
    /// EventSource's). Without a streaming transport, the response is fetched whole and
    /// then handed over.
    fn fetch_streaming(
        &self,
        req: HttpRequest,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        mut sink: Box<dyn FnMut(crate::net::StreamEvent<'_>) -> bool + Send>,
    ) -> Result<(), String> {
        if cancel.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let mut resp = self.fetch(req)?;
        let body = std::mem::take(&mut resp.body);
        let error = resp.body_error.clone();
        if sink(crate::net::StreamEvent::Head(Box::new(resp))) && !body.is_empty() {
            sink(crate::net::StreamEvent::Data(&body));
        }
        error.map_or(Ok(()), Err)
    }
    /// As [`crate::host::Embedder::same_site`].
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        a.scheme() == b.scheme() && a.hostname() == b.hostname()
    }
    /// Establish a WebSocket connection (Fetch §7.1), blocking; called on the WebSocket's
    /// own thread.
    fn websocket(
        &self,
        _req: &crate::websocket::Request,
    ) -> Result<(Box<dyn crate::websocket::Connection>, crate::websocket::Established), String> {
        Err("no network".to_string())
    }
}

/// Worker threads alive in the process; past [`MAX_WORKERS`] a new Worker only gets an
/// error event (HTML lets user agents limit workers), so a page can't spawn without end.
static LIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);
const MAX_WORKERS: usize = 64;

/// Count a new worker thread (dedicated or shared); false when there are too many.
pub(crate) fn reserve_thread() -> bool {
    if LIVE_WORKERS.fetch_add(1, Ordering::SeqCst) >= MAX_WORKERS {
        LIVE_WORKERS.fetch_sub(1, Ordering::SeqCst);
        return false;
    }
    true
}

/// A worker thread ended (or never started).
pub(crate) fn release_thread() {
    LIVE_WORKERS.fetch_sub(1, Ordering::SeqCst);
}

/// Wakes an event loop from another thread (the embedder's, or a worker's own).
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub enum ToWorker {
    Message(Serialized),
    /// Something for the worker's loop to look at (its own nested workers' messages).
    Wake,
    Terminate,
}

pub enum FromWorker {
    Message(Serialized),
    /// An exception the worker didn't handle (HTML §10.2.4 "runtime script errors").
    Error(String),
    /// The script couldn't be fetched (HTML §10.2.4 step 12 "error" event).
    LoadFailed(String),
    /// Lines the worker wrote to its console (shown in the parent's).
    Console(Vec<String>),
    Closed,
    /// The parent's policies refused its script, or one its modules import.
    Refused(Refusal),
}

/// Who asks for a worker's script and the modules it imports statically: its creator (HTML
/// §10.2.4 "run a worker", the outside settings).
pub struct Creator {
    policies: crate::csp::List,
    /// The kind of worker, the destination of the requests.
    destination: &'static str,
    tell: Box<dyn Fn(Refusal)>,
}

impl Creator {
    pub(crate) fn new(
        policies: &crate::integrity_policy::Policies,
        destination: &'static str,
        tell: impl Fn(Refusal) + 'static,
    ) -> Creator {
        Creator { policies: policies.csp.clone(), destination, tell: Box::new(tell) }
    }

    /// Whether its policies refuse the script at `url` (which it was redirected to from `first`,
    /// if `redirected`), or the module with a `destination` of its own.
    pub(crate) fn refuses(
        &self,
        first: &Url,
        url: &Url,
        destination: Option<&str>,
        redirected: bool,
    ) -> bool {
        let request = crate::csp::Request::plain(url, destination.unwrap_or(self.destination), redirected);
        crate::violation::refuses(&self.policies, first, &request, &*self.tell)
    }

    /// The same for where the script at `first` came from in the end.
    pub(crate) fn refuses_end(&self, first: &Url, url: &Url) -> bool {
        url.href_without_fragment() != first.href_without_fragment() && self.refuses(first, url, None, true)
    }
}

/// The parent's side of a worker.
pub struct WorkerHandle {
    pub obj: ObjRef,
    tx: Sender<ToWorker>,
    rx: Receiver<FromWorker>,
    pub alive: bool,
    /// Stops the worker's running script (terminate(), or the parent going away).
    interrupt: Arc<AtomicBool>,
}

impl Drop for WorkerHandle {
    /// HTML §10.2.4: a worker whose owner is gone is terminated.
    fn drop(&mut self) {
        self.interrupt.store(true, Ordering::SeqCst);
        let _ = self.tx.send(ToWorker::Terminate);
    }
}

/// A worker's way back to its parent.
#[derive(Clone)]
pub struct WorkerLink {
    tx: Sender<FromWorker>,
    wake: Option<Waker>,
    /// The parent's count of messages waiting (its `has_tasks` reads it).
    pending: Arc<AtomicUsize>,
}

impl WorkerLink {
    pub(crate) fn new(tx: Sender<FromWorker>, wake: Option<Waker>, pending: Arc<AtomicUsize>) -> Self {
        WorkerLink { tx, wake, pending }
    }

    /// Send to the parent; false when it is gone.
    pub(crate) fn send(&self, m: FromWorker) -> bool {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(m).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        if let Some(w) = &self.wake {
            w();
        }
        true
    }
}

/// The worker-related state of a Host (a window's or a worker's).
#[derive(Default)]
pub struct WorkerState {
    pub workers: Vec<WorkerHandle>,
    /// This window's SharedWorker objects.
    pub shared: Vec<crate::shared_worker::SharedHandle>,
    pub pending: Arc<AtomicUsize>,
    /// Set in a worker's own Host: its parent.
    pub link: Option<WorkerLink>,
    /// The worker's name (WorkerGlobalScope.name).
    pub name: String,
    /// A module worker (its global's importScripts throws).
    pub module: bool,
    /// The Host is a worker's own.
    pub inside: bool,
}

impl WorkerState {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.workers.iter().filter(|w| w.alive).map(|w| w.obj));
        out.extend(self.shared.iter().map(|w| w.obj));
    }

    pub fn has_messages(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }
}

// ---- structured clone hooks ----

/// File API §3.1, §4.1, §5: Blob/File metadata and FileList's shared graph edges.
pub fn host_serialize(vm: &mut Vm, o: ObjRef) -> Option<JsResult<bb_js::vm::clone::HostSerialization>> {
    let (class, _) = vm.host_data(&Value::Object(o))?;
    if class == C::ImageData as u32 {
        return Some(Ok(crate::canvas::serialize_image_data(vm, o)));
    }
    if let Some(r) = crate::canvas::serialize_bitmap(vm, o) {
        return Some(r.map(Into::into));
    }
    if class == C::FileList as u32 {
        let fields = vm.host_obj(o)?.slots.clone();
        return Some(Ok(bb_js::vm::clone::HostSerialization {
            data: HostSer { class, ..Default::default() },
            fields,
        }));
    }
    if let Some((bytes, ty, name)) = crate::blob::blob_data(vm, &Value::Object(o)) {
        let modified = vm.host_obj(o).and_then(|h| h.slots.get(3).cloned());
        let numbers = match modified {
            Some(Value::Number(n)) => vec![n],
            _ => Vec::new(),
        };
        let mut strings = vec![ty];
        strings.extend(name);
        return Some(Ok(HostSer { class, bytes, strings, numbers }.into()));
    }
    if let Some(g) = crate::geometry::serialize(vm, o, class) {
        return Some(Ok(g.into()));
    }
    if class == C::DOMException as u32 || class == C::QuotaExceededError as u32 {
        let slots = vm.host_obj(o).map(|h| h.slots.clone()).unwrap_or_default();
        let s = |v: Option<&Value>| match v {
            Some(Value::String(s)) => bb_js::vm::to_rust(s),
            _ => String::new(),
        };
        return Some(Ok(HostSer {
            class,
            strings: vec![s(slots.first()), s(slots.get(1))],
            // A QuotaExceededError's quota and requested (NaN: null).
            numbers: slots
                .iter()
                .skip(2)
                .map(|v| if let Value::Number(n) = v { *n } else { f64::NAN })
                .collect(),
            ..Default::default()
        }
        .into()));
    }
    None
}

pub fn host_deserialize(vm: &mut Vm, s: &HostSer) -> JsResult<Value> {
    let h = host(vm)?;
    if s.class == C::ImageData as u32 {
        return crate::canvas::deserialize_image_data(vm, s);
    }
    if s.class == C::ImageBitmap as u32 {
        return crate::canvas::deserialize_bitmap(vm, s);
    }
    if s.class == C::FileList as u32 {
        let selection = Rc::new(RefCell::new(bb_dom::SelectedFiles::default()));
        return Ok(Value::Object(crate::file_list::new_list(vm, &h, Vec::new(), selection)));
    }
    if s.class == C::Blob as u32 || s.class == C::File as u32 {
        let ty = s.strings.first().cloned().unwrap_or_default();
        let file = (s.class == C::File as u32).then(|| {
            (s.strings.get(1).cloned().unwrap_or_default(), s.numbers.first().copied().unwrap_or(0.0))
        });
        let o = crate::blob::new_blob(
            vm,
            &h,
            s.bytes.clone(),
            &ty,
            file.as_ref().map(|(n, m)| (n.as_str(), *m)),
            None,
        );
        return Ok(Value::Object(o));
    }
    if s.class == C::QuotaExceededError as u32 {
        let msg = s.strings.get(1).cloned().unwrap_or_default();
        let number = |i: usize| s.numbers.get(i).copied().filter(|n| !n.is_nan());
        return Ok(crate::exception::make_quota(vm, &msg, number(0), number(1)));
    }
    if s.class == C::DOMException as u32 {
        let name = s.strings.first().cloned().unwrap_or_default();
        let msg = s.strings.get(1).cloned().unwrap_or_default();
        return Ok(crate::exception::make(vm, &name, &msg));
    }
    if let Some(v) = crate::geometry::deserialize(vm, &h, s) {
        return Ok(v);
    }
    vm.type_error("that platform object can't be recreated here")
}

pub fn host_deserialize_fields(vm: &mut Vm, object: ObjRef, values: Vec<Value>) -> JsResult<()> {
    if vm.host_obj(object).is_some_and(|host| host.class == C::ImageData as u32) {
        return crate::canvas::deserialize_image_data_fields(vm, object, values);
    }
    if vm.host_obj(object).is_some_and(|host| host.class == C::FileList as u32) {
        return crate::file_list::replace(vm, object, values);
    }
    crate::exception::throw(vm, "DataCloneError", "unexpected platform object fields")
}

pub fn clone_error(vm: &mut Vm, msg: &str) -> Value {
    crate::exception::make(vm, "DataCloneError", msg)
}

/// A postMessage's second argument: a transfer list, or StructuredSerializeOptions.
pub fn transfer_arg(vm: &mut Vm, v: &Value) -> JsResult<Vec<ObjRef>> {
    let dict = matches!(v, Value::Object(_)) && !is_sequence(vm, v);
    transfer_list(vm, v, dict)
}

/// A transfer list from `transfer` (a sequence of ArrayBuffers) or an options dictionary's
/// `transfer` member.
fn transfer_list(vm: &mut Vm, v: &Value, dict: bool) -> JsResult<Vec<ObjRef>> {
    let seq = if dict { dict_get(vm, v, "transfer")? } else { v.clone() };
    if seq.is_nullish() {
        return Ok(Vec::new());
    }
    let Value::Object(o) = &seq else { return vm.type_error("the transfer list must be a sequence") };
    let key = PropKey::Sym(vm.realm.sym_iterator.clone());
    let f = vm.get(*o, &key)?;
    let items = crate::url::iter_values(vm, &seq, &f)?;
    let mut out = Vec::with_capacity(items.len());
    for i in items {
        match i {
            Value::Object(o) => out.push(o),
            _ => return vm.type_error("the transfer list holds a non-object"),
        }
    }
    Ok(out)
}

/// `structuredClone(value, { transfer })` (HTML §2.7.10).
pub fn structured_clone(vm: &mut Vm, c: NativeCall) -> R {
    // HTML §2.7.10: deserialize into this's relevant realm, not the realm of a
    // borrowed structuredClone function. WebIDL substitutes the current global
    // for an undefined/null receiver; arbitrary receivers are not global scopes.
    let current = host(vm)?;
    let this = vm.unwrap_window_proxy(&c.this);
    let target = if this.is_nullish() {
        current
    } else {
        let Value::Object(object) = this else { return vm.type_error("Illegal invocation") };
        let Some(target) = vm
            .global_realm(object)
            .and_then(|realm| vm.realm_host::<Host>(realm))
            .filter(|host| host.window.get() == Some(object))
        else {
            return vm.type_error("Illegal invocation: not a global scope");
        };
        target
    };
    if c.args.is_empty() {
        return vm.type_error("structuredClone needs a value");
    }
    let opts = c.arg(1);
    if !matches!(opts, Value::Undefined | Value::Null | Value::Object(_)) {
        return vm.type_error("the options must be an object");
    }
    let transfer = transfer_list(vm, &opts, true)?;
    let s = vm.structured_serialize(&c.arg(0), &transfer)?;
    let realm = target.frames.borrow().realm;
    vm.try_in_realm(realm, |vm| vm.structured_deserialize(s))
        .unwrap_or_else(|| vm.type_error("the destination realm is gone"))
}

// ---- MessageEvent (HTML §9.2) ----

/// A FrozenArray<MessagePort> of `ports` (WebIDL §3.2.33).
pub fn frozen_ports(vm: &mut Vm, ports: Vec<Value>) -> Value {
    let a = vm.new_array(ports);
    // A new ordinary array: freezing it can't fail.
    let _ = vm.set_integrity(a, true);
    Value::Object(a)
}

/// A `sequence<MessagePort>` argument as a FrozenArray: an iterable of MessagePorts.
pub fn ports_arg(vm: &mut Vm, v: &Value) -> JsResult<Value> {
    let Value::Object(o) = v else { return vm.type_error("ports must be a sequence") };
    let key = PropKey::Sym(vm.realm.sym_iterator.clone());
    let f = vm.get(*o, &key)?;
    if !vm.is_callable(&f) {
        return vm.type_error("ports must be a sequence");
    }
    let items = crate::url::iter_values(vm, v, &f)?;
    for i in &items {
        if !vm.host_data(i).is_some_and(|(k, _)| k == C::MessagePort as u32) {
            return vm.type_error("ports must hold MessagePorts");
        }
    }
    Ok(frozen_ports(vm, items))
}

/// A MessageEventSource (HTML §9.2.1): a WindowProxy, MessagePort or ServiceWorker.
fn is_message_event_source(vm: &Vm, v: &Value) -> bool {
    let Value::Object(o) = v else { return false };
    if vm.global_realm(*o).is_some() {
        return true;
    }
    match &vm.heap.obj(*o).kind {
        bb_js::vm::heap::Kind::Proxy(d) => d.window.is_some(),
        bb_js::vm::heap::Kind::Host(h) => {
            h.class == C::MessagePort as u32
                || h.class == C::ServiceWorker as u32
                || h.class == crate::frames::CROSS_ORIGIN_WINDOW
        }
        _ => false,
    }
}

pub fn setup_message_event(vm: &mut Vm, proto: ObjRef) {
    // HTML §9.2.1 initMessageEvent(): initialize like initEvent(), then set the attributes.
    crate::idl::op(vm, proto, "initMessageEvent", 1, |vm, c| {
        this_of(vm, &c.this, C::MessageEvent)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let ty = rstr(vm, &c.arg(0))?;
        let (bubbles, cancelable) = (vm.to_boolean(&c.arg(1)), vm.to_boolean(&c.arg(2)));
        let data = match c.arg(3) {
            Value::Undefined => Value::Null,
            v => v,
        };
        let origin = rstr(vm, &c.arg(4))?;
        let last_event_id = rstr(vm, &c.arg(5))?;
        let source = match c.arg(6) {
            Value::Undefined | Value::Null => Value::Null,
            v if is_message_event_source(vm, &v) => v,
            _ => return vm.type_error("source is not a WindowProxy, MessagePort or ServiceWorker"),
        };
        let ports = match c.arg(7) {
            Value::Undefined => frozen_ports(vm, Vec::new()),
            v => ports_arg(vm, &v)?,
        };
        // "If this's dispatch flag is set, then return" (DOM §2.5, as initEvent()).
        if crate::events::is_dispatching(vm, e) {
            return Ok(Value::Undefined);
        }
        crate::events::init_event(vm, e, &ty, bubbles, cancelable);
        for (k, v) in [
            ("data", data),
            ("origin", js(&origin)),
            (crate::origin::EVENT_ORIGIN, Value::Null),
            ("lastEventId", js(&last_event_id)),
            ("source", source),
            ("ports", ports),
        ] {
            crate::events::set_field(vm, e, k, v);
        }
        Ok(Value::Undefined)
    });
    for name in ["data", "origin", "lastEventId", "source", "ports"] {
        crate::idl::attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                this_of(vm, &c.this, C::MessageEvent)?;
                let Value::Object(e) = c.this else { return Ok(Value::Null) };
                let name = match crate::idl::callee_slots(vm, c.callee).first() {
                    Some(Value::String(s)) => bb_js::vm::to_rust(s),
                    _ => return Ok(Value::Null),
                };
                match crate::events::get_field(vm, e, &name) {
                    Some(v) => Ok(v),
                    // An event made without ports has an empty FrozenArray, the same each time.
                    None if name == "ports" => {
                        let ports = frozen_ports(vm, Vec::new());
                        crate::events::set_field(vm, e, "ports", ports.clone());
                        Ok(ports)
                    }
                    None => Ok(Value::Null),
                }
            },
            None,
            vec![js(name)],
        );
    }
}

/// A trusted MessageEvent `ty` carrying `data` (with `origin`), at `target`.
fn fire_message(
    vm: &mut Vm,
    h: &Host,
    target: Value,
    ty: &str,
    data: Value,
    origin: &str,
    source: Value,
) -> JsResult<()> {
    fire_message_full(vm, h, target, ty, data, origin, source, Vec::new())
}

/// A trusted MessageEvent `ty` carrying `data` sent from `origin`, at `target`.
pub fn fire_message_from(
    vm: &mut Vm,
    h: &Host,
    target: Value,
    ty: &str,
    data: Value,
    origin: &str,
) -> JsResult<()> {
    fire_message_full(vm, h, target, ty, data, origin, Value::Null, Vec::new())
}

/// A trusted MessageEvent `ty` carrying `data` and the transferred `ports`, at `target`.
pub fn fire_message_with_ports(
    vm: &mut Vm,
    h: &Host,
    target: Value,
    ty: &str,
    data: Value,
    ports: Vec<Value>,
) -> JsResult<()> {
    fire_message_full(vm, h, target, ty, data, "", Value::Null, ports)
}

/// Set a trusted message event's origin, `origin` in the form of `FrameOrigin::unique` (an
/// empty string: it has none).
pub(crate) fn set_event_origin(vm: &mut Vm, e: ObjRef, origin: &str) {
    let shown = if origin.starts_with("opaque-") { "null" } else { origin };
    crate::events::set_field(vm, e, "origin", js(shown));
    crate::events::set_field(vm, e, crate::origin::EVENT_ORIGIN, js(origin));
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fire_message_full(
    vm: &mut Vm,
    h: &Host,
    target: Value,
    ty: &str,
    data: Value,
    origin: &str,
    source: Value,
    ports: Vec<Value>,
) -> JsResult<()> {
    let e = crate::events::trusted_event(vm, h, C::MessageEvent, ty, false, false);
    crate::events::set_field(vm, e, "data", data);
    set_event_origin(vm, e, origin);
    crate::events::set_field(vm, e, "lastEventId", js(""));
    crate::events::set_field(vm, e, "source", source);
    // HTML §9.4 "message port post message steps": the MessagePorts among the
    // transferred objects (not streams or other transferables).
    let ports = message_ports(vm, ports);
    let ports = frozen_ports(vm, ports);
    crate::events::set_field(vm, e, "ports", ports);
    crate::events::dispatch(vm, h, e, target)?;
    Ok(())
}

// ---- window.postMessage (HTML §9.3.3) ----

pub fn window_post_message(vm: &mut Vm, c: NativeCall) -> R {
    // The function is the target window's; the code calling it is the sender's.
    let target = host(vm)?;
    let source = vm.realm_host::<Host>(vm.caller_realm).unwrap_or_else(|| target.clone());
    post_message(vm, &source, &target, &c.args)
}

/// HTML §9.3.3 "window post message steps": `source`'s code posts `args` to `target`.
pub fn post_message(vm: &mut Vm, source: &Rc<Host>, target: &Rc<Host>, args: &[Value]) -> R {
    if args.is_empty() {
        return vm.type_error("postMessage needs a message");
    }
    let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
    // postMessage(message, options) or postMessage(message, targetOrigin, transfer).
    let opt = arg(1);
    let (target_origin, transfer) = if matches!(opt, Value::Object(_)) && !is_sequence(vm, &opt) {
        let t = dict_get(vm, &opt, "targetOrigin")?;
        let t = if t.is_undefined() { "/".to_string() } else { rstr(vm, &t)? };
        (t, transfer_list(vm, &opt, true)?)
    } else if opt.is_undefined() {
        ("/".to_string(), Vec::new())
    } else {
        (rstr(vm, &opt)?, transfer_list(vm, &arg(2), false)?)
    };
    // Steps 2–4: the target origin ("/" is the sender's own).
    let own = crate::frames::origin(source);
    let target_now = crate::frames::origin(target);
    let wanted = match target_origin.as_str() {
        "*" => None,
        "/" => Some(own.clone()),
        t => match Url::parse(t) {
            Ok(u) => Some(crate::frames::FrameOrigin::of_url(&u)),
            Err(_) => return throw(vm, "SyntaxError", &format!("'{target_origin}' is not a valid origin")),
        },
    };
    let s = vm.structured_serialize(&arg(0), &transfer)?;
    if wanted.is_some_and(|w| !w.same(&target_now)) {
        // Serialized anyway (errors still throw), then dropped.
        return Ok(Value::Undefined);
    }
    let nav = source.frames.borrow().nav.clone();
    let w = target.window.get().map_or(Value::Undefined, Value::Object);
    target.tasks.borrow_mut().push_back(crate::host::Task::Message(w, Box::new(s), own.unique(), Some(nav)));
    Ok(Value::Undefined)
}

fn is_sequence(vm: &mut Vm, v: &Value) -> bool {
    let Value::Object(o) = v else { return false };
    let key = PropKey::Sym(vm.realm.sym_iterator.clone());
    vm.get(*o, &key).is_ok_and(|f| vm.is_callable(&f))
}

/// Deliver a posted message (the task window.postMessage queued).
pub fn deliver_window_message(
    vm: &mut Vm,
    h: &Rc<Host>,
    target: Value,
    s: Serialized,
    origin: &str,
    from: Option<Rc<crate::frames::Nav>>,
) -> JsResult<()> {
    // MessageEvent.source: the sender's WindowProxy as this window sees it.
    let source = match from.and_then(|n| n.host()) {
        Some(src) => crate::frames::proxy_for(vm, h, &src)?,
        None => Value::Null,
    };
    match vm.structured_deserialize_with_transfer(s) {
        Ok((data, ports)) => fire_message_full(vm, h, target, "message", data, origin, source, ports),
        Err(_) => fire_message(vm, h, target, "messageerror", Value::Null, origin, source),
    }
}

// ---- Worker (the parent's object, HTML §10.2.6) ----

pub fn worker_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Worker requires 'new'") };
    if c.args.is_empty() {
        return vm.type_error("Worker needs a script URL");
    }
    let script = Input::from_url(vm, &c.arg(0))?;
    let opts = c.arg(1);
    // WebIDL dictionary conversion visits members in lexicographic order,
    // including credentials even when a classic worker will not use it.
    let credentials = worker_credentials(vm, &opts)?;
    let name = match dict_get(vm, &opts, "name")? {
        Value::Undefined => String::new(),
        v => rstr(vm, &v)?,
    };
    let module = match dict_get(vm, &opts, "type")? {
        Value::Undefined => false,
        v => match rstr(vm, &v)?.as_str() {
            "classic" => false,
            "module" => true,
            other => return vm.type_error(&format!("'{other}' is not a WorkerType")),
        },
    };
    let h = host(vm)?;
    let href = compliant(vm, &h, Type::ScriptUrl, &script, "Worker constructor")?;
    let Some(url) = crate::host::encoding_parse_url(&h, h.main(), &href) else {
        return throw(vm, "SyntaxError", &format!("'{href}' is not a valid URL"));
    };
    // The script must be same origin (data: and blob: URLs too, the latter by their creator):
    // fetching it fails otherwise, with an error event (HTML §10.2.4 step 12).
    let own = creator_origin(&h);
    let same = url.scheme() == "data" || url.scheme() == "blob" || url.origin().same_origin(&own);
    // A blob URL's script is read now (its store is this thread's).
    let source = if url.scheme() == "blob" {
        let req = HttpRequest {
            method: "GET".into(),
            url: url.clone(),
            headers: Vec::new(),
            body: None,
            credentials: crate::net::credentials_for(&h, "same-origin"),
            allowed_origin: None,
            redirect: crate::net::RedirectMode::Follow,
            cache: crate::net::CacheMode::Default,
            referrer: None,
            referrer_policy: String::new(),
            keepalive: false,
            site_for_cookies: None,
        };
        match crate::blob::blob_fetch(vm, &h, &req) {
            Some(Ok(r)) => Some(Ok(String::from_utf8_lossy(&r.body).into_owned())),
            Some(Err(e)) => Some(Err(e)),
            None => None,
        }
    } else {
        None
    };
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::Worker),
    };
    let id = h.workers.borrow().workers.len() as u64;
    let o = vm.new_host_object(Some(proto), C::Worker as u32, id, false);
    let (to_tx, to_rx) = channel::<ToWorker>();
    let (from_tx, from_rx) = channel::<FromWorker>();
    let link =
        WorkerLink { tx: from_tx, wake: h.embedder.waker(), pending: h.workers.borrow().pending.clone() };
    let net = h.embedder.worker_net();
    let ua = h.embedder.user_agent();
    let origin_ms = h.embedder.time_origin_ms() + h.embedder.now_ms();
    let self_tx = to_tx.clone();
    let interrupt = Arc::new(AtomicBool::new(false));
    let blob_origin = (url.scheme() == "blob").then(|| crate::frames::origin(&h));
    let start = WorkerStart {
        url,
        source,
        name,
        module,
        credentials: crate::net::credentials_for(&h, if module { &credentials } else { "same-origin" }),
        creator_origin: own,
        policies: (**h.integrity_policies.borrow()).clone(),
        blob_origin,
        net,
        ua,
        origin_ms,
        rx: to_rx,
        self_tx,
        link: link.clone(),
        interrupt: interrupt.clone(),
        partition: h.embedder.storage_partition(),
        referrer: crate::net::client_referrer(&h),
        referrer_policy: crate::net::document_referrer_policy(&h).unwrap_or_default(),
        top_site: crate::net::site_for_cookies(&h),
    };
    let allowed = !refused(vm, &h, &start.url, "worker");
    let spawned = allowed && same && reserve_thread() && {
        let r = std::thread::Builder::new().name("bb-worker".into()).stack_size(64 << 20).spawn(move || {
            run_worker(start);
            release_thread();
        });
        if r.is_err() {
            release_thread();
        }
        r.is_ok()
    };
    h.workers.borrow_mut().workers.push(WorkerHandle {
        obj: o,
        tx: to_tx,
        rx: from_rx,
        alive: true,
        interrupt,
    });
    if !spawned {
        let why = match (allowed, same) {
            (false, _) => crate::violation::BLOCKED,
            (_, true) => "too many workers",
            _ => "a worker's script must be same origin",
        };
        link.send(FromWorker::LoadFailed(why.into()));
    }
    Ok(Value::Object(o))
}

/// Whether window or worker `h`'s policies refuse a worker of kind `destination` (CSP3 §6.1.16
/// worker-src) at `url`.
pub(crate) fn refused(vm: &mut Vm, h: &Host, url: &Url, destination: &str) -> bool {
    let request = crate::csp::Request::plain(url, destination, false);
    crate::violation::blocks_request(vm, h, url, &request)
}

pub(crate) fn worker_credentials(vm: &mut Vm, options: &Value) -> JsResult<String> {
    let credentials = match dict_get(vm, options, "credentials")? {
        Value::Undefined => "same-origin".to_string(),
        value => rstr(vm, &value)?,
    };
    if matches!(credentials.as_str(), "omit" | "same-origin" | "include") {
        Ok(credentials)
    } else {
        vm.type_error("invalid worker credentials mode")
    }
}

pub(crate) fn creator_origin(h: &Host) -> bb_url::Origin {
    match crate::frames::origin(h) {
        crate::frames::FrameOrigin::Tuple(origin) => origin,
        crate::frames::FrameOrigin::Opaque(_) => bb_url::Origin::Opaque,
    }
}

fn worker_this(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, usize)> {
    let (_, id) = this_of(vm, &c.this, C::Worker)?;
    Ok((host(vm)?, id as usize))
}

pub fn setup_worker(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "postMessage", 1, |vm, c| {
        if c.args.is_empty() {
            return vm.type_error("postMessage needs a message");
        }
        let dict = matches!(c.arg(1), Value::Object(_)) && !is_sequence(vm, &c.arg(1));
        let transfer = transfer_list(vm, &c.arg(1), dict)?;
        let (h, id) = worker_this(vm, &c)?;
        let s = vm.structured_serialize(&c.arg(0), &transfer)?;
        if let Some(w) = h.workers.borrow().workers.get(id).filter(|w| w.alive) {
            let _ = w.tx.send(ToWorker::Message(s));
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "terminate", 0, |vm, c| {
        let (h, id) = worker_this(vm, &c)?;
        if let Some(w) = h.workers.borrow_mut().workers.get_mut(id) {
            // HTML §10.2.4 "terminate a worker": abort the running script.
            w.interrupt.store(true, Ordering::SeqCst);
            let _ = w.tx.send(ToWorker::Terminate);
            w.alive = false;
        }
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["onmessage", "onmessageerror", "onerror"]);
}

/// Deliver what workers sent (the parent's event loop calls this); returns whether any.
pub fn poll(vm: &mut Vm, h: &Host) -> bool {
    let mut got: Vec<(ObjRef, FromWorker)> = Vec::new();
    {
        let mut st = h.workers.borrow_mut();
        let pending = st.pending.clone();
        for w in st.workers.iter_mut() {
            loop {
                match w.rx.try_recv() {
                    Ok(m) => {
                        pending.fetch_sub(1, Ordering::SeqCst);
                        if w.alive {
                            got.push((w.obj, m));
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        w.alive = false;
                        break;
                    }
                }
            }
        }
    }
    let any = !got.is_empty();
    for (o, m) in got {
        let r = match m {
            FromWorker::Message(s) => match vm.structured_deserialize_with_transfer(s) {
                Ok((data, ports)) => fire_message_with_ports(vm, h, Value::Object(o), "message", data, ports),
                Err(_) => fire_message(vm, h, Value::Object(o), "messageerror", Value::Null, "", Value::Null),
            },
            FromWorker::Error(msg) => {
                let e = crate::events::trusted_event(vm, h, C::ErrorEvent, "error", false, true);
                crate::events::set_field(vm, e, "message", js(&msg));
                crate::events::set_field(vm, e, "filename", js(""));
                crate::events::set_field(vm, e, "lineno", Value::Number(0.0));
                crate::events::set_field(vm, e, "colno", Value::Number(0.0));
                crate::events::set_field(vm, e, "error", Value::Null);
                match crate::events::dispatch(vm, h, e, Value::Object(o)) {
                    Ok(true) => {
                        h.console.borrow_mut().push(format!("{msg} (in a worker)"));
                        Ok(())
                    }
                    Ok(false) => Ok(()),
                    Err(e) => Err(e),
                }
            }
            FromWorker::LoadFailed(why) => {
                log::info!("a worker's script couldn't load: {why}");
                crate::events::fire(vm, h, Value::Object(o), "error", false, false).map(|_| ())
            }
            FromWorker::Console(lines) => {
                h.console.borrow_mut().extend(lines.into_iter().map(|l| format!("[worker] {l}")));
                Ok(())
            }
            FromWorker::Refused(r) => {
                crate::violation::refused(vm, h, r);
                Ok(())
            }
            FromWorker::Closed => {
                if let Some(w) = h.workers.borrow_mut().workers.iter_mut().find(|w| w.obj == o) {
                    w.alive = false;
                }
                Ok(())
            }
        };
        if let Err(e) = r {
            if vm.terminated {
                return any;
            }
            crate::events::report_exception(vm, e);
        }
        vm.run_jobs();
    }
    any
}

/// An exception the worker's own handlers didn't take: it goes to the Worker object.
pub fn unhandled_error(h: &Host, msg: &str) {
    if let Some(l) = &h.workers.borrow().link {
        l.send(FromWorker::Error(format!("Uncaught {msg}")));
    }
}

// ---- the worker's side ----

struct WorkerStart {
    url: Url,
    source: Option<Result<String, String>>,
    name: String,
    module: bool,
    credentials: crate::net::Credentials,
    creator_origin: bb_url::Origin,
    policies: crate::integrity_policy::Policies,
    /// A blob: URL worker's origin: its creator's (HTML §10.2.4 "run a worker" step 13:
    /// the blob URL entry's environment's origin), an opaque one keeping its identity.
    blob_origin: Option<crate::frames::FrameOrigin>,
    net: Option<Arc<dyn WorkerNet>>,
    ua: String,
    origin_ms: f64,
    rx: Receiver<ToWorker>,
    self_tx: Sender<ToWorker>,
    link: WorkerLink,
    interrupt: Arc<AtomicBool>,
    partition: String,
    /// The creator's referrer and referrer policy for the entry script request.
    referrer: Option<Url>,
    referrer_policy: String,
    /// The creator's site for cookies (its top-level site).
    top_site: Option<Url>,
}

type FetchCompletion = (u64, Result<HttpResponse, String>);

/// A worker thread's embedder: its clock, the network through the parent's client, and a
/// waker that posts to its own queue.
pub(crate) struct WorkerEmbedder {
    net: Option<Arc<dyn WorkerNet>>,
    start: Instant,
    /// `WorkerNet::clock_rate`.
    rate: f64,
    /// Milliseconds added to the slowed clock: time the worker spent waiting only on its
    /// WebSockets' network, which counts in full (see [`WorkerEmbedder::network_wait`]).
    network_ms: std::cell::Cell<f64>,
    origin_ms: f64,
    ua: String,
    wake: Waker,
    origin: bb_url::Origin,
    script_credentials: crate::net::Credentials,
    fetch_tx: Sender<FetchCompletion>,
    fetch_rx: std::cell::RefCell<Receiver<FetchCompletion>>,
    /// The storage partition of the worker's owner (or its registration's).
    partition: String,
    /// The referrer and referrer policy of its script requests: the creator's for the
    /// entry script, then the worker's own URL and policy (HTML §10.2.4 "run a worker").
    referrer: std::cell::RefCell<(Option<Url>, String)>,
    /// The site for cookies of its script requests: the creator's top-level site.
    top_site: std::cell::RefCell<Option<Url>>,
}

/// Referrer Policy §8.1 "parse a referrer policy from a Referrer-Policy header": the last
/// recognized token.
pub(crate) fn referrer_policy_header(headers: &[(String, String)]) -> Option<String> {
    let mut policy = None;
    for (_, v) in headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("referrer-policy")) {
        for token in v.split(',').map(|t| t.trim().to_ascii_lowercase()) {
            if bb_url::referrer::Policy::parse(&token).is_some() && !token.is_empty() {
                policy = Some(token);
            }
        }
    }
    policy
}

type Headers = Vec<(String, String)>;

impl WorkerEmbedder {
    pub(crate) fn new(
        net: Option<Arc<dyn WorkerNet>>,
        origin_ms: f64,
        ua: String,
        wake: Waker,
        origin: bb_url::Origin,
        script_credentials: crate::net::Credentials,
    ) -> Self {
        let (fetch_tx, fetch_rx) = channel();
        let rate = net.as_ref().map_or(1.0, |n| n.clock_rate());
        WorkerEmbedder {
            net,
            start: Instant::now(),
            rate,
            network_ms: std::cell::Cell::new(0.0),
            origin_ms,
            ua,
            wake,
            origin,
            script_credentials,
            fetch_tx,
            fetch_rx: std::cell::RefCell::new(fetch_rx),
            partition: String::new(),
            referrer: std::cell::RefCell::new((None, String::new())),
            top_site: std::cell::RefCell::new(None),
        }
    }

    /// Set the site for cookies of its script requests.
    /// The worker waited `d` of real time with nothing to do but wait for its WebSockets'
    /// network. A clock rate below 1 stands for a slower machine (a test runner's
    /// multiplier) and slows computing, not servers, so such a wait counts in full, as the
    /// WPT runner counts a page's.
    pub(crate) fn network_wait(&self, d: Duration) {
        if self.rate < 1.0 {
            self.network_ms.set(self.network_ms.get() + d.as_secs_f64() * 1000.0 * (1.0 - self.rate));
        }
    }

    pub(crate) fn set_top_site(&self, site: Option<Url>) {
        *self.top_site.borrow_mut() = site;
    }

    /// Set the referrer and referrer policy of the script requests that follow.
    pub(crate) fn set_referrer(&self, referrer: Option<Url>, policy: String) {
        *self.referrer.borrow_mut() = (referrer, policy);
    }

    /// A worker's storage key is its owner's (HTML §10.2.4 "run a worker"): the worker
    /// uses this storage partition.
    pub(crate) fn with_partition(mut self, partition: String) -> Self {
        self.partition = partition;
        self
    }

    /// HTML §8.1.4.2: both classic and module worker entry scripts use
    /// same-origin mode, unlike imported scripts. Keep the creator's origin
    /// across redirects instead of silently treating a destination as client.
    /// The source, the response's URL (after redirects; the request's fragment carries
    /// over when the final URL has none, as Fetch's redirects keep it) and its response's
    /// headers.
    pub(crate) fn fetch_worker_script(
        &self,
        url: &Url,
        credentials: crate::net::Credentials,
    ) -> Result<(String, Url, Headers), String> {
        self.script_request(url, credentials, Some(self.origin.clone()))
    }

    fn script_request(
        &self,
        url: &Url,
        credentials: crate::net::Credentials,
        allowed_origin: Option<bb_url::Origin>,
    ) -> Result<(String, Url, Headers), String> {
        let (referrer, referrer_policy) = self.referrer.borrow().clone();
        let request = HttpRequest {
            method: "GET".into(),
            url: url.clone(),
            headers: Vec::new(),
            body: None,
            credentials,
            allowed_origin: allowed_origin.clone(),
            redirect: crate::net::RedirectMode::Follow,
            cache: crate::net::CacheMode::Default,
            referrer,
            referrer_policy,
            keepalive: false,
            site_for_cookies: self.top_site.borrow().clone(),
        };
        let response = self.fetch_sync(request)?;
        if !(200..300).contains(&response.status) {
            return Err(format!("HTTP {}", response.status));
        }
        if let Some(e) = &response.body_error {
            return Err(e.clone());
        }
        // Embedders must enforce this before every hop; also reject a
        // disallowed final URL before any source can execute.
        if url.scheme() != "data"
            && allowed_origin.is_some_and(|origin| !origin.same_origin(&response.url.origin()))
        {
            return Err("cross-origin worker entry script".into());
        }
        let mut final_url = response.url.clone();
        if final_url.href_without_fragment() == url.href_without_fragment() || final_url.fragment().is_none()
        {
            final_url.set_fragment(url.fragment());
        }
        Ok((String::from_utf8_lossy(&response.body).into_owned(), final_url, response.headers))
    }
}

impl Embedder for WorkerEmbedder {
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        match &self.net {
            Some(net) => net.same_site(a, b),
            None => a.scheme() == b.scheme() && a.hostname() == b.hostname(),
        }
    }
    fn fetch_script(&self, url: &Url) -> Result<String, String> {
        // HTML §8.1.4.2: module descendants inherit the graph's credentials
        // option. Classic importScripts uses a new request's same-origin
        // credentials default, not WorkerOptions.credentials.
        self.script_request(url, self.script_credentials.clone(), None).map(|(src, _, _)| src)
    }
    fn fetch_script_response(&self, url: &Url) -> Result<(String, Option<HttpResponse>), String> {
        let (source, end, headers) = self.script_request(url, self.script_credentials.clone(), None)?;
        let response = HttpResponse {
            url: end,
            status: 200,
            status_text: "OK".into(),
            headers,
            body: source.as_bytes().to_vec(),
            body_error: None,
            timing: None,
        };
        Ok((source, Some(response)))
    }
    fn now_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0 * self.rate + self.network_ms.get()
    }
    fn time_origin_ms(&self) -> f64 {
        self.origin_ms
    }
    fn user_agent(&self) -> String {
        self.ua.clone()
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        match &self.net {
            Some(n) => n.fetch(req),
            None => Err("no network in this worker".into()),
        }
    }
    fn start_fetch(&self, id: u64, req: HttpRequest) -> bool {
        let Some(net) = self.net.clone() else { return false };
        let (tx, wake) = (self.fetch_tx.clone(), self.wake.clone());
        // HTML §10.2.3 / Fetch §2.2.5: the request owns its transport, not the
        // worker VM. In particular, closing the worker cannot discard a
        // keepalive request merely because its completion receiver is gone.
        std::thread::Builder::new()
            .name("bb-worker-fetch".into())
            .spawn(move || {
                let result = net.fetch(req);
                let _ = tx.send((id, result));
                wake();
            })
            .is_ok()
    }
    fn poll_fetches(&self) -> Vec<FetchCompletion> {
        self.fetch_rx.borrow().try_iter().collect()
    }
    fn worker_net(&self) -> Option<Arc<dyn WorkerNet>> {
        self.net.clone()
    }
    fn storage_partition(&self) -> String {
        self.partition.clone()
    }
    fn waker(&self) -> Option<Waker> {
        Some(self.wake.clone())
    }
}

/// The time between a worker's animation frames.
const FRAME_MS: f64 = 1000.0 / 60.0;

fn run_worker(s: WorkerStart) {
    let self_tx = std::sync::Mutex::new(s.self_tx);
    let wake: Waker = Arc::new(move || {
        if let Ok(tx) = self_tx.lock() {
            let _ = tx.send(ToWorker::Wake);
        }
    });
    let script_credentials =
        if s.module { s.credentials.clone() } else { crate::net::Credentials::SameOrigin(s.url.origin()) };
    let emb = Rc::new(
        WorkerEmbedder::new(s.net, s.origin_ms, s.ua, wake, s.creator_origin, script_credentials)
            .with_partition(s.partition),
    );
    // HTML §10.2.4 "run a worker" step 12: fetch the script; the worker global scope's URL
    // is the response's URL (after redirects).
    emb.set_referrer(s.referrer.clone(), s.referrer_policy.clone());
    emb.set_top_site(s.top_site.clone());
    let fetched = match s.source {
        Some(r) => r.map(|src| (src, s.url.clone(), Vec::new())),
        None => emb.fetch_worker_script(&s.url, s.credentials),
    };
    let link = s.link.clone();
    let creator = Creator::new(&s.policies, "worker", move |r| {
        link.send(FromWorker::Refused(r));
    });
    let (src, url, headers) = match fetched {
        Ok((_, url, _)) if creator.refuses_end(&s.url, &url) => {
            s.link.send(FromWorker::LoadFailed(crate::violation::BLOCKED.into()));
            return;
        }
        Ok(t) => t,
        Err(e) => {
            s.link.send(FromWorker::LoadFailed(e));
            return;
        }
    };
    // Its policy container: the response's Referrer-Policy; its scripts' referrer: itself.
    let policy = referrer_policy_header(&headers);
    let worker_policy = policy.clone().unwrap_or_default();
    emb.set_referrer(Some(url.clone()), worker_policy.clone());
    let mut w = crate::Window::new_worker(url.clone(), emb.clone(), &s.name);
    *w.host.worker_top_site.borrow_mut() = s.top_site.clone();
    *w.host.header_referrer_policy.borrow_mut() = policy;
    if let Some(origin) = s.blob_origin {
        w.host.frames.borrow_mut().origin = origin;
    }
    let local = matches!(s.url.scheme(), "blob" | "data");
    crate::integrity_policy::declare_worker(&w.host, (!local).then_some(&headers), s.policies);
    w.vm.interrupt = Some(s.interrupt.clone());
    w.host.workers.borrow_mut().link = Some(s.link.clone());
    if s.module {
        // A module worker: its script is a module (with static imports through the loader).
        w.host.workers.borrow_mut().module = true;
        // The entry module graph's static imports inherit the top-level fetch's options:
        // the creator's referrer policy, with the worker script as referrer. Dynamic
        // imports (fetched in later tasks) use the worker's own policy.
        emb.set_referrer(Some(url.clone()), s.referrer_policy.clone());
        w.host.csp.borrow_mut().creator = Some(creator);
        let graph = w.prepare_worker_module(&src, &url.href());
        emb.set_referrer(Some(url.clone()), worker_policy);
        match graph {
            Some(id) => w.run_worker_module(id),
            None => {
                s.link.send(FromWorker::LoadFailed("its module graph couldn't load".into()));
                return;
            }
        }
    } else {
        w.run_script(&src);
    }
    let mut last_frame = f64::NEG_INFINITY;
    loop {
        if s.interrupt.load(Ordering::SeqCst) {
            break;
        }
        w.run_tasks();
        // HTML §10.2.4 step "event loop": a dedicated worker's animation frame callbacks run
        // at the page's rate.
        if w.has_animation_frames() && emb.now_ms() - last_frame >= FRAME_MS && !w.host.closing.get() {
            last_frame = emb.now_ms();
            w.run_animation_frames();
        }
        let lines = w.take_console();
        if !lines.is_empty() {
            s.link.send(FromWorker::Console(lines));
        }
        if w.host.closing.get() {
            break;
        }
        // Pending asynchronous I/O is not runnable work. Its completion posts
        // ToWorker::Wake; polling it with zero timeout would spin the worker.
        let wait = if !w.host.tasks.borrow().is_empty() || crate::idb::has_work(&w.host) {
            Some(Duration::ZERO)
        } else {
            let frame = w.has_animation_frames().then_some(last_frame + FRAME_MS);
            let due = [w.next_timer_due(), frame].into_iter().flatten().reduce(f64::min);
            due.map(|due| Duration::from_secs_f64(((due - emb.now_ms()).max(0.0)) / 1000.0))
        };
        let network_only = crate::websocket::awaiting_network(&w.host) && !w.has_live_workers()
            || crate::eventsource::awaiting_network(&w.host) && !w.has_live_workers();
        let waited = Instant::now();
        let msg = match wait {
            None => s.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(d) => s.rx.recv_timeout(d),
        };
        if network_only {
            emb.network_wait(waited.elapsed());
        }
        match msg {
            Ok(ToWorker::Message(m)) => w.deliver_message(m),
            Ok(ToWorker::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Ok(ToWorker::Terminate) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    s.link.send(FromWorker::Closed);
}

/// Install the DedicatedWorkerGlobalScope members (HTML §10.2.1.2) on global `g`.
pub fn setup_worker_global(vm: &mut Vm, g: ObjRef) {
    op(vm, g, "postMessage", 1, |vm, c| {
        if c.args.is_empty() {
            return vm.type_error("postMessage needs a message");
        }
        let dict = matches!(c.arg(1), Value::Object(_)) && !is_sequence(vm, &c.arg(1));
        let transfer = transfer_list(vm, &c.arg(1), dict)?;
        let s = vm.structured_serialize(&c.arg(0), &transfer)?;
        let h = host(vm)?;
        if let Some(l) = &h.workers.borrow().link {
            l.send(FromWorker::Message(s));
        }
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, g, &["onmessage", "onmessageerror"]);
    setup_name_and_close(vm, g);
    crate::window::setup_animation_frames(vm, g);
    setup_global_common(vm, g);
}

/// Install the SharedWorkerGlobalScope members (HTML §10.2.1.3) on global `g`.
pub fn setup_shared_worker_global(vm: &mut Vm, g: ObjRef) {
    crate::events::setup_named_handlers(vm, g, &["onconnect"]);
    setup_name_and_close(vm, g);
    setup_global_common(vm, g);
}

/// Install the ServiceWorkerGlobalScope members (Service Workers §4.1) on global `g`.
pub fn setup_service_worker_global(vm: &mut Vm, g: ObjRef) {
    crate::service_worker::setup_global(vm, g);
    setup_global_common(vm, g);
}

/// The members DedicatedWorkerGlobalScope and SharedWorkerGlobalScope both have (a service
/// worker has neither): `name` and close().
fn setup_name_and_close(vm: &mut Vm, g: ObjRef) {
    // [Replaceable]: see `finish_worker_scope`.
    attr(
        vm,
        g,
        "name",
        |vm, _| {
            let h = host(vm)?;
            let n = h.workers.borrow().name.clone();
            Ok(js(&n))
        },
        None,
    );
    // HTML §10.2.3 close(): discard the queued tasks, and stop.
    op(vm, g, "close", 0, |vm, _| {
        let h = host(vm)?;
        h.closing.set(true);
        h.tasks.borrow_mut().clear();
        h.timers.borrow_mut().clear();
        Ok(Value::Undefined)
    });
}

/// WorkerGlobalScope's members (HTML §10.2.1.1, §10.3), on its prototype.
fn setup_global_common(vm: &mut Vm, g: ObjRef) {
    let Ok(h) = host(vm) else { return };
    let common = h.proto(C::WorkerGlobalScope);
    crate::fonts::setup_worker_global(vm, common);
    // HTML §10.2.1.1: WorkerGlobalScope's common event handler attributes,
    // shared by dedicated and shared workers, are real event listeners.
    crate::events::setup_named_handlers(
        vm,
        common,
        &[
            "onerror",
            "onlanguagechange",
            "onoffline",
            "ononline",
            "onrejectionhandled",
            "onunhandledrejection",
        ],
    );
    attr(
        vm,
        common,
        "self",
        |vm, _| {
            let h = host(vm)?;
            Ok(h.window.get().map_or(Value::Undefined, Value::Object))
        },
        None,
    );
    // HTML §10.3.4 importScripts(...urls): fetch and run each, in order.
    let import_scripts = op(vm, common, "importScripts", 0, |vm, c| {
        let h = host(vm)?;
        // HTML §10.3.4 step 1: module workers can't importScripts.
        if h.workers.borrow().module {
            return vm.type_error("importScripts() can't be used in a module worker");
        }
        let base = h.url.borrow().clone();
        let mut scripts = Vec::with_capacity(c.args.len());
        for a in &c.args {
            scripts.push(Input::from_url(vm, a)?);
        }
        let mut hrefs = Vec::with_capacity(scripts.len());
        for s in &scripts {
            hrefs.push(compliant(vm, &h, Type::ScriptUrl, s, "WorkerGlobalScope importScripts")?);
        }
        let mut urls = Vec::with_capacity(hrefs.len());
        for s in hrefs {
            match Url::parse_with_base(&s, Some(&base)) {
                Ok(u) => urls.push(u),
                Err(_) => return throw(vm, "SyntaxError", &format!("'{s}' is not a valid URL")),
            }
        }
        for u in urls {
            // A service worker's imported scripts come from its stored script resources.
            let fetched = match crate::service_worker::import_script(&h, &u) {
                Some(crate::service_worker::Import::Stored(src)) => Ok((src, u.clone())),
                Some(crate::service_worker::Import::Error(e)) => Err(e),
                Some(crate::service_worker::Import::Fetch(cache)) => {
                    let r = fetch_imported_script(vm, &h, &u, cache);
                    if let Ok((src, _)) = &r {
                        crate::service_worker::store_import(&h, &u, src);
                    }
                    r
                }
                None => fetch_imported_script(vm, &h, &u, crate::net::CacheMode::Default),
            };
            let (src, final_url) = match fetched {
                Ok(s) => s,
                Err(e) => return throw(vm, "NetworkError", &format!("couldn't load {}: {e}", u.href())),
            };
            // HTML "import scripts into worker global scope" step 8.2.2: a no-cors script
            // from another origin (after redirects) has muted errors, so whatever it throws
            // (a parse error too) becomes a NetworkError, without its details.
            let own = crate::frames::FrameOrigin::of_url(&h.url.borrow());
            let muted = !matches!(final_url.scheme(), "data" | "blob")
                && !crate::frames::FrameOrigin::of_url(&final_url).same(&own);
            match vm.run_script_at(&src, Some(&u.href())) {
                Err(_) if muted && !vm.terminated => {
                    return throw(vm, "NetworkError", &format!("the script at {} threw", u.href()));
                }
                r => {
                    r?;
                }
            }
        }
        Ok(Value::Undefined)
    });
    // It holds only Rust values (URLs, sources) while the imported scripts run, so the
    // collector may run inside them: tests and libraries usually run all their work from an
    // imported script, and without this nothing it allocates could be freed until it ends.
    if let bb_js::vm::heap::Kind::Native(n) = &mut vm.heap.obj_mut(import_scripts).kind {
        n.gc_safe = true;
    }
    // bb-js's shell `print` isn't a web API.
    vm.heap.obj_mut(g).props.remove(&PropKey::lit("print"));
    for (name, class) in [("location", C::WorkerLocation), ("navigator", C::WorkerNavigator)] {
        let o = vm.new_host_object(Some(h.proto(class)), class as u32, 0, false);
        attr_with(
            vm,
            common,
            name,
            |vm, c| Ok(crate::idl::callee_slots(vm, c.callee).first().cloned().unwrap_or_default()),
            None,
            vec![Value::Object(o)],
        );
    }
    crate::window::setup_global_scope(vm, g, common);
    crate::window::finish_worker_scope(vm, g, common);
}

/// HTML §8.1.3.2 "fetch a classic worker-imported script": a same-origin-credentials GET
/// whose response must be ok and have a JavaScript MIME type (data: and blob: URLs too),
/// decoded as UTF-8.
fn fetch_imported_script(
    vm: &mut Vm,
    h: &Host,
    url: &Url,
    cache: crate::net::CacheMode,
) -> Result<(String, Url), String> {
    let req = HttpRequest {
        method: "GET".into(),
        url: url.clone(),
        headers: Vec::new(),
        body: None,
        credentials: crate::net::credentials_for(h, "same-origin"),
        allowed_origin: None,
        redirect: crate::net::RedirectMode::Follow,
        cache,
        referrer: None,
        referrer_policy: String::new(),
        keepalive: false,
        site_for_cookies: crate::net::site_for_cookies(h),
    };
    let policy = |url, redirected| crate::csp::Request::plain(url, "script", redirected);
    if crate::violation::blocks_request(vm, h, url, &policy(url, false)) {
        return Err(crate::violation::BLOCKED.into());
    }
    let response = match crate::blob::blob_fetch(vm, h, &req) {
        Some(r) => r?,
        None => h.embedder.fetch_sync(req)?,
    };
    if response.url.href_without_fragment() != url.href_without_fragment()
        && crate::violation::blocks_request(vm, h, url, &policy(&response.url, true))
    {
        return Err(crate::violation::BLOCKED.into());
    }
    if !(200..300).contains(&response.status) {
        return Err(format!("HTTP {}", response.status));
    }
    if let Some(e) = &response.body_error {
        return Err(e.clone());
    }
    let content_type = response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    if !crate::service_worker::javascript_mime(content_type) {
        return Err(format!("'{content_type}' is not a JavaScript MIME type"));
    }
    Ok((String::from_utf8_lossy(&response.body).into_owned(), response.url))
}

/// WorkerLocation (HTML §10.3.2): the parts of the worker's URL, which never changes.
pub fn setup_location(vm: &mut Vm, proto: ObjRef) {
    const PARTS: &[(&str, fn(&Url) -> String)] = &[
        ("href", |u| u.href()),
        ("origin", |u| u.origin().serialize()),
        ("protocol", |u| format!("{}:", u.scheme())),
        ("host", |u| u.host_with_port()),
        ("hostname", |u| u.hostname()),
        ("port", |u| u.port().map(|p| p.to_string()).unwrap_or_default()),
        ("pathname", |u| u.pathname()),
        ("search", |u| u.search()),
        ("hash", |u| u.hash()),
    ];
    for (i, (name, _)) in PARTS.iter().enumerate() {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                this_of(vm, &c.this, C::WorkerLocation)?;
                let i = match crate::idl::callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                let v = (PARTS[i.min(PARTS.len() - 1)].1)(&host(vm)?.url.borrow());
                Ok(js(&v))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    op(vm, proto, "toString", 0, |vm, c| {
        this_of(vm, &c.this, C::WorkerLocation)?;
        let v = host(vm)?.url.borrow().href();
        Ok(js(&v))
    });
}

impl crate::Window {
    /// Deliver a message from the parent (a task on the worker's port message queue).
    pub fn deliver_message(&mut self, s: Serialized) {
        let h = self.host.clone();
        let g = h.window.get().map_or(Value::Undefined, Value::Object);
        self.vm.terminated = false;
        self.vm.fuel = Some(crate::SCRIPT_FUEL);
        let r = match self.vm.structured_deserialize_with_transfer(s) {
            Ok((data, ports)) => fire_message_with_ports(&mut self.vm, &h, g, "message", data, ports),
            Err(_) => fire_message(&mut self.vm, &h, g, "messageerror", Value::Null, "", Value::Null),
        };
        if let Err(e) = r {
            if !self.vm.terminated {
                crate::events::report_exception(&mut self.vm, e);
            }
        }
        self.vm.terminated = false;
        self.vm.run_jobs();
    }
}

/// The MessagePorts among a message's transferred objects (HTML §9.4.4: an event's
/// `ports` holds only those, not streams or other transferables).
pub(crate) fn message_ports(vm: &Vm, transferred: Vec<Value>) -> Vec<Value> {
    transferred
        .into_iter()
        .filter(|p| matches!(vm.host_data(p), Some((c, _)) if c == C::MessagePort as u32))
        .collect()
}
