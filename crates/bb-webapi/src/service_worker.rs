//! Service workers (W3C Service Workers: §2 Model, §3 Client Context, §4 Execution Context,
//! Appendix A Algorithms).
//!
//! Registrations live in a process-wide manager, keyed by storage key (the client's origin
//! plus the embedder's storage partition, so private windows and separate profiles don't
//! share them) and scope URL. Each service worker runs on its own thread with its own VM
//! and a ServiceWorkerGlobalScope. The registering thread only validates and schedules: the
//! worker's thread fetches the script (the Update algorithm), runs it, and drives Install
//! and Activate, waiting for `waitUntil` promises. Clients (windows that used
//! `navigator.serviceWorker`) hear about job results, registration and worker state
//! changes, `updatefound` and messages through a channel each, so every change reaches
//! their ServiceWorker and ServiceWorkerRegistration objects in a task.
//!
//! An idle worker (no events for [`IDLE`]) stops; a later event starts it again from its
//! stored scripts (Run Service Worker), without another install. A worker whose storage key
//! has no client left stops at once, its running script interrupted.
//!
//! Not implemented yet: fetch interception (FetchEvent, so no document is controlled by
//! navigation; `clients.claim()` is the only way to a controller), the Cache API,
//! navigation preload, soft updates on navigation, WindowClient `navigate()`/`focus()`
//! (they reject), and persisting registrations across restarts. Clients are the windows
//! that touched `navigator.serviceWorker`.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use bb_js::vm::clone::Serialized;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::host::{dict_get, host, js, rstr, this_of, Embedder, Host};
use crate::idl::{attr, attr_with, callee_slots, op};
use crate::worker::{Waker, WorkerNet};

type R = JsResult<Value>;

/// How long a service worker with nothing to do keeps running.
const IDLE: Duration = Duration::from_secs(30);
/// How long Install or Activate waits for its `waitUntil` promises.
const EXTEND_LIMIT: Duration = Duration::from_secs(300);

/// A service worker's state (§3.1.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Parsed,
    Installing,
    Installed,
    Activating,
    Activated,
    Redundant,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Parsed => "parsed",
            State::Installing => "installing",
            State::Installed => "installed",
            State::Activating => "activating",
            State::Activated => "activated",
            State::Redundant => "redundant",
        }
    }
}

/// What a client knows of a service worker.
#[derive(Clone, Debug)]
pub struct WorkerInfo {
    pub id: u64,
    pub script_url: String,
    pub state: State,
}

/// What a client knows of a registration.
#[derive(Clone, Debug)]
pub struct RegInfo {
    pub id: u64,
    pub scope: String,
    pub update_via_cache: String,
    pub installing: Option<WorkerInfo>,
    pub waiting: Option<WorkerInfo>,
    pub active: Option<WorkerInfo>,
}

/// Messages to a client's event loop.
pub enum ToClient {
    /// A job's result (Resolve/Reject Job Promise): the registration, or an exception
    /// (its DOMException name, or "TypeError").
    Job {
        job: u64,
        result: Result<RegInfo, (String, String)>,
    },
    /// unregister()'s result.
    JobBool {
        job: u64,
        value: bool,
    },
    /// Update Registration State.
    Registration(RegInfo),
    /// Update Worker State.
    WorkerState(WorkerInfo),
    UpdateFound(u64),
    /// Client.postMessage from a service worker.
    Message {
        from: WorkerInfo,
        origin: String,
        data: Serialized,
    },
    /// Notify Controller Change.
    Controller(Option<WorkerInfo>),
}

/// The way to a client's event loop.
#[derive(Clone)]
struct ClientLink {
    tx: Sender<ToClient>,
    wake: Option<Waker>,
    pending: Arc<AtomicUsize>,
}

impl ClientLink {
    fn send(&self, m: ToClient) -> bool {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(m).is_err() {
            crate::port::uncount(&self.pending);
            return false;
        }
        if let Some(w) = &self.wake {
            w();
        }
        true
    }
}

/// What a service worker knows of the client that sent it a message.
#[derive(Clone, Debug)]
pub struct ClientInfo {
    pub id: String,
    pub url: String,
    pub frame_type: &'static str,
}

/// Messages to a service worker's thread.
enum ToSw {
    Message { data: Serialized, from: ClientInfo },
    Wake,
    Terminate,
}

// ---- the process-wide state ----

struct Reg {
    id: u64,
    key: String,
    scope: String,
    update_via_cache: String,
    installing: Option<u64>,
    waiting: Option<u64>,
    active: Option<u64>,
}

struct WorkerRec {
    id: u64,
    reg: u64,
    key: String,
    script_url: String,
    module: bool,
    state: State,
    /// The script resource map: main script, then imported scripts (URL, source).
    scripts: Vec<(String, String)>,
    skip_waiting: bool,
    /// The running thread's queue.
    running: Option<Sender<ToSw>>,
    /// Aborts the running thread's script (its VM's interrupt flag).
    interrupt: Option<Arc<AtomicBool>>,
    /// The network and identity the worker's thread uses.
    net: Option<Arc<dyn WorkerNet>>,
    ua: String,
    origin: bb_url::Origin,
}

struct ClientRec {
    id: String,
    key: String,
    url: String,
    frame_type: &'static str,
    link: ClientLink,
    owner: Weak<()>,
    /// The service worker controlling it (its active service worker).
    controller: Option<u64>,
}

#[derive(Default)]
struct Manager {
    regs: Vec<Reg>,
    workers: Vec<WorkerRec>,
    clients: Vec<ClientRec>,
    /// The job queues (Schedule Job): per (storage key, scope), the jobs waiting behind
    /// the running one. A queue exists while a job of its scope runs.
    queues: Vec<((String, String), VecDeque<JobReq>)>,
}

static MANAGER: Mutex<Manager> =
    Mutex::new(Manager { regs: Vec::new(), workers: Vec::new(), clients: Vec::new(), queues: Vec::new() });
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::SeqCst)
}

fn lock() -> std::sync::MutexGuard<'static, Manager> {
    MANAGER.lock().unwrap_or_else(|e| e.into_inner())
}

impl Manager {
    fn worker(&self, id: u64) -> Option<&WorkerRec> {
        self.workers.iter().find(|w| w.id == id)
    }
    fn worker_mut(&mut self, id: u64) -> Option<&mut WorkerRec> {
        self.workers.iter_mut().find(|w| w.id == id)
    }
    fn reg(&self, id: u64) -> Option<&Reg> {
        self.regs.iter().find(|r| r.id == id)
    }
    fn reg_mut(&mut self, id: u64) -> Option<&mut Reg> {
        self.regs.iter_mut().find(|r| r.id == id)
    }
    fn worker_info(&self, id: Option<u64>) -> Option<WorkerInfo> {
        let w = self.worker(id?)?;
        Some(WorkerInfo { id: w.id, script_url: w.script_url.clone(), state: w.state })
    }
    fn reg_info(&self, r: &Reg) -> RegInfo {
        RegInfo {
            id: r.id,
            scope: r.scope.clone(),
            update_via_cache: r.update_via_cache.clone(),
            installing: self.worker_info(r.installing),
            waiting: self.worker_info(r.waiting),
            active: self.worker_info(r.active),
        }
    }
    /// The live clients of storage key `key` (dead ones are dropped).
    fn prune(&mut self) {
        self.clients.retain(|c| c.owner.strong_count() > 0);
    }
    /// Terminate Service Worker (§2.1.1 lets the user agent terminate a service worker at
    /// any time) for each running worker whose storage key has no client left: nothing can
    /// send it an event or see its results, so its running script is aborted rather than
    /// left to finish.
    fn stop_orphans(&mut self) {
        self.prune();
        let clients = &self.clients;
        for w in self.workers.iter_mut().filter(|w| !clients.iter().any(|c| c.key == w.key)) {
            if let Some(i) = w.interrupt.take() {
                i.store(true, Ordering::SeqCst);
            }
            if let Some(tx) = w.running.take() {
                let _ = tx.send(ToSw::Terminate);
            }
        }
    }
    fn broadcast(&mut self, key: &str, m: impl Fn() -> ToClient) {
        self.prune();
        for c in self.clients.iter().filter(|c| c.key == key) {
            c.link.send(m());
        }
    }
    /// Update Registration State: every client of the key hears the new registration.
    fn registration_changed(&mut self, reg: u64) {
        let Some(r) = self.reg(reg) else { return };
        let (key, info) = (r.key.clone(), self.reg_info(r));
        self.broadcast(&key, || ToClient::Registration(info.clone()));
    }
    /// Update Worker State.
    fn set_state(&mut self, worker: u64, state: State) {
        let Some(w) = self.worker_mut(worker) else { return };
        w.state = state;
        let (key, info) = (w.key.clone(), WorkerInfo { id: w.id, script_url: w.script_url.clone(), state });
        self.broadcast(&key, || ToClient::WorkerState(info.clone()));
        if state == State::Redundant {
            if let Some(w) = self.worker_mut(worker) {
                if let Some(tx) = w.running.take() {
                    let _ = tx.send(ToSw::Terminate);
                }
            }
        }
    }
    fn client_link(&self, id: &str) -> Option<ClientLink> {
        self.clients.iter().find(|c| c.id == id).map(|c| c.link.clone())
    }
    /// Match Service Worker Registration: the registration of `key` with the longest scope
    /// that `url` starts with.
    fn match_registration(&self, key: &str, url: &str) -> Option<&Reg> {
        self.regs.iter().filter(|r| r.key == key && url.starts_with(&r.scope)).max_by_key(|r| r.scope.len())
    }
    /// Whether a client uses (is controlled by a worker of) registration `reg`.
    fn in_use(&mut self, reg: u64) -> bool {
        self.prune();
        let Some(r) = self.reg(reg) else { return false };
        let workers: Vec<u64> = [r.installing, r.waiting, r.active].into_iter().flatten().collect();
        self.clients.iter().any(|c| c.controller.is_some_and(|w| workers.contains(&w)))
    }
}

