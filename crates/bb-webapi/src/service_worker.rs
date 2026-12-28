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
//! Handle Fetch: a controlled window's fetch() and XHR requests go to its controller as
//! FetchEvents (answered with respondWith()'s response, sent to the network without one,
//! or failed); a frame navigation in a registration's scope goes to its active worker
//! (blocking, as frame navigations are synchronous here) and the document is its client
//! from the start.
//!
//! Not implemented yet: navigation preload, interception of top-level
//! navigations (the shell loads those), of subresources other than fetch() and XHR
//! (images, scripts, styles) and of workers' requests, soft updates on navigation,
//! WindowClient `focus()` (it rejects), and persisting registrations across restarts.
//! WindowClient `navigate()` navigates a browser tab's own document too, but its promise
//! rejects then, as the shell makes the new document in another VM. Clients are the frames
//! and popups with HTTP(S) documents, and the top windows that touched
//! `navigator.serviceWorker` or were created controlled.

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
use crate::trusted_types::{compliant, Input, Type};
use crate::worker::{Waker, WorkerNet};

type R = JsResult<Value>;

/// How long a service worker with nothing to do keeps running.
const IDLE: Duration = Duration::from_secs(30);
/// How long Install or Activate waits for its `waitUntil` promises.
const EXTEND_LIMIT: Duration = Duration::from_secs(300);
/// How long a frame's navigation waits for its service worker's response. The page can't run
/// meanwhile (a response that waits for the page never comes), so it isn't long.
const NAVIGATION_LIMIT: Duration = Duration::from_secs(30);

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
    /// What the controller made of an intercepted request (Handle Fetch).
    Fetch {
        id: u64,
        outcome: FetchOutcome,
    },
    /// WindowClient.navigate() (§4.2.10) from a service worker.
    Navigate(Box<(Url, NavigateReply)>),
    /// Messages whose tasks the client queues together, in this order (a page must not see
    /// a state between them).
    Batch(Vec<ToClient>),
}

/// Handle Fetch's result for the fetch that asked.
pub enum FetchOutcome {
    /// respondWith()'s response (with its type when opaque).
    Respond(Box<crate::net::HttpResponse>, Option<String>),
    /// No respondWith(): the fetch goes to the network.
    Fallback,
    /// A network error.
    Error(String),
}

/// Where a WindowClient.navigate() call's result goes: the service worker's queue. Dropped
/// unanswered (the navigation didn't happen, another one took its place, or the client went
/// away), it rejects the call's promise.
pub struct NavigateReply {
    job: u64,
    /// The service worker's script URL: only a client of its origin is given to it.
    script_url: Url,
    tx: Option<Sender<ToSw>>,
}

impl NavigateReply {
    /// The navigation made (or, for a fragment, kept) window `w`: resolve with its client,
    /// or null when it isn't same origin with the service worker.
    pub fn finish(mut self, w: &Host) {
        let ours = crate::frames::origin(w).same(&crate::frames::FrameOrigin::of_url(&self.script_url));
        let client = ours.then(|| {
            let id = ensure_client(w);
            let m = lock();
            m.clients.iter().find(|c| c.id == id).map(ClientRec::info)
        });
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(ToSw::Navigated { job: self.job, result: Ok(client.flatten()) });
        }
    }
}

impl std::fmt::Debug for NavigateReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NavigateReply({})", self.job)
    }
}

impl Drop for NavigateReply {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(ToSw::Navigated { job: self.job, result: Err(()) });
        }
    }
}

/// A request a controlled client sent its service worker.
struct FetchJob {
    id: u64,
    request: crate::net::HttpRequest,
    mode: String,
    redirect: crate::net::RedirectMode,
    client_id: String,
    /// A navigation's: the id the client it creates will have.
    resulting_client_id: String,
    /// The request's destination (Fetch §2.2.5).
    destination: String,
    /// The request's integrity metadata (Fetch §2.2.5).
    integrity: String,
    /// Taken when the worker handles it; a job dropped unhandled (the worker stopped or
    /// never started) sends its request to the network (Handle Fetch returns null).
    link: Option<ClientLink>,
}

impl Drop for FetchJob {
    fn drop(&mut self) {
        if let Some(link) = self.link.take() {
            link.send(ToClient::Fetch { id: self.id, outcome: FetchOutcome::Fallback });
        }
    }
}

/// The way to a client's event loop.
#[derive(Clone)]
struct ClientLink {
    /// Messages with their place in the order of all messages to clients (see `poll`).
    tx: Sender<(u64, ToClient)>,
    wake: Option<Waker>,
    pending: Arc<AtomicUsize>,
}

