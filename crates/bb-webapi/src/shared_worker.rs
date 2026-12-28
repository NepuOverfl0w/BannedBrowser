//! Shared workers (HTML §10.2.6.4 SharedWorker, §10.2.1.3 SharedWorkerGlobalScope). The
//! shared worker manager is process-wide: a worker is found again by its constructor's
//! origin, its constructor URL and its name, so every window of the process that asks for
//! the same one connects to the same thread. Each `new SharedWorker()` makes an entangled
//! pair of MessagePorts: the outside port is `worker.port`, the inside port travels to the
//! worker thread and arrives with a `connect` event.
//!
//! A shared worker lives while one of the windows that connected to it does (each
//! connection holds a token the window keeps; HTML §10.2.3 "closing orphan workers"), or
//! until it calls `close()`. One made with `extendedLifetime` outlives its last window for
//! a while (`EXTENDED_LIFETIME`), so a page navigating between documents finds it again.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::exception::throw;
use crate::host::{dict_get, host, js, rstr, this_of, Embedder, Host, Task};
use crate::idl::attr;
use crate::trusted_types::{compliant, Input, Type};
use crate::worker::{FromWorker, WorkerEmbedder, WorkerLink, WorkerNet};

type R = JsResult<Value>;

/// How often a shared worker with nothing to do checks that a window still holds it.
const OWNER_CHECK: Duration = Duration::from_millis(250);

/// How long a shared worker made with `extendedLifetime: true` stays after its last window
/// went away (HTML leaves the time to the user agent), in its own clock's milliseconds.
const EXTENDED_LIFETIME_MS: f64 = 10_000.0;

/// A connection on its way to a shared worker: the inside port, the way back to the
/// SharedWorker object's window, and that window's token.
pub(crate) struct Connect {
    port: Box<dyn std::any::Any + Send>,
    link: WorkerLink,
    owner: Weak<()>,
}

pub(crate) enum ToShared {
    Connect(Connect),
    /// Something for the worker's loop to look at.
    Wake,
}

/// A running shared worker, as the manager knows it.
struct Entry {
    origin: String,
    url: String,
    name: String,
    module: bool,
    credentials: String,
    /// SharedWorkerOptions `extendedLifetime`.
    extended: bool,
    tx: Sender<ToShared>,
    /// Set once the worker stops (closing, or every window left).
    closing: Arc<AtomicBool>,
}

/// The shared worker manager's list of SharedWorkerGlobalScopes.
static MANAGER: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// A SharedWorker object's side, in its window's Host.
pub struct SharedHandle {
    pub obj: ObjRef,
    rx: Receiver<FromWorker>,
    /// While the window holds this, the worker has an owner.
    _owner: Arc<()>,
    /// The worker's closing flag (set when it stops; set from the start when it never ran).
    closing: Arc<AtomicBool>,
}

impl SharedHandle {
    pub fn running(&self) -> bool {
        !self.closing.load(Ordering::SeqCst)
    }
}