/// The storage key of a window or worker host: its origin and its embedder's partition.
fn storage_key(h: &Host) -> String {
    format!("{} {}", h.url.borrow().origin().serialize(), h.embedder.storage_partition())
}

// ---- a host's side ----

/// Service worker state of a Host: a window's client side, or a service worker's own.
#[derive(Default)]
pub struct SwHost {
    /// This window's client id, once it is registered as a client.
    client: Option<String>,
    owner: Option<Arc<()>>,
    rx: Option<Receiver<ToClient>>,
    /// Job promises waiting for their results: (resolve, reject).
    jobs: HashMap<u64, (Value, Value)>,
    /// ServiceWorkerRegistration and ServiceWorker objects, by id (one per id per realm).
    regs: HashMap<u64, ObjRef>,
    workers: HashMap<u64, ObjRef>,
    /// What this client last heard of each registration it has an object for.
    reg_infos: HashMap<u64, RegInfo>,
    container: Option<ObjRef>,
    /// The `ready` promise, and its resolve function while pending.
    ready: Option<(ObjRef, Option<Value>)>,
    controller: Option<WorkerInfo>,
    /// The client message queue (§3.4), and whether startMessages() enabled it.
    messages: VecDeque<(WorkerInfo, String, Serialized)>,
    started: bool,
    /// In a service worker's own Host: which worker it is.
    own: Option<Own>,
    /// ExtendableEvents' extend lifetime promises: (event, pending count, rejected, kept
    /// after settling for its dispatcher to read).
    extend: Vec<(ObjRef, u32, bool, bool)>,
    clients_object: Option<ObjRef>,
}

#[derive(Clone)]
struct Own {
    worker: u64,
    reg: u64,
    key: String,
    /// Whether importScripts may still fetch (the first run, before installation).
    fetching: bool,
}

impl SwHost {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        for (resolve, reject) in self.jobs.values() {
            for v in [resolve, reject] {
                if let Value::Object(o) = v {
                    out.push(*o);
                }
            }
        }
        out.extend(self.regs.values());
        out.extend(self.workers.values());
        out.extend(self.container);
        if let Some((p, resolve)) = &self.ready {
            out.push(*p);
            if let Some(Value::Object(o)) = resolve {
                out.push(*o);
            }
        }
        out.extend(self.extend.iter().map(|e| e.0));
        out.extend(self.clients_object);
    }
}

impl Drop for SwHost {
    /// A client going away (its window closed or its frame removed) may leave a storage key
    /// without clients; stop the workers nothing can reach any more. `try_lock`: a window
    /// never drops while its thread holds the manager, but if it ever did, the worker's own
    /// loop still notices it has no client.
    fn drop(&mut self) {
        if self.owner.take().is_some() {
            if let Ok(mut m) = MANAGER.try_lock() {
                m.stop_orphans();
            }
        }
    }
}

/// Register this window as a service worker client (on first use of the API).
fn ensure_client(h: &Host) -> String {
    if let Some(id) = h.sw.borrow().client.clone() {
        return id;
    }
    let id = format!("client-{}", next_id());
    let (tx, rx) = channel();
    let owner = Arc::new(());
    let link = ClientLink { tx, wake: h.embedder.waker(), pending: h.workers.borrow().pending.clone() };
    let frame_type = if crate::frames::parent_of(h).is_some() { "nested" } else { "top-level" };
    lock().clients.push(ClientRec {
        id: id.clone(),
        key: storage_key(h),
        url: h.url.borrow().href(),
        frame_type,
        link,
        owner: Arc::downgrade(&owner),
        controller: None,
    });
    let mut sw = h.sw.borrow_mut();
    sw.client = Some(id.clone());
    sw.owner = Some(owner);
    sw.rx = Some(rx);
    id
}

/// Whether a window's service workers may still send it something (for embedders that wait
/// in real time while workers run).
pub fn live(h: &Host) -> bool {
    let sw = h.sw.borrow();
    if sw.client.is_none() {
        return false;
    }
    if !sw.jobs.is_empty() {
        return true;
    }
    let key = storage_key(h);
    lock().workers.iter().any(|w| w.key == key && w.running.is_some())
}

fn new_promise(vm: &mut Vm) -> (ObjRef, Value, Value) {
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.create_resolving_functions(p);
    (p, resolve, reject)
}

fn rejected(vm: &mut Vm, name: &str, msg: &str) -> R {
    let (p, _, reject) = new_promise(vm);
    let e = if name == "TypeError" {
        vm.error(bb_js::vm::ErrorKind::Type, msg)
    } else {
        crate::exception::make(vm, name, msg)
    };
    vm.call(&reject, Value::Undefined, vec![e])?;
    Ok(Value::Object(p))
}

fn resolved(vm: &mut Vm, v: Value) -> R {
    let (p, resolve, _) = new_promise(vm);
    vm.call(&resolve, Value::Undefined, vec![v])?;
    Ok(Value::Object(p))
}

/// The ServiceWorker object for `info` in this realm (§3.1.1 "get the service worker
/// object"), its state updated.
fn worker_object(vm: &mut Vm, h: &Host, info: &WorkerInfo) -> Value {
    if let Some(&o) = h.sw.borrow().workers.get(&info.id) {
        return Value::Object(o);
    }
    let o = vm.new_host_object(Some(h.proto(C::ServiceWorker)), C::ServiceWorker as u32, info.id, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js(&info.script_url), js(info.state.as_str())];
    }
    h.sw.borrow_mut().workers.insert(info.id, o);
    Value::Object(o)
}

/// The ServiceWorkerRegistration object for `info` in this realm (§3.2.1), updated.
fn registration_object(vm: &mut Vm, h: &Host, info: &RegInfo) -> Value {
    let existing = h.sw.borrow().regs.get(&info.id).copied();
    let o = match existing {
        Some(o) => o,
        None => {
            let o = vm.new_host_object(
                Some(h.proto(C::ServiceWorkerRegistration)),
                C::ServiceWorkerRegistration as u32,
                info.id,
                false,
            );
            h.sw.borrow_mut().regs.insert(info.id, o);
            o
        }
    };
    let slot = |vm: &mut Vm, w: &Option<WorkerInfo>| match w {
        Some(w) => worker_object(vm, h, w),
        None => Value::Null,
    };
    let (installing, waiting, active) =
        (slot(vm, &info.installing), slot(vm, &info.waiting), slot(vm, &info.active));
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js(&info.scope), js(&info.update_via_cache), installing, waiting, active];
    }
    h.sw.borrow_mut().reg_infos.insert(info.id, info.clone());
    Value::Object(o)
}

// ---- navigator.serviceWorker and ServiceWorkerContainer (§3.3, §3.4) ----

/// `navigator.serviceWorker` ([SecureContext]: undefined elsewhere).
pub fn navigator_getter(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    let secure = potentially_trustworthy(&h.url.borrow());
    if !secure {
        return Ok(Value::Undefined);
    }
    if let Some(o) = h.sw.borrow().container {
        return Ok(Value::Object(o));
    }
    ensure_client(&h);
    let o = vm.new_host_object(
        Some(h.proto(C::ServiceWorkerContainer)),
        C::ServiceWorkerContainer as u32,
        0,
        false,
    );
    h.sw.borrow_mut().container = Some(o);
    Ok(Value::Object(o))
}

fn container_this(vm: &mut Vm, c: &NativeCall) -> JsResult<Rc<Host>> {
    this_of(vm, &c.this, C::ServiceWorkerContainer)?;
    let h = host(vm)?;
    ensure_client(&h);
    Ok(h)
}