impl ClientLink {
    fn send(&self, m: ToClient) -> bool {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.send((SEQ.fetch_add(1, Ordering::SeqCst), m)).is_err() {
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

/// Who called a ServiceWorker's postMessage(): the message event's source.
enum Poster {
    Client(ClientInfo),
    /// A service worker (often this one).
    Worker(WorkerInfo),
}

/// Messages to a service worker's thread.
enum ToSw {
    Message {
        data: Serialized,
        from: Poster,
    },
    Fetch(Box<FetchJob>),
    /// A WindowClient.navigate() call's result: the new document's client (None for another
    /// origin's), or that the navigation failed.
    Navigated {
        job: u64,
        result: Result<Option<ClientInfo>, ()>,
    },
    Wake,
    Terminate,
}

// ---- the process-wide state ----

struct Reg {
    id: u64,
    key: String,
    scope: String,
    update_via_cache: String,
    /// §3.6 navigation preload: enabled, and the Service-Worker-Navigation-Preload value.
    nav_preload: bool,
    nav_preload_header: String,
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
    /// The headers of the main script's response that `integrity_policy::declare_worker` reads.
    policies: Vec<(String, String)>,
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
    /// The set of event types to handle contains fetch (known after the first run).
    handles_fetch: bool,
    evaluated: bool,
    /// The list of router rules (§2.1), from InstallEvent.addRoutes().
    routes: Vec<RouterRule>,
    /// The update via cache mode of the job that fetched it, for the scripts it imports
    /// while it is installed (as browsers do, ahead of Install setting the registration's).
    update_via_cache: String,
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

impl ClientRec {
    fn info(&self) -> ClientInfo {
        ClientInfo { id: self.id.clone(), url: self.url.clone(), frame_type: self.frame_type }
    }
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
        if let Some((key, info)) = self.change_state(worker, state) {
            self.broadcast(&key, || ToClient::WorkerState(info.clone()));
        }
    }
    /// Update Worker State without telling the clients yet: the worker's storage key and
    /// the state message to send them.
    fn change_state(&mut self, worker: u64, state: State) -> Option<(String, WorkerInfo)> {
        let w = self.worker_mut(worker)?;
        w.state = state;
        let (key, info) = (w.key.clone(), WorkerInfo { id: w.id, script_url: w.script_url.clone(), state });
        if state == State::Redundant {
            if let Some(w) = self.worker_mut(worker) {
                if let Some(tx) = w.running.take() {
                    let _ = tx.send(ToSw::Terminate);
                }
            }
        }
        Some((key, info))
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

/// The storage key of a window or worker host (the Cache API's too).
pub(crate) fn storage_key_of(h: &Host) -> String {
    storage_key(h)
}

/// The storage key of a window or worker host: its origin and its embedder's partition.
fn storage_key(h: &Host) -> String {
    format!("{} {}", crate::frames::origin(h).unique(), h.embedder.storage_partition())
}

// ---- a host's side ----

/// Service worker state of a Host: a window's client side, or a service worker's own.
#[derive(Default)]
pub struct SwHost {
    /// This window's client id, once it is registered as a client.
    client: Option<String>,
    owner: Option<Arc<()>>,
    rx: Option<Receiver<(u64, ToClient)>>,
    /// Messages taken from `rx` that wait for an earlier message to another window of the
    /// same event loop (see `poll`).
    inbox: VecDeque<(u64, ToClient)>,
    /// Job promises waiting for their results: (resolve, reject).
    jobs: HashMap<u64, (Value, Value)>,
    /// ServiceWorkerRegistration and ServiceWorker objects, by id (one per id per realm).
    regs: HashMap<u64, ObjRef>,
    /// NavigationPreloadManager objects, by registration id ([SameObject]).
    nav_preload: HashMap<u64, ObjRef>,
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
    /// Client side: requests a service worker is handling, kept to go to the network if it
    /// doesn't respond.
    intercepted: HashMap<u64, crate::net::HttpRequest>,
    /// Service worker side: FetchEvents waiting for their response.
    fetches: Vec<FetchState>,
}

/// A FetchEvent's Handle Fetch state (Service Workers §4.5, Appendix A "Handle Fetch").
struct FetchState {
    event: ObjRef,
    id: u64,
    /// Taken when the fetch gets its answer; a state dropped unanswered (the worker
    /// stopped) gives the fetch a network error.
    link: Option<ClientLink>,
    request_url: Url,
    mode: String,
    redirect: crate::net::RedirectMode,
    /// The `handled` promise's resolve and reject functions.
    handled: (Value, Value),
    /// The response's head while its stream body is being read.
    reading: Option<crate::net::Responded>,
}

impl Drop for FetchState {
    fn drop(&mut self) {
        if let Some(link) = self.link.take() {
            let outcome = FetchOutcome::Error("the service worker stopped".into());
            link.send(ToClient::Fetch { id: self.id, outcome });
        }
    }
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
        out.extend(self.nav_preload.values());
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
        for f in &self.fetches {
            out.push(f.event);
            for v in [&f.handled.0, &f.handled.1] {
                if let Value::Object(o) = v {
                    out.push(*o);
                }
            }
        }
    }
}

impl Drop for SwHost {
    fn drop(&mut self) {
        self.leave();
    }
}

impl SwHost {
    /// The client goes away (its window closed, or its frame was removed or navigated): it is
    /// no longer listed, which may leave a storage key without clients; stop the workers
    /// nothing can reach any more. `try_lock`: a window never goes while its thread holds
    /// the manager, but if it ever did, the worker's own loop still notices it has no
    /// client.
    pub fn leave(&mut self) {
        if self.owner.take().is_some() {
            if let Ok(mut m) = MANAGER.try_lock() {
                m.stop_orphans();
            }
        }
    }
}

/// Register this window as a service worker client (on first use of the API).
fn ensure_client(h: &Host) -> String {
    ensure_client_as(h, None)
}

fn ensure_client_as(h: &Host, reserved: Option<String>) -> String {
    if let Some(id) = h.sw.borrow().client.clone() {
        return id;
    }
    let id = reserved.unwrap_or_else(|| format!("client-{}", next_id()));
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

/// Handle Fetch for a frame's navigation (Appendix A; HTML "create navigation params by
/// fetching"): with a registration of `partition` and the request's origin whose scope
/// matches and that has an active worker, that worker gets the request (blocking: frame
/// navigations are synchronous here) as a FetchEvent with mode "navigate". Returns the
/// worker, the id reserved for the document's client, and what the worker made of it.
pub fn handle_navigation(
    partition: &str,
    req: &crate::net::HttpRequest,
    destination: &str,
    reserved: Option<String>,
) -> Option<(u64, String, FetchOutcome)> {
    if !matches!(req.url.scheme(), "http" | "https") {
        return None;
    }
    let key = format!("{} {}", req.url.origin().serialize(), partition);
    let worker = lock().match_registration(&key, &req.url.href())?.active?;
    // HTML "create navigation params by fetching": the reserved client of an earlier hop
    // of the same navigation (a same-origin redirect) stays the resulting client.
    let resulting = reserved.unwrap_or_else(|| format!("client-{}", next_id()));
    // Handle Fetch: the reserved client's active service worker is set before the router
    // rules decide where the request goes.
    let routed = RoutedRequest { url: &req.url, method: &req.method, mode: "navigate", destination };
    match route(worker, &key, &routed, &req.headers) {
        Some(Routed::Network) => return Some((worker, resulting, FetchOutcome::Fallback)),
        Some(Routed::Response(outcome)) => return Some((worker, resulting, outcome)),
        None => {}
    }
    let (tx, rx) = channel();
    let link = ClientLink { tx, wake: None, pending: Arc::new(AtomicUsize::new(0)) };
    let job = FetchJob {
        id: 0,
        request: req.clone(),
        mode: "navigate".into(),
        redirect: req.redirect,
        client_id: String::new(),
        resulting_client_id: resulting.clone(),
        destination: destination.into(),
        integrity: String::new(),
        link: Some(link),
    };
    if !deliver(worker, ToSw::Fetch(Box::new(job))) {
        return Some((worker, resulting, FetchOutcome::Fallback));
    }
    let outcome = match rx.recv_timeout(NAVIGATION_LIMIT) {
        Ok((_, ToClient::Fetch { outcome, .. })) => outcome,
        _ => FetchOutcome::Error("the service worker didn't answer the navigation".into()),
    };
    Some((worker, resulting, outcome))
}

/// A document created by a navigation that `worker` handled is its client from the start
/// (HTML: the reserved client's active service worker), with no controllerchange.
pub fn set_initial_controller(h: &Host, worker: Option<u64>, client_id: String) {
    let id = ensure_client_as(h, Some(client_id));
    // An uncontrolled document still takes the client id reserved for it.
    let Some(worker) = worker else { return };
    let info = {
        let mut m = lock();
        let Some(w) = m.worker(worker) else { return };
        if w.state == State::Redundant {
            return;
        }
        let info = WorkerInfo { id: w.id, script_url: w.script_url.clone(), state: w.state };
        if let Some(c) = m.clients.iter_mut().find(|c| c.id == id) {
            c.controller = Some(worker);
        }
        info
    };
    h.sw.borrow_mut().controller = Some(info);
}

/// Service Workers §2.4.1: an `iframe` `srcdoc` document of its parent's origin starts with its
/// parent's controller.
pub(crate) fn inherit_controller(parent: &Host, child: &Host) {
    let worker = parent.sw.borrow().controller.as_ref().map(|c| c.id);
    if worker.is_some() && crate::frames::same_origin(parent, child) {
        set_initial_controller(child, worker, format!("client-{}", next_id()));
    }
}

/// A new frame or popup document that no service worker handled is an (uncontrolled) client
/// all the same: Clients.matchAll() lists it with `includeUncontrolled`.
pub fn document_created(h: &Host) {
    if matches!(h.url.borrow().scheme(), "http" | "https") {
        ensure_client(h);
    }
}

/// Whether a window's service workers may still send it something (for embedders that wait
/// in real time while workers run).
pub fn live(h: &Host) -> bool {
    let sw = h.sw.borrow();
    if sw.client.is_none() {
        return false;
    }
    if !sw.jobs.is_empty() || !sw.intercepted.is_empty() {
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

/// Update Worker State's step for a realm: its object for the worker, if it has one, gets
/// the state and a `statechange` event (once: a service worker hears about itself at once,
/// and again as a client).
fn worker_state(vm: &mut Vm, h: &Host, info: &WorkerInfo) -> JsResult<()> {
    let Some(o) = h.sw.borrow().workers.get(&info.id).copied() else { return Ok(()) };
    let state = info.state.as_str();
    let slot = vm.host_obj_mut(o).and_then(|ho| ho.slots.get_mut(1));
    let Some(slot) = slot else { return Ok(()) };
    if matches!(slot, Value::String(s) if bb_js::vm::to_rust(s) == state) {
        return Ok(());
    }
    *slot = js(state);
    crate::events::fire(vm, h, Value::Object(o), "statechange", false, false)?;
    Ok(())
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
    if !secure_context(&h) {
        return Ok(Value::Undefined);
    }
    if matches!(crate::frames::origin(&h), crate::frames::FrameOrigin::Opaque(_)) {
        return crate::exception::throw(vm, "SecurityError", "an opaque origin has no service workers");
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

/// Whether window or worker `h` is a secure context (Secure Contexts §3.1), going by its URL.
/// An `about:blank` or `about:srcdoc` document is one if the document it is from is.
pub(crate) fn secure_context(h: &Host) -> bool {
    if h.url.borrow().scheme() != "about" {
        return potentially_trustworthy(&h.url.borrow());
    }
    if let Some((parent, _)) = crate::frames::parent_of(h) {
        return secure_context(&parent);
    }
    match crate::frames::origin(h) {
        crate::frames::FrameOrigin::Tuple(origin) => {
            Url::parse(&origin.serialize()).is_ok_and(|u| potentially_trustworthy(&u))
        }
        // The browser's own page, or a popup of one.
        crate::frames::FrameOrigin::Opaque(_) => true,
    }
}

pub(crate) fn potentially_trustworthy(u: &Url) -> bool {
    u.scheme() == "https" || u.scheme() == "file" || {
        let host = u.hostname();
        host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "[::1]"
    }
}

/// §3.4.3 register(scriptURL, options): Start Register, then the Register checks; the
/// rest of the job (Update, Install, Activate) runs on the new worker's thread.
fn register(vm: &mut Vm, c: NativeCall) -> R {
    let h = container_this(vm, &c)?;
    // A closed window's document has no event loop left to settle the promise in.
    let gone = {
        let f = h.frames.borrow();
        f.destroyed || f.nav.closing.get()
    };
    if gone {
        return rejected(vm, "InvalidStateError", "the document isn't active");
    }
    let base = crate::host::base_url(&h, h.main());
    let script = Input::from_url(vm, &c.arg(0))?;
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
    let href = compliant(vm, &h, Type::ScriptUrl, &script, "ServiceWorkerContainer register")?;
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
    // (Its script's fetch, whose client is this window.)
    if crate::worker::refused(vm, &h, &script, "serviceworker") {
        return rejected(vm, "SecurityError", crate::violation::BLOCKED);
    }
    // Register.
    let client_origin = crate::worker::creator_origin(&h);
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
                nav_preload: false,
                nav_preload_header: "true".into(),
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
        policies: Vec::new(),
        scripts: Vec::new(),
        skip_waiting: false,
        running: Some(tx.clone()),
        interrupt: None,
        net,
        ua,
        origin: script.origin(),
        handles_fetch: false,
        evaluated: false,
        routes: Vec::new(),
        update_via_cache: update_via_cache.clone(),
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
    let base = crate::host::base_url(&h, h.main());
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
    if !url.origin().same_origin(&crate::worker::creator_origin(&h)) {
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
    op(vm, proto, "register", 1, |vm, c| match register(vm, c) {
        Err(e) => crate::net::settled(vm, |_| Err(e)),
        promise => promise,
    });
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
        let client = ensure_client(&h);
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
    // §3.2.4 navigationPreload: the registration's NavigationPreloadManager.
    attr(
        vm,
        proto,
        "navigationPreload",
        |vm, c| {
            let (_, id) = this_of(vm, &c.this, C::ServiceWorkerRegistration)?;
            let h = host(vm)?;
            let existing = h.sw.borrow().nav_preload.get(&id).copied();
            let o = match existing {
                Some(o) => o,
                None => {
                    let o = vm.new_host_object(
                        Some(h.proto(C::NavigationPreloadManager)),
                        C::NavigationPreloadManager as u32,
                        id,
                        false,
                    );
                    h.sw.borrow_mut().nav_preload.insert(id, o);
                    o
                }
            };
            Ok(Value::Object(o))
        },
        None,
    );
    crate::events::setup_named_handlers(vm, proto, &["onupdatefound"]);
}

/// The registration of a NavigationPreloadManager method's `this`, with an active worker
/// (§3.6.1–3.6.3: InvalidStateError without one).
fn preload_reg(vm: &mut Vm, c: &NativeCall) -> JsResult<Result<u64, Value>> {
    let (_, id) = this_of(vm, &c.this, C::NavigationPreloadManager)?;
    let has_active = lock().reg(id).is_some_and(|r| r.active.is_some());
    if has_active {
        Ok(Ok(id))
    } else {
        Ok(Err(rejected(vm, "InvalidStateError", "the registration has no active worker")?))
    }
}

/// NavigationPreloadManager (§3.6).
pub fn setup_navigation_preload(vm: &mut Vm, proto: ObjRef) {
    for (name, enable) in [("enable", true), ("disable", false)] {
        let f: bb_js::vm::heap::NativeFn =
            if enable { |vm, c| set_preload(vm, &c, true) } else { |vm, c| set_preload(vm, &c, false) };
        op(vm, proto, name, 0, f);
    }
    // §3.6.3 setHeaderValue(value): a ByteString that is a valid header value.
    op(vm, proto, "setHeaderValue", 1, |vm, c| {
        // WebIDL §3.7.6: a promise-returning operation rejects instead of throwing.
        if c.args.is_empty() {
            return rejected(vm, "TypeError", "1 argument required, but only 0 present");
        }
        let (_, id) = this_of(vm, &c.this, C::NavigationPreloadManager)?;
        let v = match vm.to_string(&c.arg(0)) {
            Ok(v) => v,
            Err(e) => {
                let (p, _, reject) = new_promise(vm);
                vm.call(&reject, Value::Undefined, vec![e])?;
                return Ok(Value::Object(p));
            }
        };
        if v.iter().any(|&u| u > 0xFF) {
            return rejected(vm, "TypeError", "the header value isn't a ByteString");
        }
        let value: String = v.iter().map(|&u| u as u8 as char).collect();
        let valid = !value.starts_with([' ', '\t'])
            && !value.ends_with([' ', '\t'])
            && !value.contains(['\0', '\r', '\n']);
        if !valid {
            return rejected(vm, "TypeError", "not a valid header value");
        }
        let _ = id;
        let r = match preload_reg(vm, &c)? {
            Ok(id) => id,
            Err(p) => return Ok(p),
        };
        if let Some(reg) = lock().reg_mut(r) {
            reg.nav_preload_header = value;
        }
        resolved(vm, Value::Undefined)
    });
    // §3.6.4 getState(): {enabled, headerValue}.
    op(vm, proto, "getState", 0, |vm, c| {
        let (_, id) = this_of(vm, &c.this, C::NavigationPreloadManager)?;
        let (enabled, header) = lock()
            .reg(id)
            .map_or((false, "true".to_string()), |r| (r.nav_preload, r.nav_preload_header.clone()));
        let o = vm.new_object();
        vm.create_data_property(o, bb_js::vm::PropKey::lit("enabled"), Value::Bool(enabled))?;
        vm.create_data_property(o, bb_js::vm::PropKey::lit("headerValue"), js(&header))?;
        resolved(vm, Value::Object(o))
    });
}

fn set_preload(vm: &mut Vm, c: &NativeCall, on: bool) -> R {
    let id = match preload_reg(vm, c)? {
        Ok(id) => id,
        Err(p) => return Ok(p),
    };
    if let Some(reg) = lock().reg_mut(id) {
        reg.nav_preload = on;
    }
    resolved(vm, Value::Undefined)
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
        let own = h.sw.borrow().own.as_ref().map(|o| o.worker);
        let from = if own.is_some() {
            lock().worker_info(own).map(Poster::Worker)
        } else {
            let client = ensure_client(&h);
            let m = lock();
            m.clients.iter().find(|c| c.id == client).map(|c| {
                Poster::Client(ClientInfo {
                    id: c.id.clone(),
                    url: h.url.borrow().href(),
                    frame_type: c.frame_type,
                })
            })
        };
        if let Some(from) = from {
            let _ = deliver(id, ToSw::Message { data, from });
        }
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["onstatechange", "onerror"]);
}

/// Send to a worker, starting it again (Run Service Worker) if it stopped. Redundant
/// workers get nothing. Whether the message reached a running or started worker.
fn deliver(worker: u64, msg: ToSw) -> bool {
    let mut m = lock();
    let Some(w) = m.worker_mut(worker) else { return false };
    // One that isn't installed yet gets messages only while it runs (from itself, so far).
    if w.state == State::Redundant || w.state == State::Parsed && w.running.is_none() {
        return false;
    }
    if let Some(tx) = &w.running {
        return tx.send(msg).is_ok();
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
        return false;
    }
    true
}

/// Handle Fetch (Service Workers Appendix A), the client's side: a request of a controlled
/// client goes to its controller, which answers with a [`ToClient::Fetch`]. False when
/// the request goes to the network directly (no controller, or not an HTTP(S) request).
/// Whether a service worker controls the window (its requests go to the worker).
pub(crate) fn controlled(h: &Host) -> bool {
    h.sw.borrow().controller.is_some()
}

pub fn intercept(
    h: &Host,
    id: u64,
    req: &crate::net::HttpRequest,
    mode: &str,
    redirect: crate::net::RedirectMode,
    destination: &str,
) -> bool {
    if !matches!(req.url.scheme(), "http" | "https") {
        return false;
    }
    let (worker, client_id) = {
        let sw = h.sw.borrow();
        match (&sw.controller, &sw.client) {
            (Some(c), Some(id)) => (c.id, id.clone()),
            _ => return false,
        }
    };
    let Some(link) = lock().client_link(&client_id) else { return false };
    // Handle Fetch: the active worker's router rules first.
    let routed = RoutedRequest { url: &req.url, method: &req.method, mode, destination };
    match route(worker, &storage_key(h), &routed, &req.headers) {
        Some(Routed::Network) => return false,
        Some(Routed::Response(outcome)) => {
            h.sw.borrow_mut().intercepted.insert(id, req.clone());
            if link.send(ToClient::Fetch { id, outcome }) {
                return true;
            }
            h.sw.borrow_mut().intercepted.remove(&id);
            return false;
        }
        None => {}
    }
    let integrity = h.fetch_meta.borrow().get(&id).map(|m| m.integrity.clone()).unwrap_or_default();
    let job = FetchJob {
        id,
        request: req.clone(),
        mode: mode.to_string(),
        redirect,
        client_id,
        resulting_client_id: String::new(),
        destination: destination.to_string(),
        integrity,
        link: Some(link),
    };
    // The controller may have become redundant meanwhile: then the request goes out as is.
    h.sw.borrow_mut().intercepted.insert(id, req.clone());
    if deliver(worker, ToSw::Fetch(Box::new(job))) {
        return true;
    }
    h.sw.borrow_mut().intercepted.remove(&id);
    false
}

// ---- a window's event loop ----

/// Deliver what the service worker side sent this window; whether anything ran.
pub fn poll(vm: &mut Vm, h: &Rc<Host>) -> bool {
    // The windows of a page share one event loop, where the manager's messages to them
    // are tasks in the order it sent them (Activate queues the registration's update
    // before controllerchange, and a frame's controllerchange must not overtake its
    // parent's registration update). Each window has a channel of its own, so a message
    // waits while another window of the family has an earlier one.
    let family = crate::frames::family(h);
    for f in &family {
        let mut sw = f.sw.borrow_mut();
        let sw = &mut *sw;
        if let Some(rx) = &sw.rx {
            sw.inbox.extend(rx.try_iter());
        }
    }
    let earliest_elsewhere = family
        .iter()
        .filter(|f| !Rc::ptr_eq(f, h))
        .filter_map(|f| f.sw.try_borrow().ok().and_then(|sw| sw.inbox.front().map(|m| m.0)))
        .min();
    let msgs: Vec<ToClient> = {
        let mut sw = h.sw.borrow_mut();
        let mut out = Vec::new();
        while let Some(&(seq, _)) = sw.inbox.front() {
            if earliest_elsewhere.is_some_and(|e| e < seq) {
                break;
            }
            out.extend(sw.inbox.pop_front().map(|m| m.1));
        }
        out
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

fn handle(vm: &mut Vm, h: &Rc<Host>, m: ToClient) -> JsResult<()> {
    match m {
        ToClient::Batch(messages) => {
            for m in messages {
                handle(vm, h, m)?;
            }
        }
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
            worker_state(vm, h, &info)?;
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
        ToClient::Navigate(call) => crate::frames::navigate_client(vm, h, call.0, call.1),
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
        ToClient::Fetch { id, outcome } => {
            let req = h.sw.borrow_mut().intercepted.remove(&id);
            // A service worker's response was checked as such (Handle Fetch); only a
            // request it let through goes on to the network's CORS and redirect steps.
            if !matches!(outcome, FetchOutcome::Fallback) {
                h.requests.borrow_mut().remove(&id);
            }
            match outcome {
                FetchOutcome::Respond(resp, None) => crate::net::complete(vm, h, id, Ok(*resp))?,
                FetchOutcome::Respond(resp, Some(ty)) => crate::net::complete_opaque(vm, h, id, *resp, &ty)?,
                FetchOutcome::Fallback => {
                    if let Some(req) = req {
                        crate::net::network(h, id, req);
                    }
                }
                FetchOutcome::Error(msg) => crate::net::complete(vm, h, id, Err(msg))?,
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
pub(crate) fn javascript_mime(content_type: &str) -> bool {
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
    module: bool,
) -> Result<(String, Vec<(String, String)>), (String, String)> {
    let req = crate::net::HttpRequest {
        method: "GET".into(),
        url: script.clone(),
        headers: vec![("Service-Worker".into(), "script".into())],
        body: None,
        credentials: if module {
            crate::net::Credentials::Omit
        } else {
            crate::net::Credentials::SameOrigin(script.origin())
        },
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
        site_for_cookies: None,
    };
    let type_error = |m: &str| ("TypeError".to_string(), m.to_string());
    let r = emb.fetch_sync(req).map_err(|e| type_error(&format!("couldn't fetch the script: {e}")))?;
    if !(200..300).contains(&r.status) {
        return Err(type_error(&format!("the script's response was HTTP {}", r.status)));
    }
    if let Some(e) = &r.body_error {
        return Err(type_error(&format!("couldn't fetch the script: {e}")));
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
    Ok((bb_net_free_decode(&r.body), crate::integrity_policy::headers(&r.headers)))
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
    // The worker's storage key is its registration's: the same partition.
    let partition = key.split_once(' ').map_or("", |(_, p)| p).to_string();
    let emb = Rc::new(
        crate::worker::WorkerEmbedder::new(
            net,
            origin_ms,
            ua,
            wake,
            origin.clone(),
            // A module service worker's scripts are fetched without credentials (the Update
            // algorithm's "fetch a module worker script graph" with "omit", which the WPT
            // credentials tests check); a classic one's with same-origin credentials.
            if module { crate::net::Credentials::Omit } else { crate::net::Credentials::SameOrigin(origin) },
        )
        .with_partition(partition),
    );
    let installing = s.job.is_some();
    // The Update algorithm (for a job), or the stored script (to run again).
    let source = match &s.job {
        Some(job) => {
            let scope = lock().reg(reg).map(|r| r.scope.clone()).unwrap_or_default();
            match fetch_main_script(&*emb, &job.script, &scope, &job.update_via_cache, module) {
                Ok((src, policies)) => {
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
                        w.policies = policies;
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
    let policies = lock().worker(s.worker).map(|w| w.policies.clone()).unwrap_or_default();
    crate::integrity_policy::declare_worker(&w.host, Some(&policies), Default::default());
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
    // Run Service Worker: after the first evaluation, the global's event listener types are
    // the service worker's set of event types to handle.
    let handles_fetch = global_handles_fetch(&w.vm, &w.host);
    if let Some(rec) = lock().worker_mut(s.worker) {
        if !rec.evaluated {
            rec.evaluated = true;
            rec.handles_fetch = handles_fetch;
        }
    }
    if let Err(e) = ran {
        if let Some(job) = &s.job {
            let msg = describe(&mut w.vm, e);
            job_failed(job, s.worker, "TypeError", &format!("the service worker's script threw: {msg}"));
            return;
        }
        crate::events::report_exception(&mut w.vm, e);
    }
    let mut thread = Thread { w, rx: s.rx, worker: s.worker, reg, emb, held: Vec::new() };
    if let Some(job) = s.job {
        let installed = thread.install(&job, reg);
        // Finish Job comes before Try Activate.
        finish_job(&job.key, &job.scope);
        if !installed {
            return;
        }
        thread.own_state();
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
    /// Fetches that arrived while the worker is activating (see `handle`).
    held: Vec<FetchJob>,
}

impl Thread {
    /// Handle one message from the queue; false on Terminate (or a closed queue).
    fn handle(&mut self, m: ToSw) -> bool {
        match m {
            ToSw::Message { data, from } => {
                self.message(data, from);
                true
            }
            // Handle Fetch: "If activeWorker's state is "activating", wait for activeWorker's
            // state to become "activated"." A frame's navigation doesn't wait: it blocks the
            // page, whose scripts the activate event may be waiting for.
            ToSw::Fetch(job) if job.mode != "navigate" && self.activating() => {
                self.held.push(*job);
                true
            }
            ToSw::Fetch(job) => {
                self.fetch(*job);
                true
            }
            ToSw::Navigated { job, result } => {
                self.navigated(job, result);
                true
            }
            ToSw::Wake => true,
            ToSw::Terminate => false,
        }
    }

    /// Show this worker's own global its new state.
    fn own_state(&mut self) {
        let info = lock().worker_info(Some(self.worker));
        let h = self.w.host.clone();
        self.w.vm.terminated = false;
        self.w.vm.fuel = Some(crate::SCRIPT_FUEL);
        if let Some(Err(e)) = info.map(|i| worker_state(&mut self.w.vm, &h, &i)) {
            crate::events::report_exception(&mut self.w.vm, e);
        }
        self.w.vm.run_jobs();
    }

    fn activating(&self) -> bool {
        lock().worker(self.worker).is_some_and(|w| w.state == State::Activating)
    }

    /// Settle WindowClient.navigate()'s promise.
    fn navigated(&mut self, job: u64, result: Result<Option<ClientInfo>, ()>) {
        let h = self.w.host.clone();
        let Some((resolve, reject)) = h.sw.borrow_mut().jobs.remove(&job) else { return };
        let vm = &mut self.w.vm;
        let (f, v) = match result {
            Ok(Some(info)) => (resolve, client_object(vm, &h, &info)),
            Ok(None) => (resolve, Value::Null),
            Err(()) => (reject, vm.error(bb_js::vm::ErrorKind::Type, "the client didn't navigate")),
        };
        vm.terminated = false;
        vm.fuel = Some(crate::SCRIPT_FUEL);
        if let Err(e) = vm.call(&f, Value::Undefined, vec![v]) {
            crate::events::report_exception(vm, e);
        }
        vm.run_jobs();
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
        self.own_state();
        let ok = self.extendable(C::InstallEvent, "install");
        let mut m = lock();
        if !ok || m.reg(reg).is_none_or(|r| r.installing != Some(self.worker)) {
            // Install step 13: Update Worker State (redundant), then Update Registration
            // State (installing: null); their client tasks are queued together.
            let state = m.change_state(self.worker, State::Redundant);
            if let Some(r) = m.reg_mut(reg) {
                if r.installing == Some(self.worker) {
                    r.installing = None;
                }
            }
            let registration = m.reg(reg).map(|r| (r.key.clone(), m.reg_info(r)));
            match (state, registration) {
                (Some((key, worker)), Some((_, info))) => m.broadcast(&key, || {
                    ToClient::Batch(vec![
                        ToClient::WorkerState(worker.clone()),
                        ToClient::Registration(info.clone()),
                    ])
                }),
                (Some((key, worker)), None) => m.broadcast(&key, || ToClient::WorkerState(worker.clone())),
                (None, Some((key, info))) => m.broadcast(&key, || ToClient::Registration(info.clone())),
                (None, None) => {}
            }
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
        self.own_state();
        self.extendable(C::ExtendableEvent, "activate");
        lock().set_state(self.worker, State::Activated);
        self.own_state();
    }

    /// A message: an ExtendableMessageEvent (§4.7) whose source is a Client or a ServiceWorker.
    fn message(&mut self, data: Serialized, from: Poster) {
        let h = self.w.host.clone();
        let vm = &mut self.w.vm;
        vm.terminated = false;
        vm.fuel = Some(crate::SCRIPT_FUEL);
        let (source, url) = match &from {
            Poster::Client(c) => (client_object(vm, &h, c), &c.url),
            Poster::Worker(w) => (worker_object(vm, &h, w), &w.script_url),
        };
        let origin = Url::parse(url).map(|u| u.origin().serialize()).unwrap_or_default();
        let g = h.window.get().map_or(Value::Undefined, Value::Object);
        let (ty, data, ports) = match vm.structured_deserialize_with_transfer(data) {
            Ok((d, p)) => ("message", d, p),
            Err(_) => ("messageerror", Value::Null, Vec::new()),
        };
        let e = crate::events::trusted_event(vm, &h, C::ExtendableMessageEvent, ty, false, false);
        crate::events::set_field(vm, e, "data", data);
        crate::worker::set_event_origin(vm, e, &origin);
        crate::events::set_field(vm, e, "lastEventId", js(""));
        crate::events::set_field(vm, e, "source", source);
        let ports = crate::worker::message_ports(vm, ports);
        let ports = crate::worker::frozen_ports(vm, ports);
        crate::events::set_field(vm, e, "ports", ports);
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

    /// Handle Fetch step 22 (navigation preload): with preload enabled, a navigation's
    /// request also goes to the network at once, with the Service-Worker-Navigation-Preload
    /// header; the FetchEvent's preloadResponse is the promise of its response.
    fn preload(reg: u64, vm: &mut Vm, h: &Rc<Host>, job: &FetchJob) -> Option<ObjRef> {
        if job.mode != "navigate" {
            return None;
        }
        let header = {
            let m = lock();
            let r = m.reg(reg)?;
            r.nav_preload.then(|| r.nav_preload_header.clone())?
        };
        let mut req = job.request.clone();
        req.headers.push(("Service-Worker-Navigation-Preload".into(), header));
        let p = vm.new_promise(None);
        let (resolve, reject) = vm.create_resolving_functions(p);
        crate::net::start_navigation_preload(vm, h, req, &job.destination, resolve, reject);
        Some(p)
    }

    /// Handle Fetch (Appendix A), the service worker's side: fire a FetchEvent; without
    /// respondWith() the request goes to the network, or fails if the event was canceled.
    fn fetch(&mut self, mut job: FetchJob) {
        let Some(link) = job.link.take() else { return };
        let h = self.w.host.clone();
        let vm = &mut self.w.vm;
        vm.terminated = false;
        vm.fuel = Some(crate::SCRIPT_FUEL);
        // Fetch §4.1 main fetch step 7: the request's referrer is determined (its policy
        // applied) before HTTP fetch offers the request to a service worker.
        // Step 8: an empty referrer policy becomes the policy container's (the default,
        // strict-origin-when-cross-origin: documents' own policies aren't tracked yet).
        if job.request.referrer_policy.is_empty() {
            job.request.referrer_policy = "strict-origin-when-cross-origin".into();
        }
        let policy = bb_url::referrer::Policy::parse(&job.request.referrer_policy).unwrap_or_default();
        job.request.referrer = job
            .request
            .referrer
            .take()
            .and_then(|r| bb_url::referrer::determine(&r, &job.request.url, policy));
        let request =
            crate::net::request_object(vm, &h, &job.request, &job.mode, &job.destination, &job.integrity);
        let e = crate::events::trusted_event(vm, &h, C::FetchEvent, "fetch", false, true);
        let (handled, resolve, reject) = new_promise(vm);
        let preload = match Self::preload(self.reg, vm, &h, &job) {
            Some(p) => Value::Object(p),
            None => resolved(vm, Value::Undefined).unwrap_or_default(),
        };
        crate::events::set_field(vm, e, "request", Value::Object(request));
        crate::events::set_field(vm, e, "preloadResponse", preload);
        crate::events::set_field(vm, e, "clientId", js(&job.client_id));
        crate::events::set_field(vm, e, "resultingClientId", js(&job.resulting_client_id));
        crate::events::set_field(vm, e, "replacesClientId", js(""));
        crate::events::set_field(vm, e, "handled", Value::Object(handled));
        {
            let mut sw = h.sw.borrow_mut();
            sw.extend.push((e, 0, false, false));
            sw.fetches.push(FetchState {
                event: e,
                id: job.id,
                link: Some(link),
                request_url: job.request.url.clone(),
                mode: std::mem::take(&mut job.mode),
                redirect: job.redirect,
                handled: (resolve, reject),
                reading: None,
            });
        }
        let g = h.window.get().map_or(Value::Undefined, Value::Object);
        if let Err(err) = crate::events::dispatch(vm, &h, e, g) {
            if !vm.terminated {
                crate::events::report_exception(vm, err);
            }
        }
        vm.terminated = false;
        vm.run_jobs();
        if !matches!(crate::events::get_field(vm, e, RESPOND_WITH_ENTERED), Some(Value::Bool(true))) {
            let outcome = if crate::events::is_canceled(vm, e) {
                FetchOutcome::Error("the fetch event was canceled".into())
            } else {
                FetchOutcome::Fallback
            };
            finish_fetch(vm, &h, e, outcome);
        }
        h.sw.borrow_mut().extend.retain(|x| x.0 != e || x.1 > 0);
    }

    /// The worker's event loop until it is terminated or idle for [`IDLE`].
    fn serve(&mut self) {
        let mut idle_since = Instant::now();
        loop {
            // A waiting worker activates once skipWaiting() was called or nothing uses the
            // registration any more (Try Activate).
            self.try_activate(self.reg);
            if !self.held.is_empty() && !self.activating() {
                for job in std::mem::take(&mut self.held) {
                    self.fetch(job);
                }
            }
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

/// What a service worker's importScripts() does with a URL (§6.3.2).
pub enum Import {
    /// The script from the worker's script resource map.
    Stored(String),
    Error(String),
    /// Fetch it with this cache mode (no-cache when the registration's update via cache mode
    /// is "none"), then store it with `store_import`.
    Fetch(crate::net::CacheMode),
}

/// The importScripts() of a service worker (§6.3.2): a script fetched during the first run
/// is stored, and later runs read it from the store; afterwards new URLs are a
/// NetworkError. None for other workers.
pub fn import_script(h: &Host, url: &Url) -> Option<Import> {
    let o = h.sw.borrow().own.clone()?;
    let m = lock();
    let stored = m.worker(o.worker).and_then(|w| w.scripts.iter().find(|(u, _)| *u == url.href()));
    if let Some((_, src)) = stored {
        return Some(Import::Stored(src.clone()));
    }
    if !o.fetching {
        return Some(Import::Error(
            "a service worker can only import new scripts before it is installed".into(),
        ));
    }
    let none = m.worker(o.worker).is_some_and(|w| w.update_via_cache == "none");
    Some(Import::Fetch(if none { crate::net::CacheMode::NoCache } else { crate::net::CacheMode::Default }))
}

/// Store a script a service worker imported during its first run.
pub fn store_import(h: &Host, url: &Url, src: &str) {
    let Some(o) = h.sw.borrow().own.clone() else { return };
    if let Some(w) = lock().worker_mut(o.worker) {
        w.scripts.push((url.href(), src.to_string()));
    }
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
    // §4.2.9 focus() needs a window interaction (a notification's click), which there are
    // none of here.
    op(vm, proto, "focus", 0, |vm, _| rejected(vm, "InvalidAccessError", "focus() needs a user activation"));
    op(vm, proto, "navigate", 1, navigate);
}

/// §4.2.10 `navigate(url)`: the client navigates (`frames::navigate_client`), and the promise
/// resolves with the new document's WindowClient, or null when it's another origin's.
fn navigate(vm: &mut Vm, c: NativeCall) -> R {
    if this_of(vm, &c.this, C::WindowClient).is_err() {
        return crate::idl::rejected_this(vm, "WindowClient");
    }
    let id = client_slot(vm, &c, 0)?;
    let id = rstr(vm, &id)?;
    let input = rstr(vm, &c.arg(0))?;
    let (h, o) = own(vm)?;
    let script_url = h.url.borrow().clone();
    let Ok(url) = Url::parse_with_base(&input, Some(&script_url)) else {
        return rejected(vm, "TypeError", "the URL is invalid");
    };
    // about:blank is refused by name; HTML's navigate loads no other scheme's document here.
    if !matches!(url.scheme(), "http" | "https") {
        return rejected(vm, "TypeError", "a client can't navigate to this URL");
    }
    let target = {
        let m = lock();
        // The client's active service worker must be this one.
        let link =
            m.clients.iter().find(|x| x.id == id && x.controller == Some(o.worker)).map(|x| x.link.clone());
        link.zip(m.worker(o.worker).and_then(|w| w.running.clone()))
    };
    let Some((link, tx)) = target else {
        return rejected(vm, "TypeError", "this service worker doesn't control the client");
    };
    let (p, resolve, reject) = new_promise(vm);
    let job = next_id();
    h.sw.borrow_mut().jobs.insert(job, (resolve, reject));
    // (A client that is gone drops the message, whose reply then rejects.)
    let reply = NavigateReply { job, script_url, tx: Some(tx) };
    link.send(ToClient::Navigate(Box::new((url, reply))));
    Ok(Value::Object(p))
}

/// The clients of this worker's storage key as (info, controlled by this worker).
fn matching_clients(key: &str, worker: u64) -> Vec<(ClientInfo, bool)> {
    let mut m = lock();
    m.prune();
    m.clients.iter().filter(|c| c.key == key).map(|c| (c.info(), c.controller == Some(worker))).collect()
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
        add_lifetime_promise(vm, &h, e, c.arg(0))?;
        Ok(Value::Undefined)
    });
}

/// Add lifetime promise (§4.4.1): `p` keeps event `e` (and its worker) alive until it
/// settles; a rejection is noted for Install and Activate.
fn add_lifetime_promise(vm: &mut Vm, h: &Host, e: ObjRef, p: Value) -> JsResult<()> {
    match h.sw.borrow_mut().extend.iter_mut().find(|x| x.0 == e) {
        Some(x) => x.1 += 1,
        // An event this worker didn't fire has nothing to extend.
        None => return Ok(()),
    }
    let promise_ctor = vm.realm.promise_ctor;
    let p = vm.promise_resolve(&Value::Object(promise_ctor), p)?;
    let ok =
        bb_js::vm::realm::native_with(vm, "", 1, settle, false, vec![Value::Object(e), Value::Bool(true)]);
    let fail =
        bb_js::vm::realm::native_with(vm, "", 1, settle, false, vec![Value::Object(e), Value::Bool(false)]);
    if let Value::Object(po) = p {
        vm.perform_then(po, Value::Object(ok), Value::Object(fail), None);
    }
    Ok(())
}

/// The FetchEvent's respond-with entered flag (an internal field).
const RESPOND_WITH_ENTERED: &str = "[[respondWithEntered]]";

/// §4.5 FetchEvent.
pub fn setup_fetch_event(vm: &mut Vm, proto: ObjRef) {
    crate::events::define_fields(vm, proto, C::FetchEvent, &[]);
    // §4.5.3 respondWith(r).
    op(vm, proto, "respondWith", 1, |vm, c| {
        this_of(vm, &c.this, C::FetchEvent)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        if !crate::events::is_dispatching(vm, e) {
            return crate::exception::throw(
                vm,
                "InvalidStateError",
                "respondWith() must be called during dispatch",
            );
        }
        if matches!(crate::events::get_field(vm, e, RESPOND_WITH_ENTERED), Some(Value::Bool(true))) {
            return crate::exception::throw(vm, "InvalidStateError", "respondWith() was already called");
        }
        let h = host(vm)?;
        let promise_ctor = vm.realm.promise_ctor;
        let p = vm.promise_resolve(&Value::Object(promise_ctor), c.arg(0))?;
        add_lifetime_promise(vm, &h, e, p.clone())?;
        crate::events::stop_immediate_propagation(vm, e);
        crate::events::set_field(vm, e, RESPOND_WITH_ENTERED, Value::Bool(true));
        let ok = bb_js::vm::realm::native_with(vm, "", 1, responded, false, vec![Value::Object(e)]);
        let fail = bb_js::vm::realm::native_with(vm, "", 1, respond_failed, false, vec![Value::Object(e)]);
        if let Value::Object(po) = p {
            vm.perform_then(po, Value::Object(ok), Value::Object(fail), None);
        }
        Ok(Value::Undefined)
    });
}

fn event_slot(vm: &Vm, c: &NativeCall) -> Option<ObjRef> {
    match callee_slots(vm, c.callee).first() {
        Some(Value::Object(e)) => Some(*e),
        _ => None,
    }
}

/// respondWith()'s promise fulfilled: check the response and read its body.
fn responded(vm: &mut Vm, c: NativeCall) -> R {
    let Some(e) = event_slot(vm, &c) else { return Ok(Value::Undefined) };
    let h = host(vm)?;
    let request = {
        let sw = h.sw.borrow();
        sw.fetches.iter().find(|f| f.event == e).map(|f| (f.request_url.clone(), f.mode.clone(), f.redirect))
    };
    let Some((url, mode, redirect)) = request else { return Ok(Value::Undefined) };
    let outcome = match crate::net::take_response(vm, &c.arg(0), &url, &mode, redirect) {
        Ok(Ok(crate::net::RespondedBody::Ready(r))) => FetchOutcome::Respond(Box::new(r.response), r.opaque),
        Ok(Ok(crate::net::RespondedBody::Reading(r, Value::Object(all)))) => {
            if let Some(f) = h.sw.borrow_mut().fetches.iter_mut().find(|f| f.event == e) {
                f.reading = Some(r);
            }
            let ok = bb_js::vm::realm::native_with(vm, "", 1, body_read, false, vec![Value::Object(e)]);
            let fail =
                bb_js::vm::realm::native_with(vm, "", 1, respond_failed, false, vec![Value::Object(e)]);
            vm.perform_then(all, Value::Object(ok), Value::Object(fail), None);
            return Ok(Value::Undefined);
        }
        Ok(Ok(crate::net::RespondedBody::Reading(..))) => {
            FetchOutcome::Error("the body couldn't be read".into())
        }
        Ok(Err(msg)) => FetchOutcome::Error(msg),
        Err(err) => FetchOutcome::Error(describe(vm, err)),
    };
    finish_fetch(vm, &h, e, outcome);
    Ok(Value::Undefined)
}

/// A stream body was read to its end: the response is complete.
fn body_read(vm: &mut Vm, c: NativeCall) -> R {
    let Some(e) = event_slot(vm, &c) else { return Ok(Value::Undefined) };
    let h = host(vm)?;
    let head = h.sw.borrow_mut().fetches.iter_mut().find(|f| f.event == e).and_then(|f| f.reading.take());
    let Some(mut r) = head else { return Ok(Value::Undefined) };
    r.response.body = crate::net::responded_body(vm, &c.arg(0));
    finish_fetch(vm, &h, e, FetchOutcome::Respond(Box::new(r.response), r.opaque));
    Ok(Value::Undefined)
}

/// respondWith()'s promise rejected (or its body failed): a network error.
fn respond_failed(vm: &mut Vm, c: NativeCall) -> R {
    let Some(e) = event_slot(vm, &c) else { return Ok(Value::Undefined) };
    let h = host(vm)?;
    finish_fetch(vm, &h, e, FetchOutcome::Error("respondWith()'s promise was rejected".into()));
    Ok(Value::Undefined)
}

/// Give the fetch behind FetchEvent `e` its answer, and settle the event's `handled`
/// promise: fulfilled when the fetch got a response or went to the network, rejected
/// with a NetworkError otherwise.
fn finish_fetch(vm: &mut Vm, h: &Host, e: ObjRef, outcome: FetchOutcome) {
    let mut st = {
        let mut sw = h.sw.borrow_mut();
        let Some(i) = sw.fetches.iter().position(|f| f.event == e) else { return };
        sw.fetches.remove(i)
    };
    let error = match &outcome {
        FetchOutcome::Error(msg) => Some(msg.clone()),
        _ => None,
    };
    if let Some(link) = st.link.take() {
        link.send(ToClient::Fetch { id: st.id, outcome });
    }
    let (resolve, reject) = st.handled.clone();
    let _ = match error {
        None => vm.call(&resolve, Value::Undefined, vec![Value::Undefined]),
        Some(msg) => {
            let err = crate::exception::make(vm, "NetworkError", &msg);
            vm.call(&reject, Value::Undefined, vec![err])
        }
    };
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

// ---- static routing (§4.5 InstallEvent.addRoutes, Handle Fetch's router steps) ----

/// A RouterSource (§4.5).
#[derive(Clone, Debug, PartialEq)]
enum RouterSource {
    Network,
    /// "cache", or a RouterSourceDict (with its cacheName when given).
    Cache(Option<String>),
    FetchEvent,
    RaceNetworkAndFetchHandler,
}

/// A RouterCondition (§4.5), with its urlPattern built (Parse URL Pattern).
#[derive(Clone, Default)]
struct RouterCondition {
    url_pattern: Option<Arc<crate::urlpattern::UrlPattern>>,
    method: Option<String>,
    mode: Option<String>,
    destination: Option<String>,
    /// runningStatus: true for "running".
    running: Option<bool>,
    or: Option<Vec<RouterCondition>>,
    not: Option<Box<RouterCondition>>,
}

#[derive(Clone)]
struct RouterRule {
    condition: RouterCondition,
    source: RouterSource,
}

const REQUEST_MODES: [&str; 4] = ["navigate", "same-origin", "no-cors", "cors"];
const REQUEST_DESTINATIONS: [&str; 21] = [
    "",
    "audio",
    "audioworklet",
    "document",
    "embed",
    "font",
    "frame",
    "iframe",
    "image",
    "json",
    "manifest",
    "object",
    "paintworklet",
    "report",
    "script",
    "sharedworker",
    "style",
    "track",
    "video",
    "worker",
    "xslt",
];

/// A RouterCondition dictionary (WebIDL: members in lexicographic order), with the urlPattern
/// built against `base` (the service worker's script URL). Ok(None) where Verify Router
/// Condition would return false because the pattern doesn't build or has regexp groups.
fn router_condition(vm: &mut Vm, v: &Value, base: &str, depth: usize) -> JsResult<Option<RouterCondition>> {
    if !v.is_nullish() && !matches!(v, Value::Object(_)) {
        return vm.type_error("a RouterCondition must be a dictionary");
    }
    if depth > 64 {
        return vm.type_error("the RouterCondition is nested too deeply");
    }
    let enum_member = |vm: &mut Vm, name: &'static str, values: &[&str]| -> JsResult<Option<String>> {
        let x = dict_get(vm, v, name)?;
        if x.is_undefined() {
            return Ok(None);
        }
        let s = rstr(vm, &x)?;
        if !values.contains(&s.as_str()) {
            return vm.type_error(&format!("'{s}' is not a valid {name}"));
        }
        Ok(Some(s))
    };
    let mut c = RouterCondition::default();
    let mut valid = true;
    let not = dict_get(vm, v, "not")?;
    if !not.is_undefined() {
        match router_condition(vm, &not, base, depth + 1)? {
            Some(n) => c.not = Some(Box::new(n)),
            None => valid = false,
        }
    }
    let or = dict_get(vm, v, "or")?;
    if !or.is_undefined() {
        let items = crate::host::sequence(vm, &or)?;
        let mut list = Vec::new();
        for item in items {
            match router_condition(vm, &item, base, depth + 1)? {
                Some(x) => list.push(x),
                None => valid = false,
            }
        }
        c.or = Some(list);
    }
    c.destination = enum_member(vm, "requestDestination", &REQUEST_DESTINATIONS)?;
    let method = dict_get(vm, v, "requestMethod")?;
    if !method.is_undefined() {
        c.method = Some(crate::net::byte_string(vm, &method)?);
    }
    c.mode = enum_member(vm, "requestMode", &REQUEST_MODES)?;
    c.running = enum_member(vm, "runningStatus", &["running", "not-running"])?.map(|s| s == "running");
    let pattern = dict_get(vm, v, "urlPattern")?;
    if !pattern.is_undefined() {
        match crate::urlpattern::build(vm, &pattern, base)? {
            Ok(p) if !p.has_regexp_groups() => c.url_pattern = Some(p),
            _ => valid = false,
        }
    }
    Ok(valid.then_some(c))
}

/// Verify Router Condition for the parts the conversion didn't check.
fn verify_condition(c: &RouterCondition) -> bool {
    let mut has = c.url_pattern.is_some();
    if let Some(m) = &c.method {
        if !crate::net::is_method(m) || crate::net::is_forbidden_method(m) {
            return false;
        }
        has = true;
    }
    has |= c.mode.is_some() || c.destination.is_some() || c.running.is_some();
    if let Some(or) = &c.or {
        if has || !or.iter().all(verify_condition) {
            return false;
        }
        has = true;
    }
    if let Some(not) = &c.not {
        if has || !verify_condition(not) {
            return false;
        }
        has = true;
    }
    has
}

/// Count Router Inner Conditions: (remaining count, quota exceeded).
fn count_conditions(c: &RouterCondition, count: &mut u32, depth: u32) -> bool {
    *count = count.saturating_sub(1);
    if *count == 0 || depth == 0 {
        return false;
    }
    if let Some(or) = &c.or {
        return or.iter().all(|x| count_conditions(x, count, depth - 1));
    }
    if let Some(not) = &c.not {
        return count_conditions(not, count, depth - 1);
    }
    true
}

/// Check Router Registration Limit.
fn within_router_limit(rules: &[RouterRule]) -> bool {
    let mut count = 1024;
    rules.iter().all(|r| count_conditions(&r.condition, &mut count, 10))
}

/// What a request looks like to the router.
struct RoutedRequest<'a> {
    url: &'a Url,
    method: &'a str,
    mode: &'a str,
    destination: &'a str,
}

/// Match Router Condition.
fn match_condition(c: &RouterCondition, running: bool, r: &RoutedRequest) -> bool {
    if let Some(or) = &c.or {
        return or.iter().any(|x| match_condition(x, running, r));
    }
    if let Some(not) = &c.not {
        return !match_condition(not, running, r);
    }
    if c.url_pattern.as_ref().is_some_and(|p| !p.test_url(r.url)) {
        return false;
    }
    if c.method.as_ref().is_some_and(|m| crate::net::normalize_method(m) != r.method) {
        return false;
    }
    if c.mode.as_ref().is_some_and(|m| m != r.mode) {
        return false;
    }
    if c.destination.as_ref().is_some_and(|d| d != r.destination) {
        return false;
    }
    c.running.is_none_or(|want| want == running)
}

/// Get Router Source for `worker`'s rules.
fn router_source(worker: u64, r: &RoutedRequest) -> Option<RouterSource> {
    let (rules, running) = {
        let m = lock();
        let w = m.worker(worker)?;
        if w.routes.is_empty() {
            return None;
        }
        (w.routes.clone(), w.running.is_some())
    };
    rules.iter().find(|rule| match_condition(&rule.condition, running, r)).map(|rule| rule.source.clone())
}

/// What Handle Fetch does with a request that the router sends somewhere: go to the network,
/// or answer from a cache (None: dispatch a fetch event as usual).
enum Routed {
    Network,
    Response(FetchOutcome),
}

fn route(worker: u64, key: &str, r: &RoutedRequest, headers: &[(String, String)]) -> Option<Routed> {
    match router_source(worker, r)? {
        RouterSource::Network => Some(Routed::Network),
        RouterSource::Cache(name) => {
            // A cache miss goes to the network (Handle Fetch returns its timing info).
            let hit = crate::cache::router_lookup(key, name.as_deref(), r.url, r.method, headers, r.mode);
            Some(match hit {
                Some(s) => {
                    let ty = (s.ty != "default").then(|| s.ty.clone());
                    let resp = crate::net::HttpResponse {
                        url: Url::parse(&s.url).unwrap_or_else(|_| r.url.clone()),
                        status: s.status,
                        status_text: s.status_text,
                        headers: s.headers,
                        body: s.body.unwrap_or_default(),
                        body_error: None,
                        timing: None,
                    };
                    Routed::Response(FetchOutcome::Respond(Box::new(resp), ty))
                }
                None => Routed::Network,
            })
        }
        // TODO(Service Workers Handle Fetch "race-network-and-fetch-handler"): the network
        // request doesn't race the fetch event yet; the fetch event answers.
        RouterSource::FetchEvent | RouterSource::RaceNetworkAndFetchHandler => None,
    }
}

/// The set of event types to handle (Run Service Worker step: the global's event listener
/// types after its first evaluation) contains fetch.
fn global_handles_fetch(vm: &Vm, h: &Host) -> bool {
    let g = vm.realm.global;
    h.listeners.borrow().get(&g).is_some_and(|l| l.iter().any(|l| l.ty == "fetch" && !l.removed.get()))
}

pub fn setup_install_event(vm: &mut Vm, proto: ObjRef) {
    // §4.5.1 addRoutes(rules).
    op(vm, proto, "addRoutes", 1, |vm, c| {
        this_of(vm, &c.this, C::InstallEvent)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let p = vm.new_promise(None);
        let (resolve, reject) = vm.create_resolving_functions(p);
        let result = (|| -> JsResult<Result<Vec<RouterRule>, &'static str>> {
            let (_, o) = own(vm)?;
            let base = lock().worker(o.worker).map(|w| w.script_url.clone()).unwrap_or_default();
            let handles_fetch = lock().worker(o.worker).is_some_and(|w| w.handles_fetch);
            let v = c.arg(0);
            // (RouterRule or sequence<RouterRule>): an iterable object is a sequence.
            let items = if crate::host::is_iterable(vm, &v) {
                crate::host::sequence(vm, &v)?
            } else {
                vec![v.clone()]
            };
            let mut rules = Vec::new();
            for item in items {
                if !item.is_nullish() && !matches!(item, Value::Object(_)) {
                    return vm.type_error("a RouterRule must be a dictionary");
                }
                let cond = dict_get(vm, &item, "condition")?;
                if cond.is_undefined() {
                    return vm.type_error("a RouterRule needs a condition");
                }
                let condition = router_condition(vm, &cond, &base, 0)?;
                let src = dict_get(vm, &item, "source")?;
                if src.is_undefined() {
                    return vm.type_error("a RouterRule needs a source");
                }
                let source = if src.is_nullish() || matches!(src, Value::Object(_)) {
                    let name = dict_get(vm, &src, "cacheName")?;
                    RouterSource::Cache(if name.is_undefined() { None } else { Some(rstr(vm, &name)?) })
                } else {
                    match rstr(vm, &src)?.as_str() {
                        "cache" => RouterSource::Cache(None),
                        "fetch-event" => RouterSource::FetchEvent,
                        "network" => RouterSource::Network,
                        "race-network-and-fetch-handler" => RouterSource::RaceNetworkAndFetchHandler,
                        other => return vm.type_error(&format!("'{other}' is not a RouterSourceEnum")),
                    }
                };
                let Some(condition) = condition.filter(verify_condition) else {
                    return Ok(Err("the router condition is invalid"));
                };
                if matches!(source, RouterSource::FetchEvent | RouterSource::RaceNetworkAndFetchHandler)
                    && !handles_fetch
                {
                    return Ok(Err("the service worker has no fetch event handler"));
                }
                rules.push(RouterRule { condition, source });
            }
            Ok(Ok(rules))
        })();
        let rules = match result {
            Ok(Ok(rules)) => rules,
            Ok(Err(msg)) => {
                let err = vm.error(bb_js::vm::ErrorKind::Type, msg);
                vm.call(&reject, Value::Undefined, vec![err])?;
                return Ok(Value::Object(p));
            }
            Err(e) if vm.terminated => return Err(e),
            Err(e) => {
                vm.call(&reject, Value::Undefined, vec![e])?;
                return Ok(Value::Object(p));
            }
        };
        // The event's lifetime extends until the promise settles (always fulfilled, so a
        // failed registration doesn't fail the install).
        let h = host(vm)?;
        let lifetime = vm.new_promise(None);
        let (lifetime_resolve, _) = vm.create_resolving_functions(lifetime);
        add_lifetime_promise(vm, &h, e, Value::Object(lifetime))?;
        let (_, o) = own(vm)?;
        let ok = {
            let mut m = lock();
            match m.worker_mut(o.worker) {
                Some(w) => {
                    let mut all = w.routes.clone();
                    all.extend(rules);
                    let ok = within_router_limit(&all);
                    if ok {
                        w.routes = all;
                    }
                    ok
                }
                None => false,
            }
        };
        let (f, arg) = if ok {
            (resolve, Value::Undefined)
        } else {
            (reject, vm.error(bb_js::vm::ErrorKind::Type, "too many router conditions"))
        };
        h.tasks.borrow_mut().push_back(crate::host::Task::Call(f, Value::Undefined, vec![arg]));
        h.tasks.borrow_mut().push_back(crate::host::Task::Call(
            lifetime_resolve,
            Value::Undefined,
            vec![Value::Undefined],
        ));
        Ok(Value::Object(p))
    });
}