/// `new SharedWorker(scriptURL, options)` (HTML §10.2.6.4).
pub fn shared_worker_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("SharedWorker requires 'new'") };
    if c.args.is_empty() {
        return vm.type_error("SharedWorker needs a script URL");
    }
    let script = Input::from_url(vm, &c.arg(0))?;
    // (DOMString or SharedWorkerOptions): a string is the name.
    let opts = c.arg(1);
    let (name, module, credentials, extended) = match &opts {
        Value::Undefined | Value::Null | Value::Object(_) => {
            let credentials = crate::worker::worker_credentials(vm, &opts)?;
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
            let extended = dict_get(vm, &opts, "extendedLifetime")?;
            let extended = vm.to_boolean(&extended);
            (name, module, credentials, extended)
        }
        v => (rstr(vm, v)?, false, "same-origin".to_string(), false),
    };
    let h = host(vm)?;
    let href = compliant(vm, &h, Type::ScriptUrl, &script, "SharedWorker constructor")?;
    let Some(url) = crate::host::encoding_parse_url(&h, h.main(), &href) else {
        return throw(vm, "SyntaxError", &format!("'{href}' is not a valid URL"));
    };
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::SharedWorker),
    };
    let id = h.workers.borrow().shared.len() as u64;
    let o = vm.new_host_object(Some(proto), C::SharedWorker as u32, id, false);
    let (port, inside) = crate::port::pair_for_transfer(vm, &h);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![Value::Object(port)];
    }
    let (from_tx, from_rx) = channel::<FromWorker>();
    let link = WorkerLink::new(from_tx, h.embedder.waker(), h.workers.borrow().pending.clone());
    let owner = Arc::new(());
    let error = |h: &Host| {
        h.tasks.borrow_mut().push_back(Task::Event(Value::Object(o), "error".into(), false, false))
    };
    let handle =
        |closing: Arc<AtomicBool>| SharedHandle { obj: o, rx: from_rx, _owner: owner.clone(), closing };
    let never = || Arc::new(AtomicBool::new(true));
    // The script must be same origin (data: and blob: URLs too, the latter by their creator):
    // fetching it fails otherwise.
    let own = crate::worker::creator_origin(&h);
    let same = url.scheme() == "data" || url.scheme() == "blob" || url.origin().same_origin(&own);
    if crate::worker::refused(vm, &h, &url, "sharedworker") || !same {
        h.workers.borrow_mut().shared.push(handle(never()));
        error(&h);
        return Ok(Value::Object(o));
    }
    // HTML §10.2.6.4 SharedWorker(): the same constructor origin, URL, name and storage
    // key (the partition: private windows and profiles don't share shared workers).
    // With partitioned storage (CHIPS), the creator's top-level site is part of the key.
    let partition = h.embedder.storage_partition();
    let top_site = crate::net::site_for_cookies(&h);
    let top_key = top_site.as_ref().map(|u| u.origin().serialize()).unwrap_or_default();
    let origin = format!("{} {} {}", own.serialize(), partition, top_key);
    let connect = Connect { port: inside, link, owner: Arc::downgrade(&owner) };
    let Ok(mut mgr) = MANAGER.lock() else {
        h.workers.borrow_mut().shared.push(handle(never()));
        error(&h);
        return Ok(Value::Object(o));
    };
    mgr.retain(|e| !e.closing.load(Ordering::SeqCst));
    let found = mgr.iter().position(|e| e.origin == origin && e.url == url.href() && e.name == name);
    let connect = match found {
        // Another type, credentials mode or lifetime than the running worker's: an error
        // event, and no connection.
        Some(i)
            if mgr[i].module != module
                || mgr[i].credentials != credentials
                || mgr[i].extended != extended =>
        {
            drop(mgr);
            h.workers.borrow_mut().shared.push(handle(never()));
            error(&h);
            return Ok(Value::Object(o));
        }
        Some(i) => {
            let closing = mgr[i].closing.clone();
            match mgr[i].tx.send(ToShared::Connect(connect)) {
                Ok(()) => {
                    drop(mgr);
                    h.workers.borrow_mut().shared.push(handle(closing));
                    return Ok(Value::Object(o));
                }
                // Its thread is gone: start another.
                Err(std::sync::mpsc::SendError(m)) => {
                    mgr.remove(i);
                    match m {
                        ToShared::Connect(c) => c,
                        ToShared::Wake => return Ok(Value::Object(o)),
                    }
                }
            }
        }
        None => connect,
    };
    // A new SharedWorkerGlobalScope (HTML §10.2.4 "run a worker" with is shared true).
    let source = if url.scheme() == "blob" {
        let req = crate::net::HttpRequest {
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
    let (tx, rx) = channel::<ToShared>();
    let closing = Arc::new(AtomicBool::new(false));
    let start = SharedStart {
        url: url.clone(),
        source,
        name: name.clone(),
        module,
        credentials: crate::net::credentials_for(&h, if module { &credentials } else { "same-origin" }),
        creator_origin: own,
        policies: (**h.integrity_policies.borrow()).clone(),
        net: h.embedder.worker_net(),
        ua: h.embedder.user_agent(),
        origin_ms: h.embedder.time_origin_ms() + h.embedder.now_ms(),
        rx,
        self_tx: tx.clone(),
        closing: closing.clone(),
        first: connect,
        partition,
        extended,
        referrer: crate::net::client_referrer(&h),
        referrer_policy: crate::net::document_referrer_policy(&h).unwrap_or_default(),
        top_site,
    };
    if !crate::worker::reserve_thread() {
        drop(mgr);
        h.workers.borrow_mut().shared.push(handle(never()));
        error(&h);
        return Ok(Value::Object(o));
    }
    let spawned =
        std::thread::Builder::new().name("bb-shared-worker".into()).stack_size(64 << 20).spawn(move || {
            run_shared(start);
            crate::worker::release_thread();
        });
    if spawned.is_err() {
        crate::worker::release_thread();
        drop(mgr);
        h.workers.borrow_mut().shared.push(handle(never()));
        error(&h);
        return Ok(Value::Object(o));
    }
    mgr.push(Entry {
        origin,
        url: url.href(),
        name,
        module,
        credentials,
        extended,
        tx,
        closing: closing.clone(),
    });
    drop(mgr);
    h.workers.borrow_mut().shared.push(handle(closing));
    // "run a worker": the outside port's message queue is enabled.
    crate::port::enable(&h, port);
    Ok(Value::Object(o))
}

fn shared_this(vm: &mut Vm, c: &NativeCall) -> JsResult<ObjRef> {
    this_of(vm, &c.this, C::SharedWorker)?;
    match c.this {
        Value::Object(o) => Ok(o),
        _ => vm.type_error("not a SharedWorker"),
    }
}

pub fn setup_shared_worker(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "port",
        |vm, c| {
            let o = shared_this(vm, &c)?;
            Ok(vm.host_obj(o).and_then(|ho| ho.slots.first().cloned()).unwrap_or(Value::Null))
        },
        None,
    );
    crate::events::setup_named_handlers(vm, proto, &["onerror"]);
}