/// A URL path's segments contain an escaped `/` or `\` (Start Register).
fn escaped_slash(u: &Url) -> bool {
    let p = u.pathname().to_ascii_lowercase();
    p.contains("%2f") || p.contains("%5c")
}

fn potentially_trustworthy(u: &Url) -> bool {
    u.scheme() == "https" || u.scheme() == "file" || {
        let host = u.hostname();
        host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "[::1]"
    }
}

/// §3.4.3 register(scriptURL, options): Start Register, then the Register checks; the
/// rest of the job (Update, Install, Activate) runs on the new worker's thread.
fn register(vm: &mut Vm, c: NativeCall) -> R {
    let h = container_this(vm, &c)?;
    let base = crate::host::base_url(&h, 0);
    let href = rstr(vm, &c.arg(0))?;
    let opts = c.arg(1);
    let scope = match dict_get(vm, &opts, "scope")? {
        Value::Undefined => None,
        v => Some(rstr(vm, &v)?),
    };
    let module = match dict_get(vm, &opts, "type")? {
        Value::Undefined => false,
        v => match rstr(vm, &v)?.as_str() {
            "classic" => false,
            "module" => true,
            other => return vm.type_error(&format!("'{other}' is not a WorkerType")),
        },
    };
    let update_via_cache = match dict_get(vm, &opts, "updateViaCache")? {
        Value::Undefined => "imports".to_string(),
        v => match rstr(vm, &v)?.as_str() {
            m @ ("imports" | "all" | "none") => m.to_string(),
            other => return vm.type_error(&format!("'{other}' is not a ServiceWorkerUpdateViaCache")),
        },
    };
    // Start Register.
    let Ok(mut script) = Url::parse_with_base(&href, Some(&base)) else {
        return rejected(vm, "TypeError", &format!("'{href}' is not a valid URL"));
    };
    script.set_hash("");
    if !matches!(script.scheme(), "http" | "https") || escaped_slash(&script) {
        return rejected(
            vm,
            "TypeError",
            "a service worker's script must be an http(s) URL without escaped slashes",
        );
    }
    let scope_url = match &scope {
        None => Url::parse_with_base("./", Some(&script)),
        Some(s) => Url::parse_with_base(s, Some(&base)),
    };
    let Ok(mut scope_url) = scope_url else {
        return rejected(vm, "TypeError", "the scope is not a valid URL");
    };
    scope_url.set_hash("");
    if !matches!(scope_url.scheme(), "http" | "https") || escaped_slash(&scope_url) {
        return rejected(
            vm,
            "TypeError",
            "a service worker's scope must be an http(s) URL without escaped slashes",
        );
    }
    // Register.
    let client_origin = h.url.borrow().origin();
    if !potentially_trustworthy(&script) {
        return rejected(vm, "SecurityError", "a service worker's script must come from a secure origin");
    }
    if !script.origin().same_origin(&client_origin) || !scope_url.origin().same_origin(&client_origin) {
        return rejected(vm, "SecurityError", "a service worker's script and scope must be same origin");
    }
    let (p, resolve, reject) = new_promise(vm);
    let job = next_id();
    h.sw.borrow_mut().jobs.insert(job, (resolve, reject));
    let client = ensure_client(&h);
    schedule(&h, job, &client, script, scope_url.href(), module, update_via_cache, false);
    Ok(Value::Object(p))
}

/// A register or update job (Create Job).
struct JobReq {
    job: u64,
    link: ClientLink,
    key: String,
    script: Url,
    scope: String,
    module: bool,
    update_via_cache: String,
    update: bool,
    net: Option<Arc<dyn WorkerNet>>,
    ua: String,
    origin_ms: f64,
}

/// Schedule a register or update job (Create Job, Schedule Job): jobs of a scope run one
/// after another.
#[allow(clippy::too_many_arguments)]
fn schedule(
    h: &Host,
    job: u64,
    client: &str,
    script: Url,
    scope: String,
    module: bool,
    update_via_cache: String,
    update: bool,
) {
    let Some(link) = lock().client_link(client) else { return };
    let req = JobReq {
        job,
        link,
        key: storage_key(h),
        script,
        scope,
        module,
        update_via_cache,
        update,
        net: h.embedder.worker_net(),
        ua: h.embedder.user_agent(),
        origin_ms: h.embedder.time_origin_ms() + h.embedder.now_ms(),
    };
    let k = (req.key.clone(), req.scope.clone());
    {
        let mut m = lock();
        if let Some((_, q)) = m.queues.iter_mut().find(|(qk, _)| *qk == k) {
            q.push_back(req);
            return;
        }
        m.queues.push((k, VecDeque::new()));
    }
    start_job(req);
}

/// Finish Job: the next job of the scope, if any, starts.
fn finish_job(key: &str, scope: &str) {
    let next = {
        let mut m = lock();
        let Some(i) = m.queues.iter().position(|((k, s), _)| k == key && s == scope) else { return };
        let next = m.queues[i].1.pop_front();
        if next.is_none() {
            m.queues.remove(i);
        }
        next
    };
    if let Some(req) = next {
        start_job(req);
    }
}

/// Run Job for a register or update job: when the registration's newest worker already is
/// this script, the job resolves at once; otherwise a new worker thread runs Update and
/// Install.
fn start_job(req: JobReq) {
    let JobReq { job, link, key, script, scope, module, update_via_cache, update, net, ua, origin_ms } = req;
    let mut m = lock();
    let existing = m.regs.iter().position(|r| r.key == key && r.scope == scope);
    let early = |m: std::sync::MutexGuard<'static, Manager>, result: Result<RegInfo, (String, String)>| {
        link.send(ToClient::Job { job, result });
        drop(m);
        finish_job(&key, &scope);
    };
    let reg = match existing {
        Some(i) => {
            let r = &m.regs[i];
            let newest = r.installing.or(r.waiting).or(r.active);
            let same = newest.and_then(|w| m.worker(w)).is_some_and(|w| {
                w.script_url == script.href() && w.module == module && r.update_via_cache == update_via_cache
            });
            if same && !update {
                let info = m.reg_info(&m.regs[i]);
                return early(m, Ok(info));
            }
            // §3.2.8 update(): the newest worker's script.
            if update && newest.and_then(|w| m.worker(w)).is_some_and(|w| w.script_url != script.href()) {
                return early(m, Err(("TypeError".into(), "the script URL changed".into())));
            }
            r.id
        }
        None if update => return early(m, Err(("InvalidStateError".into(), "no such registration".into()))),
        None => {
            // Set Registration.
            let id = next_id();
            m.regs.push(Reg {
                id,
                key: key.clone(),
                scope: scope.clone(),
                update_via_cache: update_via_cache.clone(),
                installing: None,
                waiting: None,
                active: None,
            });
            id
        }
    };
    let worker = next_id();
    let (tx, rx) = channel();
    m.workers.push(WorkerRec {
        id: worker,
        reg,
        key: key.clone(),
        script_url: script.href(),
        module,
        state: State::Parsed,
        scripts: Vec::new(),
        skip_waiting: false,
        running: Some(tx.clone()),
        interrupt: None,
        net,
        ua,
        origin: script.origin(),
    });
    drop(m);
    let start = Start {
        worker,
        job: Some(JobStart {
            job,
            link: link.clone(),
            update_via_cache,
            script,
            key: key.clone(),
            scope: scope.clone(),
        }),
        rx,
        self_tx: tx,
        origin_ms,
    };
    if !spawn(start) {
        forget_worker(worker);
        link.send(ToClient::Job { job, result: Err(("TypeError".into(), "too many workers".into())) });
        finish_job(&key, &scope);
    }
}

/// Drop a worker that never ran, and its registration if it has no other worker.
fn forget_worker(worker: u64) {
    let mut m = lock();
    let Some(reg) = m.worker(worker).map(|w| w.reg) else { return };
    m.workers.retain(|w| w.id != worker);
    if m.reg(reg).is_some_and(|r| r.installing.is_none() && r.waiting.is_none() && r.active.is_none()) {
        m.regs.retain(|r| r.id != reg);
    }
}

fn get_registration(vm: &mut Vm, c: NativeCall) -> R {
    let h = container_this(vm, &c)?;
    let base = crate::host::base_url(&h, 0);
    let url = match c.arg(0) {
        Value::Undefined => base.clone(),
        v => {
            let s = rstr(vm, &v)?;
            let Ok(u) = Url::parse_with_base(&s, Some(&base)) else {
                return rejected(vm, "TypeError", &format!("'{s}' is not a valid URL"));
            };
            u
        }
    };
    if !url.origin().same_origin(&h.url.borrow().origin()) {
        return rejected(vm, "SecurityError", "getRegistration() needs a same-origin URL");
    }
    let key = storage_key(&h);
    let info = {
        let m = lock();
        m.match_registration(&key, &url.href_without_fragment()).map(|r| m.reg_info(r))
    };
    let v = match info {
        Some(info) => registration_object(vm, &h, &info),
        None => Value::Undefined,
    };
    resolved(vm, v)
}

fn get_registrations(vm: &mut Vm, c: NativeCall) -> R {
    let h = container_this(vm, &c)?;
    let key = storage_key(&h);
    let infos: Vec<RegInfo> = {
        let m = lock();
        m.regs.iter().filter(|r| r.key == key).map(|r| m.reg_info(r)).collect()
    };
    let objs: Vec<Value> = infos.iter().map(|i| registration_object(vm, &h, i)).collect();
    let arr = vm.new_array(objs);
    resolved(vm, Value::Object(arr))
}

/// §3.4.2 ready: resolves with the registration that matches this client once it has an
/// active worker.
fn ready(vm: &mut Vm, c: NativeCall) -> R {
    let h = container_this(vm, &c)?;
    if let Some((p, _)) = h.sw.borrow().ready {
        return Ok(Value::Object(p));
    }
    let (p, resolve, _) = new_promise(vm);
    h.sw.borrow_mut().ready = Some((p, Some(resolve)));
    check_ready(vm, &h);
    Ok(Value::Object(p))
}

/// Resolve `ready` once a registration this client knows of (through its tasks, in order)
/// matches its URL and has an active worker (Activate).
fn check_ready(vm: &mut Vm, h: &Host) {
    let resolve = match &h.sw.borrow().ready {
        Some((_, Some(r))) => r.clone(),
        _ => return,
    };
    let url = h.url.borrow().href_without_fragment();
    let info =
        h.sw.borrow()
            .reg_infos
            .values()
            .filter(|i| url.starts_with(&i.scope))
            .max_by_key(|i| i.scope.len())
            .filter(|i| i.active.is_some())
            .cloned();
    if let Some(info) = info {
        let reg = registration_object(vm, h, &info);
        if let Some((_, r)) = h.sw.borrow_mut().ready.as_mut() {
            *r = None;
        }
        let _ = vm.call(&resolve, Value::Undefined, vec![reg]);
    }
}

pub fn setup_container(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "register", 1, register);
    op(vm, proto, "getRegistration", 0, get_registration);
    op(vm, proto, "getRegistrations", 0, get_registrations);
    op(vm, proto, "startMessages", 0, |vm, c| {
        let h = container_this(vm, &c)?;
        h.sw.borrow_mut().started = true;
        Ok(Value::Undefined)
    });
    attr(vm, proto, "ready", ready, None);
    attr(
        vm,
        proto,
        "controller",
        |vm, c| {
            let h = container_this(vm, &c)?;
            let info = h.sw.borrow().controller.clone();
            Ok(match info {
                Some(i) => worker_object(vm, &h, &i),
                None => Value::Null,
            })
        },
        None,
    );
    crate::events::setup_named_handlers(vm, proto, &["oncontrollerchange", "onmessage", "onmessageerror"]);
}

// ---- ServiceWorkerRegistration (§3.2) ----

fn reg_slot(vm: &mut Vm, c: &NativeCall, i: usize) -> R {
    this_of(vm, &c.this, C::ServiceWorkerRegistration)?;
    let Value::Object(o) = c.this else { return Ok(Value::Null) };
    Ok(vm.host_obj(o).and_then(|ho| ho.slots.get(i).cloned()).unwrap_or(Value::Null))
}