/// What shared workers sent this window (load failures, console lines); whether any.
pub fn poll(vm: &mut Vm, h: &Host) -> bool {
    let mut got: Vec<(ObjRef, FromWorker)> = Vec::new();
    {
        let st = h.workers.borrow();
        for sh in &st.shared {
            while let Ok(m) = sh.rx.try_recv() {
                crate::port::uncount(&st.pending);
                got.push((sh.obj, m));
            }
        }
    }
    let any = !got.is_empty();
    for (o, m) in got {
        let r = match m {
            FromWorker::Refused(r) => {
                crate::violation::refused(vm, h, r);
                Ok(())
            }
            FromWorker::LoadFailed(why) => {
                log::info!("a shared worker's script couldn't load: {why}");
                crate::events::fire(vm, h, Value::Object(o), "error", false, false).map(|_| ())
            }
            FromWorker::Console(lines) => {
                h.console.borrow_mut().extend(lines.into_iter().map(|l| format!("[shared worker] {l}")));
                Ok(())
            }
            _ => Ok(()),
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

// ---- the worker's side ----

struct SharedStart {
    url: Url,
    source: Option<Result<String, String>>,
    name: String,
    module: bool,
    credentials: crate::net::Credentials,
    creator_origin: bb_url::Origin,
    policies: crate::integrity_policy::Policies,
    net: Option<Arc<dyn WorkerNet>>,
    ua: String,
    origin_ms: f64,
    rx: Receiver<ToShared>,
    self_tx: Sender<ToShared>,
    closing: Arc<AtomicBool>,
    first: Connect,
    partition: String,
    extended: bool,
    /// The creator's referrer and referrer policy for the entry script request.
    referrer: Option<Url>,
    referrer_policy: String,
    /// The creator's site for cookies (its top-level site).
    top_site: Option<Url>,
}

/// Leave the manager's list (under its lock, so no connection is sent to a worker that is
/// going away): the connections that came in meanwhile, if any, instead.
fn leave_manager(closing: &AtomicBool, rx: &Receiver<ToShared>) -> Vec<Connect> {
    let Ok(mut mgr) = MANAGER.lock() else {
        closing.store(true, Ordering::SeqCst);
        return Vec::new();
    };
    let mut late = Vec::new();
    while let Ok(m) = rx.try_recv() {
        if let ToShared::Connect(c) = m {
            late.push(c);
        }
    }
    if late.is_empty() {
        closing.store(true, Ordering::SeqCst);
        mgr.retain(|e| !std::ptr::eq(Arc::as_ptr(&e.closing), closing));
    }
    late
}

/// Every window waiting for this worker gets the error.
fn failed(mut links: Vec<WorkerLink>, closing: &AtomicBool, rx: &Receiver<ToShared>, why: &str) {
    while !links.is_empty() {
        for l in &links {
            l.send(FromWorker::LoadFailed(why.into()));
        }
        links = leave_manager(closing, rx).into_iter().map(|c| c.link).collect();
    }
}

fn run_shared(s: SharedStart) {
    let self_tx = Mutex::new(s.self_tx);
    let wake: crate::worker::Waker = Arc::new(move || {
        if let Ok(tx) = self_tx.lock() {
            let _ = tx.send(ToShared::Wake);
        }
    });
    let script_credentials =
        if s.module { s.credentials.clone() } else { crate::net::Credentials::SameOrigin(s.url.origin()) };
    let emb = Rc::new(
        WorkerEmbedder::new(s.net, s.origin_ms, s.ua, wake, s.creator_origin, script_credentials)
            .with_partition(s.partition),
    );
    let mut links: Vec<WorkerLink> = vec![s.first.link.clone()];
    // HTML §10.2.4 "run a worker" step 12: fetch the script; the worker global scope's URL
    // is the response's URL (after redirects).
    emb.set_referrer(s.referrer.clone(), s.referrer_policy.clone());
    emb.set_top_site(s.top_site.clone());
    let fetched = match s.source {
        Some(r) => r.map(|src| (src, s.url.clone(), Vec::new())),
        None => emb.fetch_worker_script(&s.url, s.credentials),
    };
    let link = s.first.link.clone();
    let creator = crate::worker::Creator::new(&s.policies, "sharedworker", move |r| {
        link.send(FromWorker::Refused(r));
    });
    let fetched = match fetched {
        Ok((_, url, _)) if creator.refuses_end(&s.url, &url) => Err(crate::violation::BLOCKED.into()),
        r => r,
    };
    let (src, url, headers) = match fetched {
        Ok(t) => t,
        Err(e) => return failed(links, &s.closing, &s.rx, &e),
    };
    // Its policy container: the response's Referrer-Policy; its scripts' referrer: itself.
    let policy = crate::worker::referrer_policy_header(&headers);
    let worker_policy = policy.clone().unwrap_or_default();
    emb.set_referrer(Some(url.clone()), worker_policy.clone());
    let mut w = crate::Window::new_shared_worker(url.clone(), emb.clone(), &s.name);
    *w.host.worker_top_site.borrow_mut() = s.top_site.clone();
    *w.host.header_referrer_policy.borrow_mut() = policy;
    let local = matches!(s.url.scheme(), "blob" | "data");
    crate::integrity_policy::declare_worker(&w.host, (!local).then_some(&headers), s.policies);
    if s.module {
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
            None => return failed(links, &s.closing, &s.rx, "its module graph couldn't load"),
        }
    } else {
        w.run_script(&src);
    }
    let mut owners: Vec<Weak<()>> = Vec::new();
    // When the last window went away, for a worker with an extended lifetime.
    let mut orphaned: Option<f64> = None;
    links.clear();
    connect(&mut w, s.first, &mut owners, &mut links);
    loop {
        w.run_tasks();
        let lines = w.take_console();
        if !lines.is_empty() {
            links.retain(|l| l.send(FromWorker::Console(lines.clone())));
        }
        if w.host.closing.get() {
            let late = leave_manager(&s.closing, &s.rx);
            // Connections that raced with close() find no worker (HTML: the closing flag
            // keeps them from matching); their windows' ports just stay quiet.
            drop(late);
            s.closing.store(true, Ordering::SeqCst);
            break;
        }
        // Network/port completions wake this queue; unfinished I/O must not
        // turn the event loop into a zero-timeout busy poll.
        let wait = if !w.host.tasks.borrow().is_empty() {
            Duration::ZERO
        } else {
            w.next_timer_due()
                .map(|due| Duration::from_secs_f64(((due - emb.now_ms()).max(0.0)) / 1000.0))
                .map_or(OWNER_CHECK, |d| d.min(OWNER_CHECK))
        };
        match s.rx.recv_timeout(wait) {
            Ok(ToShared::Connect(c)) => connect(&mut w, c, &mut owners, &mut links),
            Ok(ToShared::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // HTML §10.2.3: a worker no window holds closes (an extended one after a while).
        owners.retain(|o| o.strong_count() > 0);
        if owners.is_empty() && s.extended {
            let now = emb.now_ms();
            if now - *orphaned.get_or_insert(now) < EXTENDED_LIFETIME_MS {
                continue;
            }
        }
        if !owners.is_empty() {
            orphaned = None;
        }
        if owners.is_empty() {
            let late = leave_manager(&s.closing, &s.rx);
            if late.is_empty() {
                break;
            }
            for c in late {
                connect(&mut w, c, &mut owners, &mut links);
            }
        }
    }
}

/// A connection arrives: its inside port, in a `connect` MessageEvent (data "", ports and
/// source the port), as "run a worker" and the SharedWorker constructor queue it.
fn connect(w: &mut crate::Window, c: Connect, owners: &mut Vec<Weak<()>>, links: &mut Vec<WorkerLink>) {
    owners.push(c.owner);
    links.push(c.link);
    let h = w.host.clone();
    let vm = &mut w.vm;
    vm.terminated = false;
    vm.fuel = Some(crate::SCRIPT_FUEL);
    let r = crate::port::receive(vm, c.port).and_then(|port| {
        let g = h.window.get().map_or(Value::Undefined, Value::Object);
        crate::worker::fire_message_full(vm, &h, g, "connect", js(""), "", port.clone(), vec![port])
    });
    if let Err(e) = r {
        if !vm.terminated {
            crate::events::report_exception(vm, e);
        }
    }
    vm.terminated = false;
    vm.run_jobs();
}