pub fn setup_registration(vm: &mut Vm, proto: ObjRef) {
    for (name, i) in
        [("scope", 0usize), ("updateViaCache", 1), ("installing", 2), ("waiting", 3), ("active", 4)]
    {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                reg_slot(vm, &c, i)
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    // §3.2.8 update(): an update job for the newest worker's script.
    op(vm, proto, "update", 0, |vm, c| {
        let (_, id) = this_of(vm, &c.this, C::ServiceWorkerRegistration)?;
        let h = host(vm)?;
        let found = {
            let m = lock();
            m.reg(id).and_then(|r| {
                let newest = r.installing.or(r.waiting).or(r.active)?;
                let w = m.worker(newest)?;
                Some((w.script_url.clone(), w.module, r.scope.clone(), r.update_via_cache.clone()))
            })
        };
        let Some((script, module, scope, via)) = found else {
            return rejected(vm, "InvalidStateError", "the registration has no worker");
        };
        let Ok(script) = Url::parse(&script) else { return rejected(vm, "TypeError", "bad script URL") };
        let client = match h.sw.borrow().client.clone() {
            Some(c) => c,
            None => ensure_client(&h),
        };
        let (p, resolve, reject) = new_promise(vm);
        let job = next_id();
        h.sw.borrow_mut().jobs.insert(job, (resolve, reject));
        schedule(&h, job, &client, script, scope, module, via, true);
        Ok(Value::Object(p))
    });
    // §3.2.9 unregister() (Unregister): the registration leaves the map; its workers stop
    // once no client uses it.
    op(vm, proto, "unregister", 0, |vm, c| {
        let (_, id) = this_of(vm, &c.this, C::ServiceWorkerRegistration)?;
        let found = {
            let mut m = lock();
            match m.regs.iter().position(|r| r.id == id) {
                None => false,
                Some(i) => {
                    let in_use = m.in_use(id);
                    let r = m.regs.remove(i);
                    if !in_use {
                        // Clear Registration: its workers become redundant.
                        for w in [r.installing, r.waiting, r.active].into_iter().flatten() {
                            m.set_state(w, State::Redundant);
                        }
                    }
                    true
                }
            }
        };
        resolved(vm, Value::Bool(found))
    });
    crate::events::setup_named_handlers(vm, proto, &["onupdatefound"]);
}

// ---- ServiceWorker (§3.1) ----

pub fn setup_service_worker(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "scriptURL",
        |vm, c| {
            this_of(vm, &c.this, C::ServiceWorker)?;
            let Value::Object(o) = c.this else { return Ok(Value::Null) };
            Ok(vm.host_obj(o).and_then(|ho| ho.slots.first().cloned()).unwrap_or(Value::Null))
        },
        None,
    );
    attr(
        vm,
        proto,
        "state",
        |vm, c| {
            this_of(vm, &c.this, C::ServiceWorker)?;
            let Value::Object(o) = c.this else { return Ok(Value::Null) };
            Ok(vm.host_obj(o).and_then(|ho| ho.slots.get(1).cloned()).unwrap_or(Value::Null))
        },
        None,
    );
    // §3.1.4 postMessage(message, transfer/options): to the worker, as an
    // ExtendableMessageEvent whose source is this client.
    op(vm, proto, "postMessage", 1, |vm, c| {
        let (_, id) = this_of(vm, &c.this, C::ServiceWorker)?;
        if c.args.is_empty() {
            return vm.type_error("postMessage needs a message");
        }
        let transfer = crate::worker::transfer_arg(vm, &c.arg(1))?;
        let data = vm.structured_serialize(&c.arg(0), &transfer)?;
        let h = host(vm)?;
        let client = match h.sw.borrow().client.clone() {
            Some(c) => c,
            None => ensure_client(&h),
        };
        let from = {
            let m = lock();
            m.clients.iter().find(|c| c.id == client).map(|c| ClientInfo {
                id: c.id.clone(),
                url: h.url.borrow().href(),
                frame_type: c.frame_type,
            })
        };
        if let Some(from) = from {
            deliver(id, ToSw::Message { data, from });
        }
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["onstatechange", "onerror"]);
}

/// Send to a worker, starting it again (Run Service Worker) if it stopped. Redundant
/// workers get nothing.
fn deliver(worker: u64, msg: ToSw) {
    let mut m = lock();
    let Some(w) = m.worker_mut(worker) else { return };
    if w.state == State::Redundant || w.state == State::Parsed {
        return;
    }
    if let Some(tx) = &w.running {
        if tx.send(msg).is_ok() {
            return;
        }
        return;
    }
    let (tx, rx) = channel();
    let _ = tx.send(msg);
    w.running = Some(tx.clone());
    drop(m);
    let start = Start { worker, job: None, rx, self_tx: tx, origin_ms: 0.0 };
    if !spawn(start) {
        if let Some(w) = lock().worker_mut(worker) {
            w.running = None;
            w.interrupt = None;
        }
    }
}

// ---- a window's event loop ----

/// Deliver what the service worker side sent this window; whether anything ran.
pub fn poll(vm: &mut Vm, h: &Host) -> bool {
    let msgs: Vec<ToClient> = {
        let sw = h.sw.borrow();
        let Some(rx) = &sw.rx else { return false };
        rx.try_iter().collect()
    };
    let pending = h.workers.borrow().pending.clone();
    let mut ran = !msgs.is_empty();
    for m in msgs {
        crate::port::uncount(&pending);
        let r = handle(vm, h, m);
        if let Err(e) = r {
            if vm.terminated {
                return ran;
            }
            crate::events::report_exception(vm, e);
        }
        vm.run_jobs();
    }
    ran |= deliver_client_messages(vm, h);
    ran
}

fn handle(vm: &mut Vm, h: &Host, m: ToClient) -> JsResult<()> {
    match m {
        ToClient::Job { job, result } => {
            let Some((resolve, reject)) = h.sw.borrow_mut().jobs.remove(&job) else { return Ok(()) };
            match result {
                Ok(info) => {
                    let reg = registration_object(vm, h, &info);
                    vm.call(&resolve, Value::Undefined, vec![reg])?;
                }
                Err((name, msg)) => {
                    let e = if name == "TypeError" {
                        vm.error(bb_js::vm::ErrorKind::Type, &msg)
                    } else {
                        crate::exception::make(vm, &name, &msg)
                    };
                    vm.call(&reject, Value::Undefined, vec![e])?;
                }
            }
        }
        ToClient::JobBool { job, value } => {
            if let Some((resolve, _)) = h.sw.borrow_mut().jobs.remove(&job) {
                vm.call(&resolve, Value::Undefined, vec![Value::Bool(value)])?;
            }
        }
        ToClient::Registration(info) => {
            if h.sw.borrow().regs.contains_key(&info.id) {
                registration_object(vm, h, &info);
            } else {
                h.sw.borrow_mut().reg_infos.insert(info.id, info);
            }
            check_ready(vm, h);
        }
        ToClient::WorkerState(info) => {
            let o = h.sw.borrow().workers.get(&info.id).copied();
            if let Some(o) = o {
                if let Some(ho) = vm.host_obj_mut(o) {
                    if let Some(s) = ho.slots.get_mut(1) {
                        *s = js(info.state.as_str());
                    }
                }
                crate::events::fire(vm, h, Value::Object(o), "statechange", false, false)?;
            }
            if h.sw.borrow().controller.as_ref().is_some_and(|c| c.id == info.id) {
                if let Some(c) = h.sw.borrow_mut().controller.as_mut() {
                    c.state = info.state;
                }
            }
        }
        ToClient::UpdateFound(reg) => {
            let o = h.sw.borrow().regs.get(&reg).copied();
            if let Some(o) = o {
                crate::events::fire(vm, h, Value::Object(o), "updatefound", false, false)?;
            }
        }
        ToClient::Message { from, origin, data } => {
            h.sw.borrow_mut().messages.push_back((from, origin, data));
        }
        ToClient::Controller(info) => {
            h.sw.borrow_mut().controller = info;
            let container = h.sw.borrow().container;
            if let Some(o) = container {
                crate::events::fire(vm, h, Value::Object(o), "controllerchange", false, false)?;
            }
        }
    }
    Ok(())
}

/// The client message queue (§3.4): enabled by startMessages(), an onmessage handler, or
/// the end of the document's parsing.
fn deliver_client_messages(vm: &mut Vm, h: &Host) -> bool {
    let Some(container) = h.sw.borrow().container else { return false };
    let enabled = h.sw.borrow().started
        || h.ready_state.get() != crate::host::ReadyState::Loading
        || h.handlers
            .borrow()
            .get(&(container, "onmessage".to_string()))
            .is_some_and(|v| !matches!(v, Value::Null));
    if !enabled {
        return false;
    }
    let mut ran = false;
    loop {
        let next = h.sw.borrow_mut().messages.pop_front();
        let Some((from, origin, data)) = next else { break };
        ran = true;
        let source = worker_object(vm, h, &from);
        let r = match vm.structured_deserialize_with_transfer(data) {
            Ok((data, ports)) => crate::worker::fire_message_full(
                vm,
                h,
                Value::Object(container),
                "message",
                data,
                &origin,
                source,
                ports,
            ),
            Err(_) => crate::worker::fire_message_full(
                vm,
                h,
                Value::Object(container),
                "messageerror",
                Value::Null,
                &origin,
                source,
                Vec::new(),
            ),
        };
        if let Err(e) = r {
            if vm.terminated {
                return ran;
            }
            crate::events::report_exception(vm, e);
        }
        vm.run_jobs();
    }
    ran
}

// ---- the service worker's thread ----

struct JobStart {
    job: u64,
    link: ClientLink,
    update_via_cache: String,
    script: Url,
    key: String,
    scope: String,
}

struct Start {
    worker: u64,
    /// Present for a register/update job; absent when an event restarts the worker.
    job: Option<JobStart>,
    rx: Receiver<ToSw>,
    self_tx: Sender<ToSw>,
    origin_ms: f64,
}

fn spawn(start: Start) -> bool {
    if !crate::worker::reserve_thread() {
        return false;
    }
    let r =
        std::thread::Builder::new().name("bb-service-worker".into()).stack_size(64 << 20).spawn(move || {
            run_thread(start);
            crate::worker::release_thread();
        });
    if r.is_err() {
        crate::worker::release_thread();
    }
    r.is_ok()
}

fn job_failed(job: &JobStart, worker: u64, name: &str, msg: &str) {
    let reg = lock().worker(worker).map(|w| w.reg);
    job.link.send(ToClient::Job { job: job.job, result: Err((name.into(), msg.into())) });
    forget_worker(worker);
    if let Some(reg) = reg {
        lock().registration_changed(reg);
    }
    finish_job(&job.key, &job.scope);
}

/// The JavaScript MIME types (MIME Sniffing §4.6), for the service worker script check.
fn javascript_mime(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

/// The Update algorithm's fetch of the main script: `Service-Worker: script`, no redirects,
/// a JavaScript MIME type, and a scope within the script's directory (or
/// `Service-Worker-Allowed`). The source, or the job's exception.
fn fetch_main_script(
    emb: &dyn Embedder,
    script: &Url,
    scope: &str,
    update_via_cache: &str,
) -> Result<String, (String, String)> {
    let req = crate::net::HttpRequest {
        method: "GET".into(),
        url: script.clone(),
        headers: vec![("Service-Worker".into(), "script".into())],
        body: None,
        credentials: crate::net::Credentials::SameOrigin(script.origin()),
        allowed_origin: Some(script.origin()),
        redirect: crate::net::RedirectMode::Error,
        cache: if update_via_cache == "all" {
            crate::net::CacheMode::Default
        } else {
            crate::net::CacheMode::NoCache
        },
        referrer: None,
        referrer_policy: String::new(),
        keepalive: false,
    };
    let type_error = |m: &str| ("TypeError".to_string(), m.to_string());
    let r = emb.fetch_sync(req).map_err(|e| type_error(&format!("couldn't fetch the script: {e}")))?;
    if !(200..300).contains(&r.status) {
        return Err(type_error(&format!("the script's response was HTTP {}", r.status)));
    }
    let header = |n: &str| r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
    if !javascript_mime(&header("content-type").unwrap_or_default()) {
        return Err(("SecurityError".into(), "the script's MIME type isn't JavaScript".into()));
    }
    let path = |u: &Url| u.pathname();
    let max_scope = match header("service-worker-allowed") {
        None => Url::parse_with_base("./", Some(script)).ok().map(|u| path(&u)),
        Some(allowed) => match Url::parse_with_base(&allowed, Some(script)) {
            Err(_) => return Err(type_error("Service-Worker-Allowed isn't a URL")),
            Ok(u) if u.origin().same_origin(&script.origin()) => Some(path(&u)),
            Ok(_) => None,
        },
    };
    let scope_path = Url::parse(scope).map(|u| path(&u)).unwrap_or_default();
    if !max_scope.is_some_and(|m| scope_path.starts_with(&m)) {
        return Err(("SecurityError".into(), "the scope is outside the script's directory".into()));
    }
    Ok(bb_net_free_decode(&r.body))
}

/// Script bytes as UTF-8 text (service worker scripts are decoded as UTF-8).
fn bb_net_free_decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

fn run_thread(s: Start) {
    let self_tx = Mutex::new(s.self_tx.clone());
    let wake: Waker = Arc::new(move || {
        if let Ok(tx) = self_tx.lock() {
            let _ = tx.send(ToSw::Wake);
        }
    });
    let (net, ua, origin, script_url, module, reg, key, newest_source) = {
        let m = lock();
        let Some(w) = m.worker(s.worker) else { return };
        let r = m.reg(w.reg);
        let newest = r.and_then(|r| r.installing.or(r.waiting).or(r.active));
        let newest_source = newest
            .and_then(|id| m.worker(id))
            .and_then(|n| n.scripts.first().map(|(u, src)| (u.clone(), src.clone())));
        (
            w.net.clone(),
            w.ua.clone(),
            w.origin.clone(),
            w.script_url.clone(),
            w.module,
            w.reg,
            w.key.clone(),
            newest_source,
        )
    };
    let Ok(url) = Url::parse(&script_url) else { return };
    let origin_ms = if s.origin_ms > 0.0 {
        s.origin_ms
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
    };
    let emb = Rc::new(crate::worker::WorkerEmbedder::new(
        net,
        origin_ms,
        ua,
        wake,
        origin.clone(),
        crate::net::Credentials::SameOrigin(origin),
    ));
    let installing = s.job.is_some();
    // The Update algorithm (for a job), or the stored script (to run again).
    let source = match &s.job {
        Some(job) => {
            let scope = lock().reg(reg).map(|r| r.scope.clone()).unwrap_or_default();
            match fetch_main_script(&*emb, &job.script, &scope, &job.update_via_cache) {
                Ok(src) => {
                    // Byte-for-byte the newest worker's script: nothing to update.
                    if newest_source.as_ref().is_some_and(|(u, old)| *u == script_url && *old == src) {
                        let info = {
                            let mut m = lock();
                            m.workers.retain(|w| w.id != s.worker);
                            if let Some(r) = m.reg_mut(reg) {
                                r.update_via_cache = job.update_via_cache.clone();
                            }
                            m.reg(reg).map(|r| m.reg_info(r))
                        };
                        if let Some(info) = info {
                            job.link.send(ToClient::Job { job: job.job, result: Ok(info) });
                        }
                        finish_job(&job.key, &job.scope);
                        return;
                    }
                    if let Some(w) = lock().worker_mut(s.worker) {
                        w.scripts = vec![(script_url.clone(), src.clone())];
                    }
                    src
                }
                Err((name, msg)) => {
                    job_failed(job, s.worker, &name, &msg);
                    return;
                }
            }
        }
        None => match lock().worker(s.worker).and_then(|w| w.scripts.first().map(|x| x.1.clone())) {
            Some(src) => src,
            None => return,
        },
    };
    let mut w = crate::Window::new_service_worker(url.clone(), emb.clone());
    let interrupt = Arc::new(AtomicBool::new(false));
    let still_wanted = match lock().worker_mut(s.worker) {
        Some(rec) if rec.running.is_some() => {
            rec.interrupt = Some(interrupt.clone());
            true
        }
        _ => false,
    };
    if !still_wanted {
        // Stopped before it started: a job fails (Install's "terminated" case).
        if let Some(job) = &s.job {
            job_failed(job, s.worker, "TypeError", "the service worker was stopped");
        }
        return;
    }
    w.vm.interrupt = Some(interrupt);
    w.host.sw.borrow_mut().own = Some(Own { worker: s.worker, reg, key: key.clone(), fetching: installing });
    if module {
        w.host.workers.borrow_mut().module = true;
    }
    // Run Service Worker: an exception in the script fails the job.
    w.vm.terminated = false;
    w.vm.fuel = Some(crate::SCRIPT_FUEL);
    let ran = if module {
        w.vm.run_module(&url.href(), &source).map(|_| ())
    } else {
        w.vm.run_script_at(&source, Some(&url.href())).map(|_| ())
    };
    w.vm.run_jobs();
    if let Err(e) = ran {
        if let Some(job) = &s.job {
            let msg = describe(&mut w.vm, e);
            job_failed(job, s.worker, "TypeError", &format!("the service worker's script threw: {msg}"));
            return;
        }
        crate::events::report_exception(&mut w.vm, e);
    }
    let mut thread = Thread { w, rx: s.rx, worker: s.worker, reg, emb };
    if let Some(job) = s.job {
        let installed = thread.install(&job, reg);
        // Finish Job comes before Try Activate.
        finish_job(&job.key, &job.scope);
        if !installed {
            return;
        }
        if let Some(o) = thread.w.host.sw.borrow_mut().own.as_mut() {
            o.fetching = false;
        }
        thread.try_activate(reg);
    }
    thread.serve();
}

fn describe(vm: &mut Vm, e: Value) -> String {
    match &e {
        Value::Object(o) => {
            let o = *o;
            vm.get(o, &PropKey::lit("message")).ok().and_then(|m| rstr(vm, &m).ok()).unwrap_or_default()
        }
        v => rstr(vm, v).unwrap_or_default(),
    }
}

struct Thread {
    w: crate::Window,
    rx: Receiver<ToSw>,
    worker: u64,
    reg: u64,
    emb: Rc<crate::worker::WorkerEmbedder>,
}

impl Thread {
    /// Handle one message from the queue; false on Terminate (or a closed queue).
    fn handle(&mut self, m: ToSw) -> bool {
        match m {
            ToSw::Message { data, from } => {
                self.message(data, from);
                true
            }
            ToSw::Wake => true,
            ToSw::Terminate => false,
        }
    }

    /// Run tasks, and messages as they arrive, until `done` holds; false if the worker was
    /// terminated or the limit passed.
    fn run_until(&mut self, done: impl Fn(&crate::Window) -> bool) -> bool {
        let deadline = Instant::now() + EXTEND_LIMIT;
        loop {
            self.w.run_tasks();
            if done(&self.w) {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            let wait =
                if self.w.has_tasks() { Duration::ZERO } else { self.timer_wait(Duration::from_millis(100)) };
            match self.rx.recv_timeout(wait) {
                Ok(m) => {
                    if !self.handle(m) {
                        return false;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    fn timer_wait(&self, cap: Duration) -> Duration {
        self.w
            .next_timer_due()
            .map(|due| Duration::from_secs_f64(((due - self.emb.now_ms()).max(0.0)) / 1000.0))
            .map_or(cap, |d| d.min(cap))
    }

    /// Fire an ExtendableEvent and wait for its extend lifetime promises; whether none
    /// rejected (and the worker wasn't terminated).
    fn extendable(&mut self, class: C, ty: &str) -> bool {
        let h = self.w.host.clone();
        let e = crate::events::trusted_event(&mut self.w.vm, &h, class, ty, false, false);
        h.sw.borrow_mut().extend.push((e, 0, false, true));
        let g = h.window.get().map_or(Value::Undefined, Value::Object);
        self.w.vm.terminated = false;
        self.w.vm.fuel = Some(crate::SCRIPT_FUEL);
        if let Err(err) = crate::events::dispatch(&mut self.w.vm, &h, e, g) {
            crate::events::report_exception(&mut self.w.vm, err);
        }
        self.w.vm.run_jobs();
        let settled = self.run_until(|w| w.host.sw.borrow().extend.iter().all(|x| x.0 != e || x.1 == 0));
        let mut sw = h.sw.borrow_mut();
        let rejected = sw.extend.iter().any(|x| x.0 == e && x.2);
        sw.extend.retain(|x| x.0 != e);
        settled && !rejected
    }

    /// Install (Appendix A): the registration's installing worker; the job resolves; the
    /// install event; then waiting.
    fn install(&mut self, job: &JobStart, reg: u64) -> bool {
        let newest_was_none;
        {
            let mut m = lock();
            let Some(r) = m.reg_mut(reg) else { return false };
            newest_was_none = r.installing.is_none() && r.waiting.is_none() && r.active.is_none();
            let old_installing = r.installing.replace(self.worker);
            r.update_via_cache = job.update_via_cache.clone();
            if let Some(old) = old_installing {
                m.set_state(old, State::Redundant);
            }
            m.registration_changed(reg);
            m.set_state(self.worker, State::Installing);
            let info = m.reg(reg).map(|r| m.reg_info(r));
            if let Some(info) = info {
                job.link.send(ToClient::Job { job: job.job, result: Ok(info) });
            }
            let key = m.reg(reg).map(|r| r.key.clone()).unwrap_or_default();
            m.broadcast(&key, || ToClient::UpdateFound(reg));
        }
        let ok = self.extendable(C::InstallEvent, "install");
        let mut m = lock();
        if !ok || m.reg(reg).is_none_or(|r| r.installing != Some(self.worker)) {
            m.set_state(self.worker, State::Redundant);
            if let Some(r) = m.reg_mut(reg) {
                if r.installing == Some(self.worker) {
                    r.installing = None;
                }
            }
            m.registration_changed(reg);
            if newest_was_none {
                m.regs.retain(|r| r.id != reg || r.waiting.is_some() || r.active.is_some());
            }
            return false;
        }
        let old_waiting = m.reg_mut(reg).and_then(|r| r.waiting.take());
        if let Some(old) = old_waiting {
            m.set_state(old, State::Redundant);
        }
        if let Some(r) = m.reg_mut(reg) {
            r.waiting = Some(self.worker);
            r.installing = None;
        }
        m.registration_changed(reg);
        m.set_state(self.worker, State::Installed);
        true
    }

    /// Try Activate: activate when there is no active worker, or nothing uses the
    /// registration, or skipWaiting() was called.
    fn try_activate(&mut self, reg: u64) {
        let go = {
            let mut m = lock();
            let Some(r) = m.reg(reg) else { return };
            if r.waiting != Some(self.worker) {
                return;
            }
            let active_state = r.active.and_then(|a| m.worker(a)).map(|a| a.state);
            if active_state == Some(State::Activating) {
                return;
            }
            let skip = m.worker(self.worker).is_some_and(|w| w.skip_waiting);
            active_state.is_none() || !m.in_use(reg) || skip
        };
        if go {
            self.activate(reg);
        }
    }

    /// Activate (Appendix A).
    fn activate(&mut self, reg: u64) {
        {
            let mut m = lock();
            let Some(r) = m.reg_mut(reg) else { return };
            if r.waiting != Some(self.worker) {
                return;
            }
            let old = r.active.replace(self.worker);
            r.waiting = None;
            if let Some(old) = old {
                m.set_state(old, State::Redundant);
            }
            m.registration_changed(reg);
            m.set_state(self.worker, State::Activating);
            // Clients using the registration now use this worker.
            let info = m.worker_info(Some(self.worker));
            let using: Vec<String> = m
                .clients
                .iter()
                .filter(|c| c.controller.is_some_and(|w| m.worker(w).is_some_and(|w| w.reg == reg)))
                .map(|c| c.id.clone())
                .collect();
            for c in m.clients.iter_mut().filter(|c| using.contains(&c.id)) {
                c.controller = Some(self.worker);
                c.link.send(ToClient::Controller(info.clone()));
            }
        }
        self.extendable(C::ExtendableEvent, "activate");
        lock().set_state(self.worker, State::Activated);
    }

    /// A message from a client: an ExtendableMessageEvent (§4.7) whose source is a Client.
    fn message(&mut self, data: Serialized, from: ClientInfo) {
        let h = self.w.host.clone();
        let vm = &mut self.w.vm;
        vm.terminated = false;
        vm.fuel = Some(crate::SCRIPT_FUEL);
        let source = client_object(vm, &h, &from);
        let origin = Url::parse(&from.url).map(|u| u.origin().serialize()).unwrap_or_default();
        let g = h.window.get().map_or(Value::Undefined, Value::Object);
        let (ty, data, ports) = match vm.structured_deserialize_with_transfer(data) {
            Ok((d, p)) => ("message", d, p),
            Err(_) => ("messageerror", Value::Null, Vec::new()),
        };
        let e = crate::events::trusted_event(vm, &h, C::ExtendableMessageEvent, ty, false, false);
        crate::events::set_field(vm, e, "data", data);
        crate::events::set_field(vm, e, "origin", js(&origin));
        crate::events::set_field(vm, e, "lastEventId", js(""));
        crate::events::set_field(vm, e, "source", source);
        let ports = vm.new_array(ports);
        crate::events::set_field(vm, e, "ports", Value::Object(ports));
        h.sw.borrow_mut().extend.push((e, 0, false, false));
        if let Err(err) = crate::events::dispatch(vm, &h, e, g) {
            if !vm.terminated {
                crate::events::report_exception(vm, err);
            }
        }
        vm.terminated = false;
        vm.run_jobs();
        // The event's extend lifetime promises keep the worker running; drop the record
        // once they settle.
        h.sw.borrow_mut().extend.retain(|x| x.0 != e || x.1 > 0);
    }

    /// The worker's event loop until it is terminated or idle for [`IDLE`].
    fn serve(&mut self) {
        let mut idle_since = Instant::now();
        loop {
            // A waiting worker activates once skipWaiting() was called or nothing uses the
            // registration any more (Try Activate).
            self.try_activate(self.reg);
            self.w.run_tasks();
            let busy = self.w.has_tasks() || !self.w.host.sw.borrow().extend.is_empty();
            if busy {
                idle_since = Instant::now();
            }
            let wait =
                if self.w.has_tasks() { Duration::ZERO } else { self.timer_wait(Duration::from_millis(500)) };
            match self.rx.recv_timeout(wait) {
                Ok(m) => {
                    idle_since = Instant::now();
                    if !self.handle(m) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if self.w.host.closing.get() {
                break;
            }
            // With no live client of its storage key nothing can send it an event: stop now.
            let orphaned = {
                let mut m = lock();
                m.prune();
                let key = m.worker(self.worker).map(|w| w.key.clone()).unwrap_or_default();
                !m.clients.iter().any(|c| c.key == key)
            };
            if (orphaned || idle_since.elapsed() > IDLE) && self.w.next_timer_due().is_none() {
                // Terminate Service Worker (idle): leave the queue for a later run, unless
                // something arrived meanwhile.
                let mut m = lock();
                let mut late = Vec::new();
                while let Ok(msg) = self.rx.try_recv() {
                    late.push(msg);
                }
                if late.is_empty() {
                    self.stopped(&mut m);
                    return;
                }
                drop(m);
                for msg in late {
                    if !self.handle(msg) {
                        return;
                    }
                }
                idle_since = Instant::now();
            }
        }
        self.stopped(&mut lock());
    }

    /// Forget this thread in the worker's record, unless a newer thread already replaced it
    /// (the record was stopped, then an event started the worker again).
    fn stopped(&self, m: &mut Manager) {
        let Some(w) = m.worker_mut(self.worker) else { return };
        let ours = matches!((&w.interrupt, &self.w.vm.interrupt), (Some(a), Some(b)) if Arc::ptr_eq(a, b));
        if ours {
            w.running = None;
            w.interrupt = None;
        }
    }
}

// ---- the service worker's global scope (§4.1) and its interfaces ----

fn own(vm: &mut Vm) -> JsResult<(Rc<Host>, Own)> {
    let h = host(vm)?;
    let o = h.sw.borrow().own.clone();
    match o {
        Some(o) => Ok((h, o)),
        None => vm.type_error("not a service worker"),
    }
}

/// The importScripts() of a service worker (§6.3.2): a script fetched during the first run
/// is stored, and later runs read it from the store; afterwards new URLs are a
/// NetworkError.
pub fn import_script(h: &Host, url: &Url) -> Option<Result<String, String>> {
    let o = h.sw.borrow().own.clone()?;
    let stored = lock()
        .worker(o.worker)
        .and_then(|w| w.scripts.iter().find(|(u, _)| *u == url.href()).map(|(_, s)| s.clone()));
    if let Some(src) = stored {
        return Some(Ok(src));
    }
    if !o.fetching {
        return Some(Err("a service worker can only import new scripts before it is installed".into()));
    }
    let r = h.embedder.fetch_script(url);
    if let Ok(src) = &r {
        if let Some(w) = lock().worker_mut(o.worker) {
            w.scripts.push((url.href(), src.clone()));
        }
    }
    Some(r)
}

pub fn setup_global(vm: &mut Vm, g: ObjRef) {
    attr(
        vm,
        g,
        "clients",
        |vm, _| {
            let (h, _) = own(vm)?;
            if let Some(o) = h.sw.borrow().clients_object {
                return Ok(Value::Object(o));
            }
            let o = vm.new_host_object(Some(h.proto(C::Clients)), C::Clients as u32, 0, false);
            h.sw.borrow_mut().clients_object = Some(o);
            Ok(Value::Object(o))
        },
        None,
    );
    attr(
        vm,
        g,
        "registration",
        |vm, _| {
            let (h, o) = own(vm)?;
            let info = {
                let m = lock();
                m.reg(o.reg).map(|r| m.reg_info(r))
            };
            Ok(match info {
                Some(i) => registration_object(vm, &h, &i),
                None => Value::Null,
            })
        },
        None,
    );
    attr(
        vm,
        g,
        "serviceWorker",
        |vm, _| {
            let (h, o) = own(vm)?;
            let info = lock().worker_info(Some(o.worker));
            Ok(match info {
                Some(i) => worker_object(vm, &h, &i),
                None => Value::Null,
            })
        },
        None,
    );
    // §4.1.4 skipWaiting(): the skip waiting flag, then Try Activate (from the worker's
    // own loop, as it waits in Install's caller).
    op(vm, g, "skipWaiting", 0, |vm, _| {
        let (_, o) = own(vm)?;
        if let Some(w) = lock().worker_mut(o.worker) {
            w.skip_waiting = true;
        }
        resolved(vm, Value::Undefined)
    });
    crate::events::setup_named_handlers(
        vm,
        g,
        &["oninstall", "onactivate", "onfetch", "onmessage", "onmessageerror"],
    );
}

/// A Client object (§4.2) for `info` in this service worker's realm.
fn client_object(vm: &mut Vm, h: &Host, info: &ClientInfo) -> Value {
    let o = vm.new_host_object(Some(h.proto(C::WindowClient)), C::WindowClient as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js(&info.id), js(&info.url), js("window"), js(info.frame_type)];
    }
    Value::Object(o)
}

fn client_slot(vm: &mut Vm, c: &NativeCall, i: usize) -> R {
    this_of(vm, &c.this, C::Client)?;
    let Value::Object(o) = c.this else { return Ok(Value::Null) };
    Ok(vm.host_obj(o).and_then(|ho| ho.slots.get(i).cloned()).unwrap_or(Value::Null))
}

pub fn setup_client(vm: &mut Vm, proto: ObjRef) {
    for (name, i) in [("id", 0usize), ("url", 1), ("type", 2), ("frameType", 3)] {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                client_slot(vm, &c, i)
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    // §4.2.5 postMessage(): to the client's ServiceWorkerContainer.
    op(vm, proto, "postMessage", 1, |vm, c| {
        let id = client_slot(vm, &c, 0)?;
        let id = rstr(vm, &id)?;
        if c.args.is_empty() {
            return vm.type_error("postMessage needs a message");
        }
        let transfer = crate::worker::transfer_arg(vm, &c.arg(1))?;
        let data = vm.structured_serialize(&c.arg(0), &transfer)?;
        let (h, o) = own(vm)?;
        let origin = h.url.borrow().origin().serialize();
        let m = lock();
        let from = m.worker_info(Some(o.worker));
        if let (Some(link), Some(from)) = (m.client_link(&id), from) {
            link.send(ToClient::Message { from, origin, data });
        }
        Ok(Value::Undefined)
    });
}

pub fn setup_window_client(vm: &mut Vm, proto: ObjRef) {
    crate::idl::constant(vm, proto, "visibilityState", js("visible"));
    crate::idl::constant(vm, proto, "focused", Value::Bool(true));
    // §4.2.10, §4.2.11: these need user activation and navigation, which a service worker
    // can't drive here.
    op(vm, proto, "focus", 0, |vm, _| rejected(vm, "InvalidAccessError", "focus() needs a user activation"));
    op(vm, proto, "navigate", 1, |vm, _| rejected(vm, "TypeError", "navigate() isn't supported"));
}

/// The clients of this worker's storage key as (info, controlled by this worker).
fn matching_clients(key: &str, worker: u64) -> Vec<(ClientInfo, bool)> {
    let mut m = lock();
    m.prune();
    m.clients
        .iter()
        .filter(|c| c.key == key)
        .map(|c| {
            (
                ClientInfo { id: c.id.clone(), url: c.url.clone(), frame_type: c.frame_type },
                c.controller == Some(worker),
            )
        })
        .collect()
}

pub fn setup_clients(vm: &mut Vm, proto: ObjRef) {
    // §4.3.1 get(id).
    op(vm, proto, "get", 1, |vm, c| {
        let id = rstr(vm, &c.arg(0))?;
        let (h, o) = own(vm)?;
        let found = matching_clients(&o.key, o.worker).into_iter().find(|(i, _)| i.id == id);
        let v = match found {
            Some((info, _)) => client_object(vm, &h, &info),
            None => Value::Undefined,
        };
        resolved(vm, v)
    });
    // §4.3.2 matchAll(options): controlled clients, or all with includeUncontrolled; only
    // window clients exist here.
    op(vm, proto, "matchAll", 0, |vm, c| {
        let opts = c.arg(0);
        let all = {
            let v = dict_get(vm, &opts, "includeUncontrolled")?;
            vm.to_boolean(&v)
        };
        let ty = match dict_get(vm, &opts, "type")? {
            Value::Undefined => "window".to_string(),
            v => rstr(vm, &v)?,
        };
        let (h, o) = own(vm)?;
        let list: Vec<ClientInfo> = if matches!(ty.as_str(), "window" | "all") {
            matching_clients(&o.key, o.worker)
                .into_iter()
                .filter(|(_, ctl)| all || *ctl)
                .map(|x| x.0)
                .collect()
        } else {
            Vec::new()
        };
        let objs: Vec<Value> = list.iter().map(|i| client_object(vm, &h, i)).collect();
        let arr = vm.new_array(objs);
        resolved(vm, Value::Object(arr))
    });
    op(vm, proto, "openWindow", 1, |vm, _| {
        rejected(vm, "InvalidAccessError", "openWindow() needs a user activation")
    });
    // §4.3.4 claim(): the active worker becomes the controller of its scope's clients.
    op(vm, proto, "claim", 0, |vm, _| {
        let (_, o) = own(vm)?;
        let mut m = lock();
        let active = m.reg(o.reg).and_then(|r| r.active);
        if active != Some(o.worker)
            || m.worker(o.worker).is_none_or(|w| w.state != State::Activated && w.state != State::Activating)
        {
            drop(m);
            return rejected(vm, "InvalidStateError", "only the active worker can claim clients");
        }
        let info = m.worker_info(Some(o.worker));
        let scope_reg = o.reg;
        let ids: Vec<String> = m
            .clients
            .iter()
            .filter(|c| {
                c.key == o.key && m.match_registration(&c.key, &c.url).is_some_and(|r| r.id == scope_reg)
            })
            .filter(|c| c.controller != Some(o.worker))
            .map(|c| c.id.clone())
            .collect();
        for c in m.clients.iter_mut().filter(|c| ids.contains(&c.id)) {
            c.controller = Some(o.worker);
            c.link.send(ToClient::Controller(info.clone()));
        }
        drop(m);
        resolved(vm, Value::Undefined)
    });
}

// ---- ExtendableEvent (§4.4) and ExtendableMessageEvent (§4.7) ----

fn settle(vm: &mut Vm, c: NativeCall) -> R {
    let slots = callee_slots(vm, c.callee);
    let (Some(Value::Object(e)), Some(Value::Bool(ok))) = (slots.first(), slots.get(1)) else {
        return Ok(Value::Undefined);
    };
    let h = host(vm)?;
    let mut sw = h.sw.borrow_mut();
    if let Some(x) = sw.extend.iter_mut().find(|x| x.0 == *e) {
        x.1 = x.1.saturating_sub(1);
        if !ok {
            x.2 = true;
        }
    }
    // A message event's record goes once its promises settle (it is no longer active).
    sw.extend.retain(|x| x.0 != *e || x.1 > 0 || x.3);
    Ok(Value::Undefined)
}

pub fn setup_extendable_event(vm: &mut Vm, proto: ObjRef) {
    // §4.4.1 waitUntil(f): while the event is dispatched or still has pending promises.
    op(vm, proto, "waitUntil", 1, |vm, c| {
        this_of(vm, &c.this, C::ExtendableEvent)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let h = host(vm)?;
        let trusted = crate::events::is_trusted(vm, e);
        let pending = h.sw.borrow().extend.iter().find(|x| x.0 == e).map(|x| x.1);
        let dispatching = crate::events::is_dispatching(vm, e);
        if !trusted {
            return crate::exception::throw(vm, "InvalidStateError", "waitUntil() needs a trusted event");
        }
        match pending {
            Some(n) if dispatching || n > 0 => {}
            _ => return crate::exception::throw(vm, "InvalidStateError", "the event is no longer active"),
        }
        if let Some(x) = h.sw.borrow_mut().extend.iter_mut().find(|x| x.0 == e) {
            x.1 += 1;
        }
        let promise_ctor = vm.realm.promise_ctor;
        let p = vm.promise_resolve(&Value::Object(promise_ctor), c.arg(0))?;
        let ok = bb_js::vm::realm::native_with(
            vm,
            "",
            1,
            settle,
            false,
            vec![Value::Object(e), Value::Bool(true)],
        );
        let fail = bb_js::vm::realm::native_with(
            vm,
            "",
            1,
            settle,
            false,
            vec![Value::Object(e), Value::Bool(false)],
        );
        if let Value::Object(po) = p {
            vm.perform_then(po, Value::Object(ok), Value::Object(fail), None);
        }
        Ok(Value::Undefined)
    });
}

pub fn setup_extendable_message_event(vm: &mut Vm, proto: ObjRef) {
    for name in ["data", "origin", "lastEventId", "source", "ports"] {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                this_of(vm, &c.this, C::ExtendableMessageEvent)?;
                let Value::Object(e) = c.this else { return Ok(Value::Null) };
                let name = match callee_slots(vm, c.callee).first() {
                    Some(Value::String(s)) => bb_js::vm::to_rust(s),
                    _ => return Ok(Value::Null),
                };
                Ok(crate::events::get_field(vm, e, &name).unwrap_or(Value::Null))
            },
            None,
            vec![js(name)],
        );
    }
}
