//! Indexed Database API 3.0 (w3c.github.io/IndexedDB) in windows and workers.
//!
//! The databases live in the process-wide [`world`]; each agent (a window's or worker's
//! Host) keeps its connections, transactions, requests, store and index handles, cursors
//! and key ranges in an [`Agent`], whose ids are the host objects' payloads. Requests run in
//! [`poll`], which the event loop calls: it starts transactions the scheduler allows, runs
//! their requests in the order they were placed (one task each: the operation, then its
//! success or error event), commits transactions that have nothing left to do, and moves
//! open and delete requests through their connection queue (versionchange, blocked,
//! upgradeneeded).

pub mod key;
pub mod world;

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver};

use bb_js::vm::clone::{Ser, Serialized};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::{dict_get, host, js, this_of, Host};
use crate::idl::{attr, op};
use key::{Key, KeyPath, Range};
use world::{world, Mode, Msg, Name};

type R = JsResult<Value>;

/// A transaction's state (§2.7).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TxState {
    Active,
    Inactive,
    Committing,
    Finished,
}

/// Cursor directions (§2.10).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dir {
    Next,
    NextUnique,
    Prev,
    PrevUnique,
}

impl Dir {
    fn name(self) -> &'static str {
        match self {
            Dir::Next => "next",
            Dir::NextUnique => "nextunique",
            Dir::Prev => "prev",
            Dir::PrevUnique => "prevunique",
        }
    }
    fn parse(s: &str) -> Option<Dir> {
        Some(match s {
            "next" => Dir::Next,
            "nextunique" => Dir::NextUnique,
            "prev" => Dir::Prev,
            "prevunique" => Dir::PrevUnique,
            _ => return None,
        })
    }
}

struct Conn {
    obj: ObjRef,
    wid: u64,
    key: (String, Name),
    version: u64,
    /// The connection's object store set (§2.2).
    store_names: Vec<Name>,
    close_pending: bool,
    closed: bool,
}

struct Tx {
    obj: ObjRef,
    wid: u64,
    conn: usize,
    scope: Vec<Name>,
    mode: Mode,
    state: TxState,
    started: bool,
    durability: &'static str,
    error: Value,
    /// Requests placed and not yet answered, in order.
    pending: VecDeque<usize>,
    /// Store handles by name (objectStore() returns the same object).
    stores: Vec<(Name, usize)>,
    /// Created in the current task (§2.7 "cleanup event loop").
    cleanup: bool,
    /// The open request this upgrade transaction belongs to.
    upgrade: Option<usize>,
    /// Its complete or abort event has been dispatched: an upgrade transaction is no longer
    /// the connection's running one.
    ended: bool,
    /// The connection's version and object store set before this upgrade.
    before: Option<(u64, Vec<Name>)>,
    aborted: bool,
}

/// What a request does when it runs (§5.6 "asynchronously execute a request").
enum OpKind {
    Put {
        store: usize,
        value: Ser,
        key: Option<Key>,
        no_overwrite: bool,
        inject: bool,
    },
    Get {
        store: usize,
        index: Option<usize>,
        range: Range,
        what: What,
    },
    GetAll {
        store: usize,
        index: Option<usize>,
        range: Range,
        count: u32,
        what: All,
        dir: Dir,
    },
    Count {
        store: usize,
        index: Option<usize>,
        range: Range,
    },
    Delete {
        store: usize,
        range: Range,
    },
    Clear {
        store: usize,
    },
    /// Index the store's records for a new index (§4.5 createIndex step 13, which runs in
    /// the transaction's request order); a uniqueness clash aborts the transaction.
    Populate {
        store: usize,
        index: usize,
    },
    Iterate {
        cursor: usize,
        key: Option<Key>,
        primary: Option<Key>,
        count: u32,
    },
}

/// What getAll(), getAllKeys() and getAllRecords() answer with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum All {
    Values,
    Keys,
    Records,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    Value,
    Key,
}

struct Req {
    obj: ObjRef,
    tx: Option<usize>,
    source: Value,
    done: bool,
    result: Value,
    error: Value,
    op: Option<OpKind>,
    open: Option<Open>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Queued,
    Notified,
    Blocked,
    Upgrading,
    Done,
}

struct Open {
    delete: bool,
    version: Option<u64>,
    key: (String, Name),
    qid: u64,
    stage: Stage,
    conn: Option<usize>,
    old: u64,
    new: u64,
}

struct StoreH {
    obj: ObjRef,
    tx: usize,
    name: Name,
    /// The name it had when the upgrade began (None: created in this upgrade).
    original: Option<Name>,
    deleted: bool,
    indexes: Vec<(Name, usize)>,
    /// keyPath as script first read it (the same array each time).
    key_path: Value,
}

struct IndexH {
    obj: ObjRef,
    store: usize,
    name: Name,
    original: Option<Name>,
    deleted: bool,
    key_path: Value,
}

struct Cursor {
    obj: ObjRef,
    tx: usize,
    store: usize,
    index: Option<usize>,
    dir: Dir,
    range: Range,
    position: Option<Key>,
    store_position: Option<Key>,
    key: Option<Key>,
    primary: Option<Key>,
    value: Option<Ser>,
    /// The key, primary key and value as script last saw them (same objects each read).
    cache: [Value; 3],
    got_value: bool,
    key_only: bool,
    request: usize,
}

/// A window's or worker's Indexed Database state.
#[derive(Default)]
pub struct Agent {
    id: u64,
    rx: Option<Receiver<Msg>>,
    factory: Option<ObjRef>,
    conns: Vec<Conn>,
    txs: Vec<Tx>,
    reqs: Vec<Req>,
    /// Requests waiting to run, in the order they were placed.
    queue: VecDeque<usize>,
    /// Open and delete requests in progress.
    opens: Vec<usize>,
    stores: Vec<StoreH>,
    indexes: Vec<IndexH>,
    cursors: Vec<Cursor>,
    ranges: Vec<Range>,
    /// Events an abort queued (§5.8 steps 5-6), fired as tasks.
    fires: VecDeque<Fire>,
}

/// A queued part of an abort.
enum Fire {
    /// The error event at an unanswered request.
    RequestError(usize),
    /// The abort event at the transaction.
    Abort(usize),
    /// The end of an aborted upgrade's open request (request, transaction).
    UpgradeDone(usize, usize),
}

impl Agent {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.factory);
        out.extend(self.conns.iter().map(|c| c.obj));
        for t in &self.txs {
            out.push(t.obj);
            if let Value::Object(o) = &t.error {
                out.push(*o);
            }
        }
        for r in &self.reqs {
            out.push(r.obj);
            for v in [&r.source, &r.result, &r.error] {
                if let Value::Object(o) = v {
                    out.push(*o);
                }
            }
        }
        for v in self
            .stores
            .iter()
            .map(|s| (s.obj, &s.key_path))
            .chain(self.indexes.iter().map(|i| (i.obj, &i.key_path)))
        {
            out.push(v.0);
            if let Value::Object(o) = v.1 {
                out.push(*o);
            }
        }
        for c in &self.cursors {
            out.push(c.obj);
            for v in &c.cache {
                if let Value::Object(o) = v {
                    out.push(*o);
                }
            }
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if self.id != 0 {
            world().drop_agent(self.id);
        }
    }
}

/// The agent's id in the world, registering it on first use.
fn agent_id(h: &Host) -> u64 {
    let mut a = h.idb.borrow_mut();
    if a.id != 0 {
        return a.id;
    }
    let (tx, rx) = channel();
    let mut w = world();
    let id = w.next_id();
    w.agents.insert(id, world::AgentLink { tx, wake: h.embedder.waker() });
    a.id = id;
    a.rx = Some(rx);
    id
}

/// The storage key of `h`'s environment (origin and partition), or a SecurityError for an
/// opaque origin (§4.4 step 1-2).
fn storage_key(vm: &mut Vm, h: &Host) -> JsResult<String> {
    match crate::frames::origin(h) {
        crate::frames::FrameOrigin::Tuple(o) => {
            Ok(format!("{}|{}", h.embedder.storage_partition(), o.serialize()))
        }
        _ => throw(vm, "SecurityError", "an opaque origin has no indexedDB storage"),
    }
}

fn utf16(v: &[u16]) -> Value {
    Value::String(v.to_vec().into())
}

fn name_arg(vm: &mut Vm, v: &Value) -> JsResult<Name> {
    Ok(vm.to_string(v)?.to_vec())
}

fn string_list(vm: &mut Vm, h: &Host, names: &[Name]) -> Value {
    let mut sorted = names.to_vec();
    sorted.sort();
    sorted.dedup();
    let o = vm.new_host_object(Some(h.proto(C::DOMStringList)), C::DOMStringList as u32, 0, true);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = sorted.iter().map(|n| utf16(n)).collect();
    }
    Value::Object(o)
}

fn dom_error(vm: &mut Vm, name: &str, msg: &str) -> Value {
    crate::exception::make(vm, name, msg)
}

fn new_obj(vm: &mut Vm, h: &Host, class: C, id: usize) -> ObjRef {
    vm.new_host_object(Some(h.proto(class)), class as u32, id as u64, false)
}

fn id_of(vm: &mut Vm, v: &Value, class: C) -> JsResult<(Rc<Host>, usize)> {
    let (_, id) = this_of(vm, v, class)?;
    Ok((host(vm)?, id as usize))
}

/// Serialize `v` for storage (§4.5 "clone a value": a DataCloneError when it can't be).
fn clone_value(vm: &mut Vm, v: &Value) -> JsResult<Ser> {
    Ok(vm.structured_serialize_for_storage(v)?.root)
}

fn deserialize(vm: &mut Vm, ser: &Ser) -> R {
    vm.structured_deserialize(Serialized {
        root: ser.clone(),
        transferred: Vec::new(),
        host_transferred: Vec::new(),
    })
}

/// The `indexedDB` attribute of a Window or WorkerGlobalScope.
pub fn install(vm: &mut Vm, g: ObjRef) {
    attr(
        vm,
        g,
        "indexedDB",
        |vm, c| {
            // [LegacyUnforgeable]-less global attribute: the receiver must be this global
            // (or its WindowProxy), or undefined (WebIDL §3.7.6).
            let ok = match &c.this {
                Value::Undefined | Value::Null => true,
                Value::Object(o) => *o == vm.realm.global || vm.window_proxy_id(&c.this).is_some(),
                _ => false,
            };
            if !ok {
                return vm.type_error("Illegal invocation: not a global object");
            }
            let h = host(vm)?;
            if let Some(f) = h.idb.borrow().factory {
                return Ok(Value::Object(f));
            }
            let f = new_obj(vm, &h, C::IDBFactory, 0);
            h.idb.borrow_mut().factory = Some(f);
            Ok(Value::Object(f))
        },
        None,
    );
}

/// DOM "get the parent" for Indexed Database event targets: a request's transaction, a
/// transaction's connection (§2.6, §2.7).
pub fn event_parent(vm: &Vm, h: &Host, t: &Value) -> Option<ObjRef> {
    let (class, id) = vm.host_data(t)?;
    let a = h.idb.try_borrow().ok()?;
    if class == C::IDBRequest as u32 {
        let r = a.reqs.get(id as usize)?;
        return r.tx.and_then(|t| a.txs.get(t)).map(|t| t.obj);
    }
    if class == C::IDBTransaction as u32 {
        let t = a.txs.get(id as usize)?;
        return a.conns.get(t.conn).map(|c| c.obj);
    }
    None
}

/// HTML "cleanup Indexed Database transactions" (in each microtask checkpoint): the
/// transactions created since become inactive.
pub fn cleanup(h: &Host) {
    let Ok(mut a) = h.idb.try_borrow_mut() else { return };
    for t in a.txs.iter_mut() {
        if t.cleanup {
            t.cleanup = false;
            if t.state == TxState::Active {
                t.state = TxState::Inactive;
            }
        }
    }
}

/// Whether Indexed Database work can go on now (the event loop shouldn't idle).
pub fn has_work(h: &Host) -> bool {
    let Ok(a) = h.idb.try_borrow() else { return false };
    if a.id == 0 {
        return false;
    }
    let tx_ready = a.txs.iter().any(|t| {
        t.state != TxState::Finished && t.started && (!t.pending.is_empty() || t.state != TxState::Active)
    });
    let open_ready = a.opens.iter().any(|&r| {
        a.reqs[r]
            .open
            .as_ref()
            .is_some_and(|o| matches!(o.stage, Stage::Queued | Stage::Notified | Stage::Blocked))
    });
    tx_ready || open_ready || !a.fires.is_empty()
}

// ---- Processing (the event loop's part) ----

/// Run what can run now; returns whether anything did.
pub fn poll(vm: &mut Vm, h: &Rc<Host>) -> bool {
    if h.idb.borrow().id == 0 {
        return false;
    }
    let mut any = false;
    for _ in 0..10_000 {
        let mut progressed = false;
        progressed |= handle_messages(vm, h);
        progressed |= run_fires(vm, h);
        progressed |= advance_opens(vm, h);
        progressed |= start_transactions(h);
        progressed |= run_one_request(vm, h);
        progressed |= finish_transactions(vm, h);
        progressed |= close_connections(h);
        if vm.terminated {
            break;
        }
        if !progressed {
            break;
        }
        any = true;
    }
    any
}

fn handle_messages(vm: &mut Vm, h: &Rc<Host>) -> bool {
    let msgs: Vec<Msg> = {
        let a = h.idb.borrow();
        match &a.rx {
            Some(rx) => rx.try_iter().collect(),
            None => Vec::new(),
        }
    };
    let any = !msgs.is_empty();
    for m in msgs {
        let Msg::VersionChange { conn, old, new } = m;
        let target = {
            let a = h.idb.borrow();
            a.conns
                .iter()
                .find(|c| c.wid == conn && !c.closed && !c.close_pending)
                .map(|c| (c.obj, c.key.clone()))
        };
        if let Some((obj, _)) = &target {
            let e = version_event(vm, h, "versionchange", old, new);
            let r = crate::events::dispatch(vm, h, e, Value::Object(*obj));
            if let Err(e) = r {
                crate::events::report_exception(vm, e);
            }
            vm.run_jobs();
            cleanup(h);
        }
        // The event went (or the connection is closing): the opener may go on.
        let mut w = world();
        for db in w.dbs.values_mut() {
            if let Some(c) = db.connections.iter_mut().find(|c| c.id == conn) {
                c.notified = true;
            }
        }
        w.wake_all();
    }
    any
}

fn version_event(vm: &mut Vm, h: &Host, ty: &str, old: u64, new: Option<u64>) -> ObjRef {
    let e = crate::events::trusted_event(vm, h, C::IDBVersionChangeEvent, ty, false, false);
    crate::events::set_field(vm, e, "oldVersion", Value::Number(old as f64));
    crate::events::set_field(vm, e, "newVersion", new.map_or(Value::Null, |n| Value::Number(n as f64)));
    e
}

/// Fire a plain event at `target`; returns (not canceled, a listener threw).
fn fire(
    vm: &mut Vm,
    h: &Rc<Host>,
    target: ObjRef,
    ty: &str,
    bubbles: bool,
    cancelable: bool,
) -> (bool, bool) {
    h.listener_threw.set(false);
    let r = crate::events::fire(vm, h, Value::Object(target), ty, bubbles, cancelable);
    let threw = h.listener_threw.replace(false);
    let ok = match r {
        Ok(ok) => ok,
        Err(e) => {
            crate::events::report_exception(vm, e);
            true
        }
    };
    vm.run_jobs();
    cleanup(h);
    (ok, threw)
}

fn fire_event_obj(vm: &mut Vm, h: &Rc<Host>, target: ObjRef, e: ObjRef) {
    if let Err(e) = crate::events::dispatch(vm, h, e, Value::Object(target)) {
        crate::events::report_exception(vm, e);
    }
    vm.run_jobs();
    cleanup(h);
}

/// Move open and delete requests along their connection queue (§5.1, §5.3).
fn advance_opens(vm: &mut Vm, h: &Rc<Host>) -> bool {
    let opens = h.idb.borrow().opens.clone();
    let mut any = false;
    for r in opens {
        any |= advance_open(vm, h, r);
    }
    let done: Vec<usize> = {
        let a = h.idb.borrow();
        a.opens
            .iter()
            .copied()
            .filter(|&r| a.reqs[r].open.as_ref().is_some_and(|o| o.stage == Stage::Done))
            .collect()
    };
    if !done.is_empty() {
        h.idb.borrow_mut().opens.retain(|r| !done.contains(r));
    }
    any
}

fn advance_open(vm: &mut Vm, h: &Rc<Host>, r: usize) -> bool {
    let agent = h.idb.borrow().id;
    let (stage, key, qid, delete, version) = {
        let a = h.idb.borrow();
        let Some(o) = &a.reqs[r].open else { return false };
        (o.stage, o.key.clone(), o.qid, o.delete, o.version)
    };
    match stage {
        Stage::Queued => {
            let mut w = world();
            if w.queues.get(&key).and_then(|q| q.front()) != Some(&qid) {
                return false;
            }
            if delete {
                let Some(db) = w.dbs.get_mut(&key) else {
                    drop(w);
                    finish_open(vm, h, r, Ok(None), 0);
                    return true;
                };
                let old = db.version;
                let others: Vec<(u64, u64)> = db
                    .connections
                    .iter_mut()
                    .filter(|c| !c.closed)
                    .map(|c| {
                        c.notified = false;
                        (c.id, c.agent)
                    })
                    .collect();
                for (cid, ag) in &others {
                    w.send(*ag, Msg::VersionChange { conn: *cid, old, new: None });
                }
                drop(w);
                let mut a = h.idb.borrow_mut();
                if let Some(o) = a.reqs[r].open.as_mut() {
                    o.old = old;
                    o.stage = Stage::Notified;
                }
                return true;
            }
            let fresh = !w.dbs.contains_key(&key);
            let db = w.dbs.entry(key.clone()).or_insert_with(|| world::Db {
                version: 0,
                stores: Default::default(),
                connections: Vec::new(),
                transactions: Vec::new(),
                dropped: Vec::new(),
            });
            let version = version.unwrap_or(if fresh || db.version == 0 { 1 } else { db.version });
            if db.version > version {
                let current = db.version;
                drop(w);
                let e = dom_error(vm, "VersionError", &format!("the database's version is {current}"));
                finish_open(vm, h, r, Err(e), 0);
                return true;
            }
            let old = db.version;
            let names: Vec<Name> = db.stores.keys().cloned().collect();
            let wid = w.next_id();
            let db = w.dbs.get_mut(&key).expect("just made");
            db.connections.push(world::Conn { id: wid, agent, closed: false, notified: true });
            let mut others = Vec::new();
            if old < version {
                for c in db.connections.iter_mut().filter(|c| c.id != wid && !c.closed) {
                    c.notified = false;
                    others.push((c.id, c.agent));
                }
            }
            for (cid, ag) in &others {
                w.send(*ag, Msg::VersionChange { conn: *cid, old, new: Some(version) });
            }
            drop(w);
            let conn_obj = {
                let id = h.idb.borrow().conns.len();
                new_obj(vm, h, C::IDBDatabase, id)
            };
            let mut a = h.idb.borrow_mut();
            let c = a.conns.len();
            a.conns.push(Conn {
                obj: conn_obj,
                wid,
                key: key.clone(),
                version: old,
                store_names: names,
                close_pending: false,
                closed: false,
            });
            let o = a.reqs[r].open.as_mut().expect("open");
            o.conn = Some(c);
            o.old = old;
            o.new = version;
            if old == version {
                drop(a);
                h.idb.borrow_mut().conns[c].version = version;
                finish_open(vm, h, r, Ok(Some(conn_obj)), old);
                return true;
            }
            o.stage = Stage::Notified;
            true
        }
        Stage::Notified | Stage::Blocked => {
            let (mine, old, new) = {
                let a = h.idb.borrow();
                let o = a.reqs[r].open.as_ref().expect("open");
                (o.conn.map(|c| a.conns[c].wid), o.old, o.new)
            };
            let (all_notified, all_closed) = {
                let w = world();
                let Some(db) = w.dbs.get(&key) else { return false };
                let others: Vec<&world::Conn> =
                    db.connections.iter().filter(|c| Some(c.id) != mine && !c.closed).collect();
                (others.iter().all(|c| c.notified), others.is_empty())
            };
            if stage == Stage::Notified {
                if !all_notified {
                    return false;
                }
                if !all_closed {
                    // §5.1 step 10.4: blocked, once.
                    let new = if delete { None } else { Some(new) };
                    let e = version_event(vm, h, "blocked", old, new);
                    let obj = h.idb.borrow().reqs[r].obj;
                    if let Some(o) = h.idb.borrow_mut().reqs[r].open.as_mut() {
                        o.stage = Stage::Blocked;
                    }
                    fire_event_obj(vm, h, obj, e);
                    return true;
                }
            } else if !all_closed {
                return false;
            }
            if delete {
                world().dbs.remove(&key);
                finish_open(vm, h, r, Ok(None), old);
                return true;
            }
            run_upgrade(vm, h, r);
            true
        }
        Stage::Upgrading | Stage::Done => false,
    }
}

/// §5.4 "run an upgrade transaction".
fn run_upgrade(vm: &mut Vm, h: &Rc<Host>, r: usize) {
    let (c, key, old, new, obj) = {
        let a = h.idb.borrow();
        let o = a.reqs[r].open.as_ref().expect("open");
        (o.conn.expect("connection"), o.key.clone(), o.old, o.new, a.reqs[r].obj)
    };
    let (conn_wid, names) = {
        let a = h.idb.borrow();
        (a.conns[c].wid, a.conns[c].store_names.clone())
    };
    let wid = {
        let mut w = world();
        let wid = w.next_id();
        if let Some(db) = w.dbs.get_mut(&key) {
            db.transactions.push(world::Tx {
                id: wid,
                conn: conn_wid,
                scope: names.clone(),
                mode: Mode::VersionChange,
                started: false,
                snapshot: None,
            });
        }
        w.start(&key, wid);
        if let Some(db) = w.dbs.get_mut(&key) {
            db.version = new;
        }
        wid
    };
    let t = h.idb.borrow().txs.len();
    let tx_obj = new_obj(vm, h, C::IDBTransaction, t);
    {
        let mut a = h.idb.borrow_mut();
        a.txs.push(Tx {
            obj: tx_obj,
            wid,
            conn: c,
            scope: names.clone(),
            mode: Mode::VersionChange,
            state: TxState::Inactive,
            started: true,
            durability: "default",
            error: Value::Null,
            pending: VecDeque::new(),
            stores: Vec::new(),
            cleanup: false,
            upgrade: Some(r),
            ended: false,
            before: Some((old, names)),
            aborted: false,
        });
        a.conns[c].version = new;
        let conn_obj = a.conns[c].obj;
        let req = &mut a.reqs[r];
        req.result = Value::Object(conn_obj);
        req.tx = Some(t);
        req.done = true;
        if let Some(o) = req.open.as_mut() {
            o.stage = Stage::Upgrading;
        }
    }
    // Fire upgradeneeded with the transaction active.
    h.idb.borrow_mut().txs[t].state = TxState::Active;
    let e = version_event(vm, h, "upgradeneeded", old, Some(new));
    h.listener_threw.set(false);
    if let Err(err) = crate::events::dispatch(vm, h, e, Value::Object(obj)) {
        crate::events::report_exception(vm, err);
    }
    let threw = h.listener_threw.replace(false);
    {
        let mut a = h.idb.borrow_mut();
        if a.txs[t].state == TxState::Active {
            a.txs[t].state = TxState::Inactive;
        }
    }
    if threw {
        let e = dom_error(vm, "AbortError", "an upgradeneeded listener threw");
        abort_tx(h, t, e);
    }
    vm.run_jobs();
    cleanup(h);
}

/// Answer open or delete request `r`: success with `result` (an IDBDatabase, or undefined
/// for a delete), or an error event.
fn finish_open(vm: &mut Vm, h: &Rc<Host>, r: usize, result: Result<Option<ObjRef>, Value>, old: u64) {
    let (obj, key, qid, delete) = {
        let mut a = h.idb.borrow_mut();
        let req = &mut a.reqs[r];
        req.done = true;
        let o = req.open.as_mut().expect("open");
        o.stage = Stage::Done;
        (req.obj, o.key.clone(), o.qid, o.delete)
    };
    {
        let mut w = world();
        if let Some(q) = w.queues.get_mut(&key) {
            q.retain(|&id| id != qid);
        }
        w.wake_all();
    }
    match result {
        Ok(conn) => {
            {
                let mut a = h.idb.borrow_mut();
                let req = &mut a.reqs[r];
                req.result = conn.map_or(Value::Undefined, Value::Object);
                req.error = Value::Undefined;
                req.tx = None;
            }
            if delete {
                let e = version_event(vm, h, "success", old, None);
                fire_event_obj(vm, h, obj, e);
            } else {
                fire(vm, h, obj, "success", false, false);
            }
        }
        Err(e) => {
            {
                let mut a = h.idb.borrow_mut();
                let req = &mut a.reqs[r];
                req.result = Value::Undefined;
                req.error = e;
                req.tx = None;
            }
            fire(vm, h, obj, "error", true, true);
        }
    }
}

fn start_transactions(h: &Host) -> bool {
    let waiting: Vec<(usize, (String, Name), u64)> = {
        let a = h.idb.borrow();
        a.txs
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.started && t.state != TxState::Finished)
            .map(|(i, t)| (i, a.conns[t.conn].key.clone(), t.wid))
            .collect()
    };
    let mut any = false;
    for (i, key, wid) in waiting {
        let mut w = world();
        if w.can_start(&key, wid) {
            w.start(&key, wid);
            drop(w);
            h.idb.borrow_mut().txs[i].started = true;
            any = true;
        }
    }
    any
}

fn run_one_request(vm: &mut Vm, h: &Rc<Host>) -> bool {
    let next = {
        let a = h.idb.borrow();
        a.queue.iter().position(|&r| {
            let t = a.reqs[r].tx.map(|t| &a.txs[t]);
            t.is_some_and(|t| t.started && t.state != TxState::Finished)
        })
    };
    let Some(pos) = next else { return false };
    let r = h.idb.borrow_mut().queue.remove(pos).expect("in queue");
    let op = h.idb.borrow_mut().reqs[r].op.take();
    let Some(op) = op else { return true };
    let t = h.idb.borrow().reqs[r].tx.expect("a request with an operation has a transaction");
    let internal = matches!(op, OpKind::Populate { .. });
    let result = run_op(vm, h, t, op);
    if internal {
        h.idb.borrow_mut().txs[t].pending.retain(|&p| p != r);
        if let Err(e) = result {
            let e = match e {
                OpError::Dom(name, msg) => dom_error(vm, name, &msg),
                OpError::Js(e) => e,
            };
            abort_tx(h, t, e);
        }
        return true;
    }
    let result = match result {
        Ok(v) => Ok(v),
        Err(OpError::Dom(name, msg)) => Err(dom_error(vm, name, &msg)),
        Err(OpError::Js(e)) => Err(e),
    };
    // The transaction may have been aborted meanwhile: its abort answered the request.
    if h.idb.borrow().txs[t].state == TxState::Finished {
        return true;
    }
    {
        let mut a = h.idb.borrow_mut();
        a.txs[t].pending.retain(|&p| p != r);
        let req = &mut a.reqs[r];
        req.done = true;
        match &result {
            Ok(v) => {
                req.result = v.clone();
                req.error = Value::Undefined;
            }
            Err(e) => {
                req.result = Value::Undefined;
                req.error = e.clone();
            }
        }
    }
    fire_request_event(vm, h, r, t, result.is_ok());
    true
}

/// §5.7 "fire a success event" and "fire an error event": the transaction is active while
/// the event is dispatched; a listener's exception, or an error nobody canceled, aborts it.
fn fire_request_event(vm: &mut Vm, h: &Rc<Host>, r: usize, t: usize, success: bool) {
    let obj = h.idb.borrow().reqs[r].obj;
    {
        let mut a = h.idb.borrow_mut();
        if a.txs[t].state == TxState::Inactive {
            a.txs[t].state = TxState::Active;
        }
    }
    let (not_canceled, threw) = if success {
        fire(vm, h, obj, "success", false, false)
    } else {
        fire(vm, h, obj, "error", true, true)
    };
    {
        let mut a = h.idb.borrow_mut();
        if a.txs[t].state == TxState::Active {
            a.txs[t].state = TxState::Inactive;
        }
    }
    if h.idb.borrow().txs[t].state == TxState::Finished {
        return;
    }
    let committing = h.idb.borrow().txs[t].state == TxState::Committing;
    if threw && !committing {
        let e = dom_error(vm, "AbortError", "an event listener threw");
        abort_tx(h, t, e);
    } else if !success && not_canceled {
        let e = h.idb.borrow().reqs[r].error.clone();
        abort_tx(h, t, e);
    }
}

/// Commit transactions with nothing left to do.
fn finish_transactions(vm: &mut Vm, h: &Rc<Host>) -> bool {
    let due: Vec<usize> = {
        let a = h.idb.borrow();
        a.txs
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.state != TxState::Finished
                    && t.started
                    && t.pending.is_empty()
                    && t.state != TxState::Active
            })
            .map(|(i, _)| i)
            .collect()
    };
    let any = !due.is_empty();
    for t in due {
        commit_tx(vm, h, t);
    }
    any
}

/// §5.5 "commit a transaction".
fn commit_tx(vm: &mut Vm, h: &Rc<Host>, t: usize) {
    let (key, wid, obj, upgrade) = {
        let mut a = h.idb.borrow_mut();
        let key = a.conns[a.txs[t].conn].key.clone();
        let tx = &mut a.txs[t];
        tx.state = TxState::Finished;
        (key, tx.wid, tx.obj, tx.upgrade)
    };
    world().finish(&key, wid, false);
    h.idb.borrow_mut().txs[t].ended = true;
    fire(vm, h, obj, "complete", false, false);
    if let Some(r) = upgrade {
        upgrade_done(vm, h, r, t);
    }
}

/// §5.8 "abort a transaction" with `error` (null for abort()).
fn abort_tx(h: &Rc<Host>, t: usize, error: Value) {
    let (key, wid, upgrade, pending, conn) = {
        let mut a = h.idb.borrow_mut();
        if a.txs[t].state == TxState::Finished {
            return;
        }
        let key = a.conns[a.txs[t].conn].key.clone();
        let tx = &mut a.txs[t];
        tx.state = TxState::Finished;
        tx.error = error;
        tx.aborted = true;
        let pending: Vec<usize> = tx.pending.drain(..).collect();
        (key, tx.wid, tx.upgrade, pending, tx.conn)
    };
    h.idb.borrow_mut().queue.retain(|r| !pending.contains(r));
    if h.idb.borrow().txs[t].started {
        world().finish(&key, wid, true);
    } else {
        let mut w = world();
        if let Some(db) = w.dbs.get_mut(&key) {
            db.transactions.retain(|x| x.id != wid);
        }
        w.wake_all();
    }
    // An aborted upgrade puts the connection's version, object store set and handles back.
    if upgrade.is_some() {
        let mut a = h.idb.borrow_mut();
        if let Some((version, names)) = a.txs[t].before.clone() {
            a.conns[conn].version = version;
            a.conns[conn].store_names = names;
        }
        let handles: Vec<usize> = a.txs[t].stores.iter().map(|(_, s)| *s).collect();
        for s in handles {
            let store = &mut a.stores[s];
            match store.original.clone() {
                Some(n) => {
                    store.name = n;
                    store.deleted = false;
                }
                None => store.deleted = true,
            }
            let idx: Vec<usize> = store.indexes.iter().map(|(_, i)| *i).collect();
            for i in idx {
                let index = &mut a.indexes[i];
                match index.original.clone() {
                    Some(n) => {
                        index.name = n;
                        index.deleted = false;
                    }
                    None => index.deleted = true,
                }
            }
        }
    }
    let mut a = h.idb.borrow_mut();
    for r in pending {
        a.reqs[r].op = None;
        a.fires.push_back(Fire::RequestError(r));
    }
    a.fires.push_back(Fire::Abort(t));
    if let Some(r) = upgrade {
        a.fires.push_back(Fire::UpgradeDone(r, t));
    }
}

/// Fire the events aborts queued; returns whether any were.
fn run_fires(vm: &mut Vm, h: &Rc<Host>) -> bool {
    let mut any = false;
    loop {
        let next = h.idb.borrow_mut().fires.pop_front();
        let Some(f) = next else { return any };
        any = true;
        match f {
            Fire::RequestError(r) => {
                let e = dom_error(vm, "AbortError", "the transaction was aborted");
                let obj = {
                    let mut a = h.idb.borrow_mut();
                    let req = &mut a.reqs[r];
                    req.done = true;
                    req.result = Value::Undefined;
                    req.error = e;
                    req.obj
                };
                fire(vm, h, obj, "error", true, true);
            }
            Fire::Abort(t) => {
                h.idb.borrow_mut().txs[t].ended = true;
                let obj = h.idb.borrow().txs[t].obj;
                fire(vm, h, obj, "abort", true, false);
            }
            Fire::UpgradeDone(r, t) => upgrade_done(vm, h, r, t),
        }
    }
}

/// The end of an upgrade transaction (§5.1 steps 10.6-10.8).
fn upgrade_done(vm: &mut Vm, h: &Rc<Host>, r: usize, t: usize) {
    let (aborted, conn, old) = {
        let a = h.idb.borrow();
        let tx = &a.txs[t];
        let o = a.reqs[r].open.as_ref().expect("open");
        (tx.aborted, o.conn.expect("connection"), o.old)
    };
    h.idb.borrow_mut().reqs[r].tx = None;
    let closed = h.idb.borrow().conns[conn].closed || h.idb.borrow().conns[conn].close_pending;
    if aborted || closed {
        close_connection(h, conn);
        let e = dom_error(vm, "AbortError", "the upgrade transaction was aborted");
        finish_open(vm, h, r, Err(e), old);
        return;
    }
    let obj = h.idb.borrow().conns[conn].obj;
    finish_open(vm, h, r, Ok(Some(obj)), old);
}

fn close_connection(h: &Host, c: usize) {
    let (key, wid) = {
        let mut a = h.idb.borrow_mut();
        let conn = &mut a.conns[c];
        if conn.closed {
            return;
        }
        conn.closed = true;
        conn.close_pending = true;
        (conn.key.clone(), conn.wid)
    };
    world().close(&key, wid);
}

/// Connections whose close is pending close once their transactions finished (§2.2).
fn close_connections(h: &Host) -> bool {
    let ready: Vec<usize> = {
        let a = h.idb.borrow();
        a.conns
            .iter()
            .enumerate()
            .filter(|(i, c)| {
                c.close_pending
                    && !c.closed
                    && !a.txs.iter().any(|t| t.conn == *i && t.state != TxState::Finished)
            })
            .map(|(i, _)| i)
            .collect()
    };
    let any = !ready.is_empty();
    for c in ready {
        close_connection(h, c);
    }
    any
}

// ---- Operations (§6) ----

enum OpError {
    Dom(&'static str, String),
    Js(Value),
}

impl From<Value> for OpError {
    fn from(v: Value) -> Self {
        OpError::Js(v)
    }
}

fn tx_key(h: &Host, t: usize) -> (String, Name) {
    let a = h.idb.borrow();
    a.conns[a.txs[t].conn].key.clone()
}

fn gone() -> OpError {
    OpError::Dom("InvalidStateError", "the object store is gone".into())
}

/// The index keys of `value` for each of `store`'s indexes (§6.1 step 5).
fn index_keys(
    vm: &mut Vm,
    indexes: &[(Name, KeyPath, bool)],
    value: &Value,
) -> JsResult<Vec<(Name, Vec<Key>)>> {
    let mut out = Vec::new();
    for (name, path, multi) in indexes {
        let keys = match key::extract_key(vm, value, path, *multi)? {
            Some(Some(keys)) => keys,
            _ => Vec::new(),
        };
        out.push((name.clone(), keys));
    }
    Ok(out)
}

/// A store's records in `range`, in key order, sought from its lower bound.
fn store_range<'a>(s: &'a world::Store, range: &'a Range) -> impl Iterator<Item = (&'a Key, &'a Ser)> + 'a {
    let it: Box<dyn Iterator<Item = (&Key, &Ser)>> = match &range.lower {
        Some(l) => Box::new(s.records.range(l.clone()..)),
        None => Box::new(s.records.iter()),
    };
    it.take_while(move |(k, _)| range.upper.as_ref().is_none_or(|u| *k <= u))
        .filter(move |(k, _)| range.contains(k))
}

/// An index's (key, primary key) entries in `range`, in index order.
fn index_range<'a>(
    i: &'a std::collections::BTreeSet<(Key, Key)>,
    range: &'a Range,
) -> impl Iterator<Item = &'a (Key, Key)> + 'a {
    let it: Box<dyn Iterator<Item = &(Key, Key)>> = match &range.lower {
        Some(l) => Box::new(i.range((l.clone(), Key::Number(f64::NEG_INFINITY))..)),
        None => Box::new(i.iter()),
    };
    it.take_while(move |(k, _)| range.upper.as_ref().is_none_or(|u| k <= u))
        .filter(move |(k, _)| range.contains(k))
}

/// The store handle `s` names: its live store, or the one it deleted.
fn store_ref(h: &Host, s: usize) -> world::StoreRef {
    let a = h.idb.borrow();
    let st = &a.stores[s];
    world::StoreRef { name: st.name.clone(), dropped: st.deleted.then_some((a.id << 40) | s as u64) }
}

/// The part of "store a record" after the key is known: inject a generated key, check the
/// no-overwrite flag and unique indexes, then write the record and its index entries.
#[allow(clippy::too_many_arguments)]
fn store_record(
    vm: &mut Vm,
    key: &(String, Name),
    store: &world::StoreRef,
    value: Ser,
    given: Option<Key>,
    generated: Option<Key>,
    no_overwrite: bool,
    inject: bool,
    indexes: &[(Name, KeyPath, bool)],
) -> Result<Value, OpError> {
    let primary = match generated.clone().or(given) {
        Some(k) => k,
        None => return Err(OpError::Dom("DataError", "no key".into())),
    };
    let mut ser = value;
    let js_value = deserialize(vm, &ser)?;
    if inject && generated.is_some() {
        let path = {
            let w = world();
            w.dbs.get(key).and_then(|d| d.store(store)).and_then(|s| s.key_path.clone())
        };
        if let Some(KeyPath::String(p)) = path {
            key::inject(vm, &js_value, &p, &primary)?;
            ser = clone_value(vm, &js_value)?;
        }
    }
    let ikeys = index_keys(vm, indexes, &js_value)?;
    let mut w = world();
    let s = w.dbs.get_mut(key).and_then(|d| d.store_mut(store)).ok_or_else(gone)?;
    if no_overwrite && s.records.contains_key(&primary) {
        return Err(OpError::Dom("ConstraintError", "a record with that key exists".into()));
    }
    // Unique indexes must not see the key under another primary key.
    for (name, keys) in &ikeys {
        let Some(index) = s.indexes.get(name) else { continue };
        if index.unique && keys.iter().any(|k| index.records.iter().any(|(ik, p)| ik == k && *p != primary)) {
            return Err(OpError::Dom("ConstraintError", "a unique index already has that key".into()));
        }
    }
    s.records.insert(primary.clone(), ser);
    for index in s.indexes.values_mut() {
        if !index.pending {
            index.records.retain(|(_, p)| *p != primary);
        }
    }
    for (name, keys) in ikeys {
        if let Some(index) = s.indexes.get_mut(&name) {
            for k in keys {
                index.records.insert((k, primary.clone()));
            }
        }
    }
    drop(w);
    Ok(key::key_to_value(vm, &primary))
}

fn run_op(vm: &mut Vm, h: &Rc<Host>, t: usize, op: OpKind) -> Result<Value, OpError> {
    let key = tx_key(h, t);
    // Handles name their store and index as they are now (a rename after the request was
    // placed still finds it).
    let sname = |s: usize| store_ref(h, s);
    let iname = |i: usize| h.idb.borrow().indexes[i].name.clone();
    match op {
        OpKind::Put { store, value, key: given, no_overwrite, inject } => {
            // §5.? "store a record into an object store".
            let store = sname(store);
            const MAX: f64 = 9007199254740992.0;
            let (indexes, generated, saved) = {
                let mut w = world();
                let s = w.dbs.get_mut(&key).and_then(|d| d.store_mut(&store)).ok_or_else(gone)?;
                // Indexes still waiting to be populated don't see earlier requests.
                let indexes: Vec<(Name, KeyPath, bool)> = s
                    .indexes
                    .iter()
                    .filter(|(_, i)| !i.pending)
                    .map(|(n, i)| (n.clone(), i.key_path.clone(), i.multi_entry))
                    .collect();
                let saved = s.generator;
                let mut generated = None;
                if s.auto_increment {
                    match &given {
                        None => {
                            // §2.11 "generate a key": past 2^53 the generator is used up
                            // (an infinite current number stands for 2^53 + 1).
                            if s.generator > MAX {
                                return Err(OpError::Dom(
                                    "ConstraintError",
                                    "the key generator is used up".into(),
                                ));
                            }
                            generated = Some(Key::Number(s.generator));
                            s.generator = if s.generator >= MAX { f64::INFINITY } else { s.generator + 1.0 };
                        }
                        Some(Key::Number(n)) => {
                            // §2.11 "possibly update the key generator".
                            let n = n.min(MAX).floor();
                            if n >= s.generator {
                                s.generator = if n >= MAX { f64::INFINITY } else { n + 1.0 };
                            }
                        }
                        Some(_) => {}
                    }
                }
                (indexes, generated, saved)
            };
            let r = store_record(vm, &key, &store, value, given, generated, no_overwrite, inject, &indexes);
            if r.is_err() {
                // A failed store leaves the key generator as it was.
                if let Some(s) = world().dbs.get_mut(&key).and_then(|d| d.store_mut(&store)) {
                    s.generator = saved;
                }
            }
            r
        }
        OpKind::Populate { store, index } => {
            let (store, index) = (sname(store), iname(index));
            let (records, path, unique, multi) = {
                let w = world();
                let Some(s) = w.dbs.get(&key).and_then(|d| d.store(&store)) else {
                    return Ok(Value::Undefined);
                };
                // The index was deleted (or its store) after createIndex: nothing to do.
                let Some(i) = s.indexes.get(&index) else { return Ok(Value::Undefined) };
                let records: Vec<(Key, Ser)> =
                    s.records.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                (records, i.key_path.clone(), i.unique, i.multi_entry)
            };
            let mut entries = std::collections::BTreeSet::new();
            for (primary, ser) in records {
                let v = deserialize(vm, &ser)?;
                if let Some(Some(keys)) = key::extract_key(vm, &v, &path, multi)? {
                    for k in keys {
                        if unique && entries.iter().any(|(ik, p): &(Key, Key)| *ik == k && *p != primary) {
                            return Err(OpError::Dom(
                                "ConstraintError",
                                "the index's unique constraint fails on stored records".into(),
                            ));
                        }
                        entries.insert((k, primary.clone()));
                    }
                }
            }
            if let Some(i) = world()
                .dbs
                .get_mut(&key)
                .and_then(|d| d.store_mut(&store))
                .and_then(|s| s.indexes.get_mut(&index))
            {
                i.records = entries;
                i.pending = false;
            }
            Ok(Value::Undefined)
        }
        OpKind::Get { store, index, range, what } => {
            let (store, index) = (sname(store), index.map(iname));
            let found: Option<(Key, Ser)> = {
                let w = world();
                let s = w.dbs.get(&key).and_then(|d| d.store(&store)).ok_or_else(gone)?;
                match &index {
                    None => store_range(s, &range).next().map(|(k, v)| (k.clone(), v.clone())),
                    Some(n) => {
                        let i = s.indexes.get(n).ok_or_else(gone)?;
                        index_range(&i.records, &range)
                            .next()
                            .and_then(|(_, p)| s.records.get(p).map(|v| (p.clone(), v.clone())))
                    }
                }
            };
            match (found, what) {
                (None, _) => Ok(Value::Undefined),
                (Some((k, _)), What::Key) => Ok(key::key_to_value(vm, &k)),
                (Some((_, v)), What::Value) => Ok(deserialize(vm, &v)?),
            }
        }
        OpKind::GetAll { store, index, range, count, what, dir } => {
            let (store, index) = (sname(store), index.map(iname));
            // §6.? "retrieve multiple items": the records in range, in `dir` order, unique
            // directions keeping each key's first record (lowest primary key).
            let limit = if count == 0 { usize::MAX } else { count as usize };
            let found: Vec<(Key, Key, Ser)> = {
                let w = world();
                let s = w.dbs.get(&key).and_then(|d| d.store(&store)).ok_or_else(gone)?;
                let mut pairs: Vec<(Key, Key)> = match &index {
                    None => store_range(s, &range).map(|(k, _)| (k.clone(), k.clone())).collect(),
                    Some(n) => {
                        index_range(&s.indexes.get(n).ok_or_else(gone)?.records, &range).cloned().collect()
                    }
                };
                if matches!(dir, Dir::NextUnique | Dir::PrevUnique) {
                    pairs.dedup_by(|b, a| a.0 == b.0);
                }
                if matches!(dir, Dir::Prev | Dir::PrevUnique) {
                    pairs.reverse();
                }
                pairs
                    .into_iter()
                    .take(limit)
                    .filter_map(|(k, p)| s.records.get(&p).map(|v| (k, p.clone(), v.clone())))
                    .collect()
            };
            let mut out = Vec::with_capacity(found.len());
            for (k, p, v) in found {
                out.push(match what {
                    All::Keys => key::key_to_value(vm, &p),
                    All::Values => deserialize(vm, &v)?,
                    All::Records => {
                        let k = key::key_to_value(vm, &k);
                        let p = key::key_to_value(vm, &p);
                        let v = deserialize(vm, &v)?;
                        let o =
                            vm.new_host_object(Some(h.proto(C::IDBRecord)), C::IDBRecord as u32, 0, false);
                        if let Some(ho) = vm.host_obj_mut(o) {
                            ho.slots = vec![k, p, v];
                        }
                        Value::Object(o)
                    }
                });
            }
            Ok(Value::Object(vm.new_array(out)))
        }
        OpKind::Count { store, index, range } => {
            let (store, index) = (sname(store), index.map(iname));
            let w = world();
            let s = w.dbs.get(&key).and_then(|d| d.store(&store)).ok_or_else(gone)?;
            let n = match &index {
                None => store_range(s, &range).count(),
                Some(n) => index_range(&s.indexes.get(n).ok_or_else(gone)?.records, &range).count(),
            };
            Ok(Value::Number(n as f64))
        }
        OpKind::Delete { store, range } => {
            let store = sname(store);
            let mut w = world();
            let s = w.dbs.get_mut(&key).and_then(|d| d.store_mut(&store)).ok_or_else(gone)?;
            s.delete_range(&range);
            Ok(Value::Undefined)
        }
        OpKind::Clear { store } => {
            let store = sname(store);
            let mut w = world();
            let s = w.dbs.get_mut(&key).and_then(|d| d.store_mut(&store)).ok_or_else(gone)?;
            s.records.clear();
            for i in s.indexes.values_mut() {
                i.records.clear();
            }
            Ok(Value::Undefined)
        }
        OpKind::Iterate { cursor, key: target, primary, count } => iterate(h, cursor, target, primary, count),
    }
}

/// §6.? "iterate a cursor".
fn iterate(
    h: &Rc<Host>,
    c: usize,
    target: Option<Key>,
    primary_target: Option<Key>,
    mut count: u32,
) -> Result<Value, OpError> {
    let store_ref = store_ref(h, h.idb.borrow().cursors[c].store);
    let (t, index_name, dir, range, mut position, mut store_position, obj) = {
        let a = h.idb.borrow();
        let cur = &a.cursors[c];
        let index_name = cur.index.map(|i| a.indexes[i].name.clone());
        (
            cur.tx,
            index_name,
            cur.dir,
            cur.range.clone(),
            cur.position.clone(),
            cur.store_position.clone(),
            cur.obj,
        )
    };
    let key = tx_key(h, t);
    let found: Option<(Key, Key, Option<Ser>)> = {
        let w = world();
        let s = w.dbs.get(&key).and_then(|d| d.store(&store_ref)).ok_or_else(gone)?;
        // Records as (key, primary key): the store's (key, key), or the index's, sought from
        // the cursor's position through the ordered maps (no copy of the whole range).
        let index = match &index_name {
            None => None,
            Some(n) => Some(&s.indexes.get(n).ok_or_else(gone)?.records),
        };
        let min = || Key::Number(f64::NEG_INFINITY);
        // Ascending from key `from`.
        let fwd = |from: Option<&Key>| -> Box<dyn Iterator<Item = (Key, Key)> + '_> {
            match (index, from) {
                (None, None) => Box::new(s.records.keys().map(|k| (k.clone(), k.clone()))),
                (None, Some(f)) => {
                    Box::new(s.records.range(f.clone()..).map(|(k, _)| (k.clone(), k.clone())))
                }
                (Some(i), None) => Box::new(i.iter().cloned()),
                (Some(i), Some(f)) => Box::new(i.range((f.clone(), min())..).cloned()),
            }
        };
        // Descending from key `to` (its own entries included, highest primary key first).
        let rev = |to: Option<&Key>| -> Box<dyn Iterator<Item = (Key, Key)> + '_> {
            match (index, to) {
                (None, None) => Box::new(s.records.keys().rev().map(|k| (k.clone(), k.clone()))),
                (None, Some(t)) => {
                    Box::new(s.records.range(..=t.clone()).rev().map(|(k, _)| (k.clone(), k.clone())))
                }
                (Some(i), None) => Box::new(i.iter().rev().cloned()),
                (Some(i), Some(t)) => {
                    let same: Vec<(Key, Key)> =
                        i.range((t.clone(), min())..).take_while(|(k, _)| k == t).cloned().collect();
                    Box::new(same.into_iter().rev().chain(i.range(..(t.clone(), min())).rev().cloned()))
                }
            }
        };
        let tighter = |a: Option<&Key>, b: Option<&Key>, forward: bool| -> Option<Key> {
            match (a, b) {
                (Some(a), Some(b)) => Some(if (a > b) == forward { a.clone() } else { b.clone() }),
                (a, b) => a.or(b).cloned(),
            }
        };
        let is_index = index_name.is_some();
        let mut found = None;
        while count > 0 {
            let ok = |(k, p): &(Key, Key)| -> bool {
                match dir {
                    Dir::Next => {
                        let key_ok = match (&target, &primary_target) {
                            (Some(t), Some(pt)) => (k == t && p >= pt) || k > t,
                            (Some(t), None) => k >= t,
                            _ => true,
                        };
                        let pos_ok = match &position {
                            Some(pos) if is_index => {
                                (k == pos && store_position.as_ref().is_some_and(|sp| p > sp)) || k > pos
                            }
                            Some(pos) => k > pos,
                            None => true,
                        };
                        key_ok && pos_ok
                    }
                    Dir::NextUnique => {
                        target.as_ref().is_none_or(|t| k >= t) && position.as_ref().is_none_or(|pos| k > pos)
                    }
                    Dir::Prev => {
                        let key_ok = match (&target, &primary_target) {
                            (Some(t), Some(pt)) => (k == t && p <= pt) || k < t,
                            (Some(t), None) => k <= t,
                            _ => true,
                        };
                        let pos_ok = match &position {
                            Some(pos) if is_index => {
                                (k == pos && store_position.as_ref().is_some_and(|sp| p < sp)) || k < pos
                            }
                            Some(pos) => k < pos,
                            None => true,
                        };
                        key_ok && pos_ok
                    }
                    Dir::PrevUnique => {
                        target.as_ref().is_none_or(|t| k <= t) && position.as_ref().is_none_or(|pos| k < pos)
                    }
                }
            };
            let forward = matches!(dir, Dir::Next | Dir::NextUnique);
            let bound = if forward { range.lower.as_ref() } else { range.upper.as_ref() };
            let from = tighter(tighter(bound, position.as_ref(), forward).as_ref(), target.as_ref(), forward);
            let rec = if forward {
                fwd(from.as_ref())
                    .take_while(|(k, _)| range.upper.as_ref().is_none_or(|u| k <= u))
                    .find(|r| range.contains(&r.0) && ok(r))
            } else {
                let hit = rev(from.as_ref())
                    .take_while(|(k, _)| range.lower.as_ref().is_none_or(|l| k >= l))
                    .find(|r| range.contains(&r.0) && ok(r));
                match (dir, hit) {
                    // The first record (lowest primary key) of the last matching key.
                    (Dir::PrevUnique, Some((k, _))) => fwd(Some(&k)).next(),
                    (_, hit) => hit,
                }
            };
            let Some((k, p)) = rec else {
                found = None;
                break;
            };
            position = Some(k.clone());
            store_position = Some(p.clone());
            found = Some((k, p));
            count -= 1;
        }
        found.map(|(k, p)| {
            let value = s.records.get(&p).cloned();
            (k, p, value)
        })
    };
    let mut a = h.idb.borrow_mut();
    let cur = &mut a.cursors[c];
    cur.cache = [Value::Undefined, Value::Undefined, Value::Undefined];
    match found {
        None => {
            cur.position = None;
            cur.store_position = None;
            cur.key = None;
            cur.primary = None;
            cur.value = None;
            cur.got_value = false;
            Ok(Value::Null)
        }
        Some((k, p, v)) => {
            cur.position = Some(k.clone());
            cur.store_position = Some(p.clone());
            cur.key = Some(k);
            cur.primary = Some(p);
            cur.value = if cur.key_only { None } else { v };
            cur.got_value = true;
            Ok(Value::Object(obj))
        }
    }
}

// ---- Bindings: requests and the factory ----

fn new_request(
    vm: &mut Vm,
    h: &Host,
    class: C,
    tx: Option<usize>,
    source: Value,
    op: Option<OpKind>,
) -> (usize, ObjRef) {
    let r = h.idb.borrow().reqs.len();
    let obj = new_obj(vm, h, class, r);
    h.idb.borrow_mut().reqs.push(Req {
        obj,
        tx,
        source,
        done: false,
        result: Value::Undefined,
        error: Value::Undefined,
        op,
        open: None,
    });
    (r, obj)
}

/// §5.6 "asynchronously execute a request": a new request (or `reuse`, a cursor's) placed
/// in transaction `t`.
fn place(vm: &mut Vm, h: &Host, t: usize, source: Value, op: OpKind, reuse: Option<usize>) -> R {
    let r = match reuse {
        Some(r) => {
            let mut a = h.idb.borrow_mut();
            let req = &mut a.reqs[r];
            req.done = false;
            req.op = Some(op);
            r
        }
        None => new_request(vm, h, C::IDBRequest, Some(t), source, Some(op)).0,
    };
    let mut a = h.idb.borrow_mut();
    a.txs[t].pending.push_back(r);
    a.queue.push_back(r);
    Ok(Value::Object(a.reqs[r].obj))
}

fn active(vm: &mut Vm, h: &Host, t: usize) -> JsResult<()> {
    if h.idb.borrow().txs[t].state != TxState::Active {
        return throw(vm, "TransactionInactiveError", "the transaction is not active");
    }
    Ok(())
}

pub fn setup_request(vm: &mut Vm, proto: ObjRef) {
    fn req<T>(vm: &mut Vm, c: &NativeCall, f: impl FnOnce(&Req) -> T) -> JsResult<T> {
        let (h, r) = id_of(vm, &c.this, C::IDBRequest)?;
        let a = h.idb.borrow();
        Ok(f(&a.reqs[r]))
    }
    attr(
        vm,
        proto,
        "result",
        |vm, c| {
            let (done, v) = req(vm, &c, |r| (r.done, r.result.clone()))?;
            if !done {
                return throw(vm, "InvalidStateError", "the request is not done");
            }
            Ok(v)
        },
        None,
    );
    attr(
        vm,
        proto,
        "error",
        |vm, c| {
            let (done, v) = req(vm, &c, |r| (r.done, r.error.clone()))?;
            if !done {
                return throw(vm, "InvalidStateError", "the request is not done");
            }
            Ok(if v.is_undefined() { Value::Null } else { v })
        },
        None,
    );
    attr(vm, proto, "source", |vm, c| req(vm, &c, |r| r.source.clone()), None);
    attr(
        vm,
        proto,
        "transaction",
        |vm, c| {
            let (h, r) = id_of(vm, &c.this, C::IDBRequest)?;
            let a = h.idb.borrow();
            Ok(a.reqs[r].tx.map_or(Value::Null, |t| Value::Object(a.txs[t].obj)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "readyState",
        |vm, c| {
            let done = req(vm, &c, |r| r.done)?;
            Ok(js(if done { "done" } else { "pending" }))
        },
        None,
    );
    crate::events::setup_named_handlers(vm, proto, &["onsuccess", "onerror"]);
}

pub fn setup_open_request(vm: &mut Vm, proto: ObjRef) {
    crate::events::setup_named_handlers(vm, proto, &["onblocked", "onupgradeneeded"]);
}

pub fn setup_version_change_event(vm: &mut Vm, proto: ObjRef) {
    crate::events::define_fields(vm, proto, C::IDBVersionChangeEvent, &[]);
}

/// `[EnforceRange] unsigned long long` (WebIDL §3.2.4.8).
fn enforce_u64(vm: &mut Vm, v: &Value) -> JsResult<u64> {
    let n = vm.to_number(v)?;
    if !n.is_finite() {
        return vm.type_error("the version must be a finite number");
    }
    let n = n.trunc();
    if !(0.0..=9007199254740991.0).contains(&n) {
        return vm.type_error("the version is out of range");
    }
    Ok(n as u64)
}

fn open_request(vm: &mut Vm, c: &NativeCall, delete: bool) -> R {
    this_of(vm, &c.this, C::IDBFactory)?;
    if c.args.is_empty() {
        return vm.type_error("a database name is needed");
    }
    let h = host(vm)?;
    let name = name_arg(vm, &c.arg(0))?;
    let version = if delete || c.arg(1).is_undefined() {
        None
    } else {
        let v = enforce_u64(vm, &c.arg(1))?;
        if v == 0 {
            return vm.type_error("the version must not be 0");
        }
        Some(v)
    };
    let sk = storage_key(vm, &h)?;
    let agent = agent_id(&h);
    let (r, obj) = new_request(vm, &h, C::IDBOpenDBRequest, None, Value::Null, None);
    let qid = (agent << 40) | r as u64;
    let key = (sk, name);
    world().queues.entry(key.clone()).or_default().push_back(qid);
    let mut a = h.idb.borrow_mut();
    a.reqs[r].open =
        Some(Open { delete, version, key, qid, stage: Stage::Queued, conn: None, old: 0, new: 0 });
    a.opens.push(r);
    Ok(Value::Object(obj))
}

pub fn setup_factory(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "open", 1, |vm, c| open_request(vm, &c, false));
    op(vm, proto, "deleteDatabase", 1, |vm, c| open_request(vm, &c, true));
    op(vm, proto, "databases", 0, |vm, c| {
        let p = vm.new_promise(None);
        // A promise-returning operation rejects instead of throwing (WebIDL §3.7.7).
        if let Err(e) = this_of(vm, &c.this, C::IDBFactory) {
            vm.reject_promise(p, e);
            return Ok(Value::Object(p));
        }
        let h = host(vm)?;
        match storage_key(vm, &h) {
            Err(e) => vm.reject_promise(p, e),
            Ok(sk) => {
                let list: Vec<(Name, u64)> = {
                    let w = world();
                    let mut l: Vec<(Name, u64)> = w
                        .dbs
                        .iter()
                        .filter(|((k, _), _)| *k == sk)
                        .filter_map(|((_, n), d)| {
                            // A running upgrade's version isn't committed yet.
                            let upgrading =
                                d.transactions.iter().find(|t| t.mode == Mode::VersionChange && t.started);
                            let v = upgrading
                                .and_then(|t| t.snapshot.as_ref().map(|(v, _)| *v))
                                .unwrap_or(d.version);
                            (v > 0).then(|| (n.clone(), v))
                        })
                        .collect();
                    l.sort();
                    l
                };
                let mut out = Vec::with_capacity(list.len());
                for (n, v) in list {
                    let o = vm.new_object();
                    vm.create_data_property(o, PropKey::lit("name"), utf16(&n))?;
                    vm.create_data_property(o, PropKey::lit("version"), Value::Number(v as f64))?;
                    out.push(Value::Object(o));
                }
                let arr = vm.new_array(out);
                vm.fulfill_promise(p, Value::Object(arr));
            }
        }
        Ok(Value::Object(p))
    });
    op(vm, proto, "cmp", 2, |vm, c| {
        this_of(vm, &c.this, C::IDBFactory)?;
        if c.args.len() < 2 {
            return vm.type_error("cmp needs two keys");
        }
        let a = key::to_key_or_throw(vm, &c.arg(0))?;
        let b = key::to_key_or_throw(vm, &c.arg(1))?;
        Ok(Value::Number(match a.cmp(&b) {
            std::cmp::Ordering::Less => -1.0,
            std::cmp::Ordering::Equal => 0.0,
            std::cmp::Ordering::Greater => 1.0,
        }))
    });
}

// ---- IDBDatabase ----

fn the_upgrade(h: &Host, c: usize) -> Option<usize> {
    // It stays the connection's upgrade transaction, aborted or not, until its complete or
    // abort event fires (abort() leaves createObjectStore() throwing
    // TransactionInactiveError; in the abort handler it throws InvalidStateError).
    let a = h.idb.borrow();
    a.txs.iter().position(|t| t.conn == c && t.mode == Mode::VersionChange && !t.ended)
}

pub fn setup_database(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "name",
        |vm, c| {
            let (h, i) = id_of(vm, &c.this, C::IDBDatabase)?;
            let n = h.idb.borrow().conns[i].key.1.clone();
            Ok(utf16(&n))
        },
        None,
    );
    attr(
        vm,
        proto,
        "version",
        |vm, c| {
            let (h, i) = id_of(vm, &c.this, C::IDBDatabase)?;
            let v = h.idb.borrow().conns[i].version;
            Ok(Value::Number(v as f64))
        },
        None,
    );
    attr(
        vm,
        proto,
        "objectStoreNames",
        |vm, c| {
            let (h, i) = id_of(vm, &c.this, C::IDBDatabase)?;
            let names = h.idb.borrow().conns[i].store_names.clone();
            Ok(string_list(vm, &h, &names))
        },
        None,
    );
    op(vm, proto, "close", 0, |vm, c| {
        let (h, i) = id_of(vm, &c.this, C::IDBDatabase)?;
        h.idb.borrow_mut().conns[i].close_pending = true;
        close_connections(&h);
        Ok(Value::Undefined)
    });
    op(vm, proto, "createObjectStore", 1, create_object_store);
    op(vm, proto, "deleteObjectStore", 1, |vm, c| {
        let (h, ci) = id_of(vm, &c.this, C::IDBDatabase)?;
        if c.args.is_empty() {
            return vm.type_error("deleteObjectStore needs a name");
        }
        let name = name_arg(vm, &c.arg(0))?;
        let Some(t) = the_upgrade(&h, ci) else {
            return throw(vm, "InvalidStateError", "not in an upgrade transaction");
        };
        active(vm, &h, t)?;
        if !h.idb.borrow().conns[ci].store_names.contains(&name) {
            return throw(vm, "NotFoundError", "no such object store");
        }
        let key = h.idb.borrow().conns[ci].key.clone();
        let handle = {
            let a = h.idb.borrow();
            a.txs[t]
                .stores
                .iter()
                .find(|(n, s)| *n == name && !a.stores[*s].deleted)
                .map(|(_, s)| (a.id << 40) | *s as u64)
        };
        if let Some(db) = world().dbs.get_mut(&key) {
            if let (Some(st), Some(id)) = (db.stores.remove(&name), handle) {
                db.dropped.push((id, st));
            }
        }
        let mut a = h.idb.borrow_mut();
        a.conns[ci].store_names.retain(|n| *n != name);
        let handles: Vec<usize> =
            a.txs[t].stores.iter().filter(|(n, _)| *n == name).map(|(_, s)| *s).collect();
        for s in handles {
            a.stores[s].deleted = true;
            let idx: Vec<usize> = a.stores[s].indexes.iter().map(|(_, i)| *i).collect();
            for i in idx {
                a.indexes[i].deleted = true;
            }
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "transaction", 1, transaction);
    crate::events::setup_named_handlers(vm, proto, &["onabort", "onclose", "onerror", "onversionchange"]);
}

/// `createObjectStore(name, options)` (§4.4).
fn create_object_store(vm: &mut Vm, c: NativeCall) -> R {
    let (h, ci) = id_of(vm, &c.this, C::IDBDatabase)?;
    if c.args.is_empty() {
        return vm.type_error("createObjectStore needs a name");
    }
    let name = name_arg(vm, &c.arg(0))?;
    let options = c.arg(1);
    if !matches!(options, Value::Undefined | Value::Null | Value::Object(_)) {
        return vm.type_error("the options must be a dictionary");
    }
    let auto = {
        let v = dict_get(vm, &options, "autoIncrement")?;
        vm.to_boolean(&v)
    };
    let path_v = dict_get(vm, &options, "keyPath")?;
    let Some(t) = the_upgrade(&h, ci) else {
        return throw(vm, "InvalidStateError", "not in an upgrade transaction");
    };
    active(vm, &h, t)?;
    let path = key::to_key_path(vm, &path_v)?;
    if h.idb.borrow().conns[ci].store_names.contains(&name) {
        return throw(vm, "ConstraintError", "an object store with that name exists");
    }
    if auto && matches!(&path, Some(KeyPath::String(s)) if s.is_empty())
        || auto && matches!(path, Some(KeyPath::Array(_)))
    {
        return throw(vm, "InvalidAccessError", "a key generator needs a non-empty string key path or none");
    }
    let key = h.idb.borrow().conns[ci].key.clone();
    if let Some(db) = world().dbs.get_mut(&key) {
        db.stores.insert(name.clone(), world::Store::new(path, auto));
    }
    h.idb.borrow_mut().conns[ci].store_names.push(name.clone());
    h.idb.borrow_mut().conns[ci].store_names.sort();
    let s = store_handle(vm, &h, t, &name, None);
    let o = h.idb.borrow().stores[s].obj;
    Ok(Value::Object(o))
}

/// The object store handle for `name` in transaction `t` (made on first use).
fn store_handle(vm: &mut Vm, h: &Host, t: usize, name: &Name, original: Option<Name>) -> usize {
    {
        let a = h.idb.borrow();
        if let Some(&(_, s)) = a.txs[t].stores.iter().find(|(n, s)| n == name && !a.stores[*s].deleted) {
            return s;
        }
    }
    let s = h.idb.borrow().stores.len();
    let obj = new_obj(vm, h, C::IDBObjectStore, s);
    let mut a = h.idb.borrow_mut();
    a.stores.push(StoreH {
        obj,
        tx: t,
        name: name.clone(),
        original,
        deleted: false,
        indexes: Vec::new(),
        key_path: Value::Undefined,
    });
    a.txs[t].stores.push((name.clone(), s));
    s
}

/// `transaction(storeNames, mode, options)` (§4.4).
fn transaction(vm: &mut Vm, c: NativeCall) -> R {
    let (h, ci) = id_of(vm, &c.this, C::IDBDatabase)?;
    if c.args.is_empty() {
        return vm.type_error("transaction needs store names");
    }
    let names_v = c.arg(0);
    let names: Vec<Name> = if matches!(names_v, Value::Object(_)) && crate::host::is_iterable(vm, &names_v) {
        let items = crate::host::sequence(vm, &names_v)?;
        let mut out = Vec::new();
        for i in &items {
            out.push(name_arg(vm, i)?);
        }
        out
    } else {
        vec![name_arg(vm, &names_v)?]
    };
    // IDBTransactionMode (WebIDL enum conversion); "versionchange" is a valid value that
    // step 6 refuses, after the store name checks.
    let mode = match c.arg(1) {
        Value::Undefined => Mode::ReadOnly,
        v => match crate::host::rstr(vm, &v)?.as_str() {
            "readonly" => Mode::ReadOnly,
            "readwrite" => Mode::ReadWrite,
            "versionchange" => Mode::VersionChange,
            other => return vm.type_error(&format!("'{other}' is not a transaction mode")),
        },
    };
    let durability = match dict_get(vm, &c.arg(2), "durability")? {
        Value::Undefined => "default",
        v => match crate::host::rstr(vm, &v)?.as_str() {
            "default" => "default",
            "strict" => "strict",
            "relaxed" => "relaxed",
            other => return vm.type_error(&format!("'{other}' is not a durability")),
        },
    };
    if the_upgrade(&h, ci).is_some() {
        return throw(vm, "InvalidStateError", "an upgrade transaction is running");
    }
    let (closing, known) = {
        let a = h.idb.borrow();
        (a.conns[ci].close_pending, a.conns[ci].store_names.clone())
    };
    if closing {
        return throw(vm, "InvalidStateError", "the connection is closing");
    }
    let mut scope = names;
    scope.sort();
    scope.dedup();
    if let Some(missing) = scope.iter().find(|n| !known.contains(n)) {
        return throw(
            vm,
            "NotFoundError",
            &format!("no object store named {}", String::from_utf16_lossy(missing)),
        );
    }
    if scope.is_empty() {
        return throw(vm, "InvalidAccessError", "a transaction needs at least one object store");
    }
    if mode == Mode::VersionChange {
        return vm.type_error("transaction() can't make a versionchange transaction");
    }
    let (key, conn_wid) = {
        let a = h.idb.borrow();
        (a.conns[ci].key.clone(), a.conns[ci].wid)
    };
    let wid = {
        let mut w = world();
        let wid = w.next_id();
        if let Some(db) = w.dbs.get_mut(&key) {
            db.transactions.push(world::Tx {
                id: wid,
                conn: conn_wid,
                scope: scope.clone(),
                mode,
                started: false,
                snapshot: None,
            });
        }
        wid
    };
    let t = h.idb.borrow().txs.len();
    let obj = new_obj(vm, &h, C::IDBTransaction, t);
    h.idb.borrow_mut().txs.push(Tx {
        obj,
        wid,
        conn: ci,
        scope,
        mode,
        state: TxState::Active,
        started: false,
        durability,
        error: Value::Null,
        pending: VecDeque::new(),
        stores: Vec::new(),
        cleanup: true,
        upgrade: None,
        ended: false,
        before: None,
        aborted: false,
    });
    Ok(Value::Object(obj))
}

// ---- IDBTransaction ----

pub fn setup_transaction(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "objectStoreNames",
        |vm, c| {
            let (h, t) = id_of(vm, &c.this, C::IDBTransaction)?;
            let names = {
                let a = h.idb.borrow();
                let tx = &a.txs[t];
                if tx.mode == Mode::VersionChange {
                    a.conns[tx.conn].store_names.clone()
                } else {
                    tx.scope.clone()
                }
            };
            Ok(string_list(vm, &h, &names))
        },
        None,
    );
    attr(
        vm,
        proto,
        "mode",
        |vm, c| {
            let (h, t) = id_of(vm, &c.this, C::IDBTransaction)?;
            let m = h.idb.borrow().txs[t].mode;
            Ok(js(match m {
                Mode::ReadOnly => "readonly",
                Mode::ReadWrite => "readwrite",
                Mode::VersionChange => "versionchange",
            }))
        },
        None,
    );
    attr(
        vm,
        proto,
        "durability",
        |vm, c| {
            let (h, t) = id_of(vm, &c.this, C::IDBTransaction)?;
            let d = h.idb.borrow().txs[t].durability;
            Ok(js(d))
        },
        None,
    );
    attr(
        vm,
        proto,
        "db",
        |vm, c| {
            let (h, t) = id_of(vm, &c.this, C::IDBTransaction)?;
            let a = h.idb.borrow();
            Ok(Value::Object(a.conns[a.txs[t].conn].obj))
        },
        None,
    );
    attr(
        vm,
        proto,
        "error",
        |vm, c| {
            let (h, t) = id_of(vm, &c.this, C::IDBTransaction)?;
            let e = h.idb.borrow().txs[t].error.clone();
            Ok(e)
        },
        None,
    );
    op(vm, proto, "objectStore", 1, |vm, c| {
        let (h, t) = id_of(vm, &c.this, C::IDBTransaction)?;
        if c.args.is_empty() {
            return vm.type_error("objectStore needs a name");
        }
        let name = name_arg(vm, &c.arg(0))?;
        let (finished, in_scope) = {
            let a = h.idb.borrow();
            let tx = &a.txs[t];
            let names =
                if tx.mode == Mode::VersionChange { &a.conns[tx.conn].store_names } else { &tx.scope };
            (tx.state == TxState::Finished, names.contains(&name))
        };
        if finished {
            return throw(vm, "InvalidStateError", "the transaction has finished");
        }
        if !in_scope {
            return throw(vm, "NotFoundError", "the object store is not in the transaction's scope");
        }
        let s = store_handle(vm, &h, t, &name, Some(name.clone()));
        let o = h.idb.borrow().stores[s].obj;
        Ok(Value::Object(o))
    });
    op(vm, proto, "abort", 0, |vm, c| {
        let (h, t) = id_of(vm, &c.this, C::IDBTransaction)?;
        let state = h.idb.borrow().txs[t].state;
        if matches!(state, TxState::Committing | TxState::Finished) {
            return throw(vm, "InvalidStateError", "the transaction is committing or finished");
        }
        h.idb.borrow_mut().txs[t].state = TxState::Inactive;
        abort_tx(&h, t, Value::Null);
        Ok(Value::Undefined)
    });
    op(vm, proto, "commit", 0, |vm, c| {
        let (h, t) = id_of(vm, &c.this, C::IDBTransaction)?;
        if h.idb.borrow().txs[t].state != TxState::Active {
            return throw(vm, "InvalidStateError", "the transaction is not active");
        }
        h.idb.borrow_mut().txs[t].state = TxState::Committing;
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["onabort", "oncomplete", "onerror"]);
}

// ---- IDBKeyRange ----

fn new_range(vm: &mut Vm, h: &Host, r: Range) -> Value {
    let id = {
        let mut a = h.idb.borrow_mut();
        a.ranges.push(r);
        a.ranges.len() - 1
    };
    Value::Object(new_obj(vm, h, C::IDBKeyRange, id))
}

fn range_of(vm: &Vm, h: &Host, v: &Value) -> Option<Range> {
    let (c, id) = vm.host_data(v)?;
    (c == C::IDBKeyRange as u32).then(|| h.idb.borrow().ranges.get(id as usize).cloned()).flatten()
}

/// §7.5 "convert a value to a key range" (`null_ok`: null and undefined are unbounded).
fn to_range(vm: &mut Vm, h: &Host, v: &Value, null_ok: bool) -> JsResult<Range> {
    if let Some(r) = range_of(vm, h, v) {
        return Ok(r);
    }
    if v.is_nullish() {
        if null_ok {
            return Ok(Range::unbounded());
        }
        return throw(vm, "DataError", "a key or key range is needed");
    }
    match key::to_key(vm, v)? {
        Some(k) => Ok(Range::only(k)),
        None => throw(vm, "DataError", "the value is not a valid key or key range"),
    }
}

pub fn setup_key_range(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    fn this_range(vm: &mut Vm, c: &NativeCall) -> JsResult<Range> {
        let (h, i) = id_of(vm, &c.this, C::IDBKeyRange)?;
        let r = h.idb.borrow().ranges[i].clone();
        Ok(r)
    }
    attr(
        vm,
        proto,
        "lower",
        |vm, c| {
            let r = this_range(vm, &c)?;
            Ok(r.lower.as_ref().map_or(Value::Undefined, |k| key::key_to_value(vm, k)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "upper",
        |vm, c| {
            let r = this_range(vm, &c)?;
            Ok(r.upper.as_ref().map_or(Value::Undefined, |k| key::key_to_value(vm, k)))
        },
        None,
    );
    attr(vm, proto, "lowerOpen", |vm, c| Ok(Value::Bool(this_range(vm, &c)?.lower_open)), None);
    attr(vm, proto, "upperOpen", |vm, c| Ok(Value::Bool(this_range(vm, &c)?.upper_open)), None);
    op(vm, proto, "includes", 1, |vm, c| {
        let r = this_range(vm, &c)?;
        if c.args.is_empty() {
            return vm.type_error("includes needs a key");
        }
        let k = key::to_key_or_throw(vm, &c.arg(0))?;
        Ok(Value::Bool(r.contains(&k)))
    });
    op(vm, ctor, "only", 1, |vm, c| {
        if c.args.is_empty() {
            return vm.type_error("only needs a key");
        }
        let k = key::to_key_or_throw(vm, &c.arg(0))?;
        let h = host(vm)?;
        Ok(new_range(vm, &h, Range::only(k)))
    });
    op(vm, ctor, "lowerBound", 1, |vm, c| {
        if c.args.is_empty() {
            return vm.type_error("lowerBound needs a key");
        }
        let k = key::to_key_or_throw(vm, &c.arg(0))?;
        let open = vm.to_boolean(&c.arg(1));
        let h = host(vm)?;
        Ok(new_range(vm, &h, Range { lower: Some(k), upper: None, lower_open: open, upper_open: true }))
    });
    op(vm, ctor, "upperBound", 1, |vm, c| {
        if c.args.is_empty() {
            return vm.type_error("upperBound needs a key");
        }
        let k = key::to_key_or_throw(vm, &c.arg(0))?;
        let open = vm.to_boolean(&c.arg(1));
        let h = host(vm)?;
        Ok(new_range(vm, &h, Range { lower: None, upper: Some(k), lower_open: true, upper_open: open }))
    });
    op(vm, ctor, "bound", 2, |vm, c| {
        if c.args.len() < 2 {
            return vm.type_error("bound needs two keys");
        }
        let lower = key::to_key_or_throw(vm, &c.arg(0))?;
        let upper = key::to_key_or_throw(vm, &c.arg(1))?;
        let (lo, uo) = (vm.to_boolean(&c.arg(2)), vm.to_boolean(&c.arg(3)));
        if lower > upper || (lower == upper && (lo || uo)) {
            return throw(vm, "DataError", "the lower bound is above the upper bound");
        }
        let h = host(vm)?;
        Ok(new_range(
            vm,
            &h,
            Range { lower: Some(lower), upper: Some(upper), lower_open: lo, upper_open: uo },
        ))
    });
}

// ---- IDBObjectStore and IDBIndex ----

/// What a store or index method works on.
struct Src {
    h: Rc<Host>,
    t: usize,
    store: usize,
    index: Option<usize>,
    obj: ObjRef,
}

impl Src {
    fn store_name(&self) -> Name {
        self.h.idb.borrow().stores[self.store].name.clone()
    }
    fn mode(&self) -> Mode {
        self.h.idb.borrow().txs[self.t].mode
    }
    fn key(&self) -> (String, Name) {
        tx_key(&self.h, self.t)
    }
    /// Read the world's record of the object store.
    fn with_store<T>(&self, f: impl FnOnce(Option<&world::Store>) -> T) -> T {
        let key = self.key();
        let name = self.store_name();
        let w = world();
        f(w.dbs.get(&key).and_then(|d| d.stores.get(&name)))
    }
}

/// `this` as a store (or index) handle; InvalidStateError once deleted (step 3 of most methods).
fn src(vm: &mut Vm, this: &Value, index: bool) -> JsResult<Src> {
    let h = host(vm)?;
    let (store, idx, obj) = if index {
        let (_, i) = id_of(vm, this, C::IDBIndex)?;
        let a = h.idb.borrow();
        (a.indexes[i].store, Some(i), a.indexes[i].obj)
    } else {
        let (_, s) = id_of(vm, this, C::IDBObjectStore)?;
        (s, None, h.idb.borrow().stores[s].obj)
    };
    let (t, deleted) = {
        let a = h.idb.borrow();
        (a.stores[store].tx, a.stores[store].deleted || idx.is_some_and(|i| a.indexes[i].deleted))
    };
    if deleted {
        return throw(vm, "InvalidStateError", "the object store or index has been deleted");
    }
    Ok(Src { h, t, store, index: idx, obj })
}

/// `src` and an active transaction.
fn src_active(vm: &mut Vm, this: &Value, index: bool) -> JsResult<Src> {
    let s = src(vm, this, index)?;
    active(vm, &s.h, s.t)?;
    Ok(s)
}

fn writable(vm: &mut Vm, s: &Src) -> JsResult<()> {
    if s.mode() == Mode::ReadOnly {
        return throw(vm, "ReadOnlyError", "the transaction is read-only");
    }
    Ok(())
}

/// `[EnforceRange] unsigned long` (an optional count: undefined is 0).
fn enforce_u32(vm: &mut Vm, v: &Value) -> JsResult<u32> {
    if v.is_undefined() {
        return Ok(0);
    }
    let n = vm.to_number(v)?;
    if !n.is_finite() {
        return vm.type_error("the count must be a finite number");
    }
    let n = n.trunc();
    if !(0.0..=4294967295.0).contains(&n) {
        return vm.type_error("the count is out of range");
    }
    Ok(n as u32)
}

fn direction(vm: &mut Vm, v: &Value) -> JsResult<Dir> {
    if v.is_undefined() {
        return Ok(Dir::Next);
    }
    let s = crate::host::rstr(vm, v)?;
    match Dir::parse(&s) {
        Some(d) => Ok(d),
        None => vm.type_error(&format!("'{s}' is not a cursor direction")),
    }
}

/// "is a potentially valid key range": a key range, or a value of a key's type (even an
/// invalid one, which then fails as a DataError rather than read as a dictionary).
fn potentially_valid_range(vm: &mut Vm, h: &Host, v: &Value) -> bool {
    if range_of(vm, h, v).is_some() {
        return true;
    }
    match v {
        Value::Number(_) | Value::String(_) => true,
        Value::Object(o) => {
            matches!(vm.heap.obj(*o).kind, bb_js::vm::heap::Kind::Date(_))
                || vm.buffer_source_detached(v).is_some()
                || vm.is_array(v).unwrap_or(false)
        }
        _ => false,
    }
}

/// An IDBGetAllOptions dictionary (members in order: count, direction, query).
fn get_all_options(vm: &mut Vm, h: &Host, o: &Value) -> JsResult<(Range, u32, Dir)> {
    if !matches!(o, Value::Undefined | Value::Null | Value::Object(_)) {
        return vm.type_error("the options must be a dictionary");
    }
    let count = {
        let v = dict_get(vm, o, "count")?;
        enforce_u32(vm, &v)?
    };
    let dir = {
        let v = dict_get(vm, o, "direction")?;
        direction(vm, &v)?
    };
    let query = dict_get(vm, o, "query")?;
    Ok((to_range(vm, h, &query, true)?, count, dir))
}

pub fn setup_record(vm: &mut Vm, proto: ObjRef) {
    fn slot(vm: &mut Vm, c: &NativeCall, i: usize) -> R {
        this_of(vm, &c.this, C::IDBRecord)?;
        let Value::Object(o) = c.this else { return Ok(Value::Undefined) };
        Ok(vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or(Value::Undefined))
    }
    attr(vm, proto, "key", |vm, c| slot(vm, &c, 0), None);
    attr(vm, proto, "primaryKey", |vm, c| slot(vm, &c, 1), None);
    attr(vm, proto, "value", |vm, c| slot(vm, &c, 2), None);
}

/// `put()` and `add()` (§4.5 "add or put").
fn add_or_put(vm: &mut Vm, c: &NativeCall, no_overwrite: bool) -> R {
    let s = src(vm, &c.this, false)?;
    if c.args.is_empty() {
        return vm.type_error("a value is needed");
    }
    active(vm, &s.h, s.t)?;
    writable(vm, &s)?;
    let (path, auto) =
        s.with_store(|st| st.map_or((None, false), |st| (st.key_path.clone(), st.auto_increment)));
    let key_given = c.args.len() > 1 && !c.arg(1).is_undefined();
    if path.is_some() && key_given {
        return throw(vm, "DataError", "a store with in-line keys takes no key argument");
    }
    if path.is_none() && !auto && !key_given {
        return throw(vm, "DataError", "a store with out-of-line keys and no key generator needs a key");
    }
    let mut key = None;
    if key_given {
        key = Some(key::to_key_or_throw(vm, &c.arg(1))?);
    }
    // The transaction is inactive while the value is cloned (§4.5 step 10).
    h_state(&s.h, s.t, TxState::Inactive);
    let cloned = clone_value(vm, &c.arg(0));
    h_state(&s.h, s.t, TxState::Active);
    let ser = cloned?;
    let mut inject = false;
    if let Some(p) = &path {
        let copy = deserialize(vm, &ser)?;
        match key::extract_key(vm, &copy, p, false)? {
            Some(Some(mut k)) => {
                key = Some(k.remove(0));
            }
            Some(None) => return throw(vm, "DataError", "the key path yields an invalid key"),
            None => {
                if !auto {
                    return throw(vm, "DataError", "the key path yields no key");
                }
                let KeyPath::String(p) = p else {
                    return throw(vm, "DataError", "the key path yields no key");
                };
                if !key::can_inject(vm, &copy, p)? {
                    return throw(vm, "DataError", "the key can't be injected into the value");
                }
                inject = true;
            }
        }
    }
    place(
        vm,
        &s.h,
        s.t,
        Value::Object(s.obj),
        OpKind::Put { store: s.store, value: ser, key, no_overwrite, inject },
        None,
    )
}

fn h_state(h: &Host, t: usize, st: TxState) {
    h.idb.borrow_mut().txs[t].state = st;
}

/// get, getKey, getAll, getAllKeys, count, openCursor and openKeyCursor, shared by
/// IDBObjectStore and IDBIndex.
fn setup_reads(vm: &mut Vm, proto: ObjRef, index: bool) {
    fn get(vm: &mut Vm, c: &NativeCall, index: bool, what: What) -> R {
        let s = src_active(vm, &c.this, index)?;
        if c.args.is_empty() {
            return vm.type_error("a key or key range is needed");
        }
        let range = to_range(vm, &s.h, &c.arg(0), false)?;
        let (store, index) = (s.store, s.index);
        place(vm, &s.h, s.t, Value::Object(s.obj), OpKind::Get { store, index, range, what }, None)
    }
    /// getAll(queryOrOptions, count) and getAllKeys(): a key or key range, or an
    /// IDBGetAllOptions dictionary (whose count wins over the argument).
    fn get_all(vm: &mut Vm, c: &NativeCall, index: bool, what: All) -> R {
        let count = enforce_u32(vm, &c.arg(1))?;
        let s = src_active(vm, &c.this, index)?;
        let q = c.arg(0);
        let (range, count, dir) = if q.is_nullish() || potentially_valid_range(vm, &s.h, &q) {
            (to_range(vm, &s.h, &q, true)?, count, Dir::Next)
        } else {
            get_all_options(vm, &s.h, &q)?
        };
        let (store, index) = (s.store, s.index);
        place(
            vm,
            &s.h,
            s.t,
            Value::Object(s.obj),
            OpKind::GetAll { store, index, range, count, what, dir },
            None,
        )
    }
    /// getAllRecords(options).
    fn get_all_records(vm: &mut Vm, c: &NativeCall, index: bool) -> R {
        let o = c.arg(0);
        if !matches!(o, Value::Undefined | Value::Null | Value::Object(_)) {
            return vm.type_error("the options must be a dictionary");
        }
        // The dictionary converts before the method's steps (WebIDL), its range after.
        let count = {
            let v = dict_get(vm, &o, "count")?;
            enforce_u32(vm, &v)?
        };
        let dir = {
            let v = dict_get(vm, &o, "direction")?;
            direction(vm, &v)?
        };
        let query = dict_get(vm, &o, "query")?;
        let s = src_active(vm, &c.this, index)?;
        let range = to_range(vm, &s.h, &query, true)?;
        let (store, index) = (s.store, s.index);
        place(
            vm,
            &s.h,
            s.t,
            Value::Object(s.obj),
            OpKind::GetAll { store, index, range, count, what: All::Records, dir },
            None,
        )
    }
    fn open_cursor(vm: &mut Vm, c: &NativeCall, index: bool, key_only: bool) -> R {
        let dir = direction(vm, &c.arg(1))?;
        let s = src_active(vm, &c.this, index)?;
        let range = to_range(vm, &s.h, &c.arg(0), true)?;
        let (r, _) = new_request(vm, &s.h, C::IDBRequest, Some(s.t), Value::Object(s.obj), None);
        let id = s.h.idb.borrow().cursors.len();
        let class = if key_only { C::IDBCursor } else { C::IDBCursorWithValue };
        let obj = new_obj(vm, &s.h, class, id);
        s.h.idb.borrow_mut().cursors.push(Cursor {
            obj,
            tx: s.t,
            store: s.store,
            index: s.index,
            dir,
            range,
            position: None,
            store_position: None,
            key: None,
            primary: None,
            value: None,
            cache: [Value::Undefined, Value::Undefined, Value::Undefined],
            got_value: false,
            key_only,
            request: r,
        });
        place(
            vm,
            &s.h,
            s.t,
            Value::Object(s.obj),
            OpKind::Iterate { cursor: id, key: None, primary: None, count: 1 },
            Some(r),
        )
    }
    if index {
        op(vm, proto, "get", 1, |vm, c| get(vm, &c, true, What::Value));
        op(vm, proto, "getKey", 1, |vm, c| get(vm, &c, true, What::Key));
        op(vm, proto, "getAll", 0, |vm, c| get_all(vm, &c, true, All::Values));
        op(vm, proto, "getAllKeys", 0, |vm, c| get_all(vm, &c, true, All::Keys));
        op(vm, proto, "getAllRecords", 0, |vm, c| get_all_records(vm, &c, true));
        op(vm, proto, "openCursor", 0, |vm, c| open_cursor(vm, &c, true, false));
        op(vm, proto, "openKeyCursor", 0, |vm, c| open_cursor(vm, &c, true, true));
    } else {
        op(vm, proto, "get", 1, |vm, c| get(vm, &c, false, What::Value));
        op(vm, proto, "getKey", 1, |vm, c| get(vm, &c, false, What::Key));
        op(vm, proto, "getAll", 0, |vm, c| get_all(vm, &c, false, All::Values));
        op(vm, proto, "getAllKeys", 0, |vm, c| get_all(vm, &c, false, All::Keys));
        op(vm, proto, "getAllRecords", 0, |vm, c| get_all_records(vm, &c, false));
        op(vm, proto, "openCursor", 0, |vm, c| open_cursor(vm, &c, false, false));
        op(vm, proto, "openKeyCursor", 0, |vm, c| open_cursor(vm, &c, false, true));
    }
    fn count(vm: &mut Vm, c: &NativeCall, index: bool) -> R {
        let s = src_active(vm, &c.this, index)?;
        let range = to_range(vm, &s.h, &c.arg(0), true)?;
        let (store, index) = (s.store, s.index);
        place(vm, &s.h, s.t, Value::Object(s.obj), OpKind::Count { store, index, range }, None)
    }
    if index {
        op(vm, proto, "count", 0, |vm, c| count(vm, &c, true));
    } else {
        op(vm, proto, "count", 0, |vm, c| count(vm, &c, false));
    }
}

/// The `name` setter of IDBObjectStore and IDBIndex (§4.5, §4.6).
fn rename(vm: &mut Vm, c: &NativeCall, index: bool) -> R {
    let new = name_arg(vm, &c.arg(0))?;
    let h = host(vm)?;
    let (store, idx) = if index {
        let (_, i) = id_of(vm, &c.this, C::IDBIndex)?;
        (h.idb.borrow().indexes[i].store, Some(i))
    } else {
        (id_of(vm, &c.this, C::IDBObjectStore)?.1, None)
    };
    let t = h.idb.borrow().stores[store].tx;
    if h.idb.borrow().txs[t].mode != Mode::VersionChange {
        return throw(vm, "InvalidStateError", "renaming needs an upgrade transaction");
    }
    let deleted = {
        let a = h.idb.borrow();
        a.stores[store].deleted || idx.is_some_and(|i| a.indexes[i].deleted)
    };
    if deleted {
        return throw(vm, "InvalidStateError", "the object store or index has been deleted");
    }
    active(vm, &h, t)?;
    let key = tx_key(&h, t);
    let store_name = h.idb.borrow().stores[store].name.clone();
    match idx {
        None => {
            if store_name == new {
                return Ok(Value::Undefined);
            }
            let ci = h.idb.borrow().txs[t].conn;
            if h.idb.borrow().conns[ci].store_names.contains(&new) {
                return throw(vm, "ConstraintError", "an object store with that name exists");
            }
            if let Some(db) = world().dbs.get_mut(&key) {
                if let Some(st) = db.stores.remove(&store_name) {
                    db.stores.insert(new.clone(), st);
                }
            }
            let mut a = h.idb.borrow_mut();
            for n in a.conns[ci].store_names.iter_mut() {
                if *n == store_name {
                    *n = new.clone();
                }
            }
            a.conns[ci].store_names.sort();
            a.stores[store].name = new.clone();
            for (n, s) in a.txs[t].stores.iter_mut() {
                if *s == store {
                    *n = new.clone();
                }
            }
        }
        Some(i) => {
            let old = h.idb.borrow().indexes[i].name.clone();
            if old == new {
                return Ok(Value::Undefined);
            }
            let exists = {
                let w = world();
                w.dbs
                    .get(&key)
                    .and_then(|d| d.stores.get(&store_name))
                    .is_some_and(|s| s.indexes.contains_key(&new))
            };
            if exists {
                return throw(vm, "ConstraintError", "an index with that name exists");
            }
            if let Some(st) = world().dbs.get_mut(&key).and_then(|d| d.stores.get_mut(&store_name)) {
                if let Some(ix) = st.indexes.remove(&old) {
                    st.indexes.insert(new.clone(), ix);
                }
            }
            let mut a = h.idb.borrow_mut();
            a.indexes[i].name = new.clone();
            for (n, x) in a.stores[store].indexes.iter_mut() {
                if *x == i {
                    *n = new.clone();
                }
            }
        }
    }
    Ok(Value::Undefined)
}

pub fn setup_object_store(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "name",
        |vm, c| {
            let (h, s) = id_of(vm, &c.this, C::IDBObjectStore)?;
            let n = h.idb.borrow().stores[s].name.clone();
            Ok(utf16(&n))
        },
        Some(|vm, c| rename(vm, &c, false)),
    );
    attr(
        vm,
        proto,
        "keyPath",
        |vm, c| {
            let (h, s) = id_of(vm, &c.this, C::IDBObjectStore)?;
            let key = {
                let a = h.idb.borrow();
                a.conns[a.txs[a.stores[s].tx].conn].key.clone()
            };
            let r = store_ref(&h, s);
            let p = {
                let w = world();
                w.dbs.get(&key).and_then(|d| d.store(&r)).and_then(|s| s.key_path.clone())
            };
            let cached = h.idb.borrow().stores[s].key_path.clone();
            if !cached.is_undefined() {
                return Ok(cached);
            }
            let v = key::key_path_value(vm, &p);
            h.idb.borrow_mut().stores[s].key_path = v.clone();
            Ok(v)
        },
        None,
    );
    attr(
        vm,
        proto,
        "indexNames",
        |vm, c| {
            let (h, s) = id_of(vm, &c.this, C::IDBObjectStore)?;
            let key = {
                let a = h.idb.borrow();
                a.conns[a.txs[a.stores[s].tx].conn].key.clone()
            };
            // A deleted store's handle has an empty index set (§4.4 deleteObjectStore step 6).
            if h.idb.borrow().stores[s].deleted {
                return Ok(string_list(vm, &h, &[]));
            }
            let r = store_ref(&h, s);
            let names: Vec<Name> = {
                let w = world();
                w.dbs
                    .get(&key)
                    .and_then(|d| d.store(&r))
                    .map_or(Vec::new(), |s| s.indexes.keys().cloned().collect())
            };
            Ok(string_list(vm, &h, &names))
        },
        None,
    );
    attr(
        vm,
        proto,
        "transaction",
        |vm, c| {
            let (h, s) = id_of(vm, &c.this, C::IDBObjectStore)?;
            let a = h.idb.borrow();
            Ok(Value::Object(a.txs[a.stores[s].tx].obj))
        },
        None,
    );
    attr(
        vm,
        proto,
        "autoIncrement",
        |vm, c| {
            let (h, s) = id_of(vm, &c.this, C::IDBObjectStore)?;
            let key = {
                let a = h.idb.borrow();
                a.conns[a.txs[a.stores[s].tx].conn].key.clone()
            };
            let r = store_ref(&h, s);
            let w = world();
            Ok(Value::Bool(w.dbs.get(&key).and_then(|d| d.store(&r)).is_some_and(|s| s.auto_increment)))
        },
        None,
    );
    op(vm, proto, "put", 1, |vm, c| add_or_put(vm, &c, false));
    op(vm, proto, "add", 1, |vm, c| add_or_put(vm, &c, true));
    op(vm, proto, "delete", 1, |vm, c| {
        let s = src_active(vm, &c.this, false)?;
        writable(vm, &s)?;
        if c.args.is_empty() {
            return vm.type_error("a key or key range is needed");
        }
        let range = to_range(vm, &s.h, &c.arg(0), false)?;
        place(vm, &s.h, s.t, Value::Object(s.obj), OpKind::Delete { store: s.store, range }, None)
    });
    op(vm, proto, "clear", 0, |vm, c| {
        let s = src_active(vm, &c.this, false)?;
        writable(vm, &s)?;
        place(vm, &s.h, s.t, Value::Object(s.obj), OpKind::Clear { store: s.store }, None)
    });
    setup_reads(vm, proto, false);
    op(vm, proto, "index", 1, |vm, c| {
        if c.args.is_empty() {
            return vm.type_error("index needs a name");
        }
        let name = name_arg(vm, &c.arg(0))?;
        let s = src(vm, &c.this, false)?;
        if s.h.idb.borrow().txs[s.t].state == TxState::Finished {
            return throw(vm, "InvalidStateError", "the transaction has finished");
        }
        if !s.with_store(|st| st.is_some_and(|st| st.indexes.contains_key(&name))) {
            return throw(vm, "NotFoundError", "no index with that name");
        }
        let i = index_handle(vm, &s.h, s.store, &name, Some(name.clone()));
        let o = s.h.idb.borrow().indexes[i].obj;
        Ok(Value::Object(o))
    });
    op(vm, proto, "createIndex", 2, create_index);
    op(vm, proto, "deleteIndex", 1, |vm, c| {
        if c.args.is_empty() {
            return vm.type_error("deleteIndex needs a name");
        }
        let name = name_arg(vm, &c.arg(0))?;
        let h = host(vm)?;
        let (_, store) = id_of(vm, &c.this, C::IDBObjectStore)?;
        let t = h.idb.borrow().stores[store].tx;
        if h.idb.borrow().txs[t].mode != Mode::VersionChange {
            return throw(vm, "InvalidStateError", "deleteIndex needs an upgrade transaction");
        }
        let s = src(vm, &c.this, false)?;
        active(vm, &h, t)?;
        let key = s.key();
        let store_name = s.store_name();
        let removed = world()
            .dbs
            .get_mut(&key)
            .and_then(|d| d.stores.get_mut(&store_name))
            .and_then(|st| st.indexes.remove(&name))
            .is_some();
        if !removed {
            return throw(vm, "NotFoundError", "no index with that name");
        }
        let mut a = h.idb.borrow_mut();
        let live: Vec<usize> =
            a.stores[store].indexes.iter().filter(|(n, _)| *n == name).map(|(_, i)| *i).collect();
        for i in live {
            a.indexes[i].deleted = true;
        }
        Ok(Value::Undefined)
    });
}

/// The index handle for `name` of store handle `s` (made on first use).
fn index_handle(vm: &mut Vm, h: &Host, s: usize, name: &Name, original: Option<Name>) -> usize {
    {
        let a = h.idb.borrow();
        if let Some(&(_, i)) = a.stores[s].indexes.iter().find(|(n, i)| n == name && !a.indexes[*i].deleted) {
            return i;
        }
    }
    let i = h.idb.borrow().indexes.len();
    let obj = new_obj(vm, h, C::IDBIndex, i);
    let mut a = h.idb.borrow_mut();
    a.indexes.push(IndexH {
        obj,
        store: s,
        name: name.clone(),
        original,
        deleted: false,
        key_path: Value::Undefined,
    });
    a.stores[s].indexes.push((name.clone(), i));
    i
}

/// `createIndex(name, keyPath, options)` (§4.5).
fn create_index(vm: &mut Vm, c: NativeCall) -> R {
    let (_, store) = this_of(vm, &c.this, C::IDBObjectStore)?;
    if c.args.len() < 2 {
        return vm.type_error("createIndex needs a name and a key path");
    }
    let name = name_arg(vm, &c.arg(0))?;
    let path_v = c.arg(1);
    let options = c.arg(2);
    let unique = {
        let v = dict_get(vm, &options, "unique")?;
        vm.to_boolean(&v)
    };
    let multi = {
        let v = dict_get(vm, &options, "multiEntry")?;
        vm.to_boolean(&v)
    };
    let h = host(vm)?;
    let t = h.idb.borrow().stores[store as usize].tx;
    if h.idb.borrow().txs[t].mode != Mode::VersionChange {
        return throw(vm, "InvalidStateError", "createIndex needs an upgrade transaction");
    }
    let s = src(vm, &c.this, false)?;
    active(vm, &h, t)?;
    if s.with_store(|st| st.is_some_and(|st| st.indexes.contains_key(&name))) {
        return throw(vm, "ConstraintError", "an index with that name exists");
    }
    let Some(path) = key::to_key_path(vm, &path_v)? else {
        return throw(vm, "SyntaxError", "the key path is not valid");
    };
    if multi && matches!(path, KeyPath::Array(_)) {
        return throw(vm, "InvalidAccessError", "a multiEntry index can't have an array key path");
    }
    let key = s.key();
    let store_name = s.store_name();
    if let Some(st) = world().dbs.get_mut(&key).and_then(|d| d.stores.get_mut(&store_name)) {
        st.indexes.insert(
            name.clone(),
            world::Index {
                key_path: path,
                unique,
                multi_entry: multi,
                records: Default::default(),
                pending: true,
            },
        );
    }
    let i = index_handle(vm, &h, store as usize, &name, None);
    let o = h.idb.borrow().indexes[i].obj;
    place(vm, &h, t, Value::Undefined, OpKind::Populate { store: store as usize, index: i }, None)?;
    Ok(Value::Object(o))
}

pub fn setup_index(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "name",
        |vm, c| {
            let (h, i) = id_of(vm, &c.this, C::IDBIndex)?;
            let n = h.idb.borrow().indexes[i].name.clone();
            Ok(utf16(&n))
        },
        Some(|vm, c| rename(vm, &c, true)),
    );
    attr(
        vm,
        proto,
        "objectStore",
        |vm, c| {
            let (h, i) = id_of(vm, &c.this, C::IDBIndex)?;
            let a = h.idb.borrow();
            Ok(Value::Object(a.stores[a.indexes[i].store].obj))
        },
        None,
    );
    fn index_info<T>(vm: &mut Vm, c: &NativeCall, f: impl FnOnce(&world::Index) -> T) -> JsResult<Option<T>> {
        let (h, i) = id_of(vm, &c.this, C::IDBIndex)?;
        let (key, store, name) = {
            let a = h.idb.borrow();
            let s = a.indexes[i].store;
            (
                a.conns[a.txs[a.stores[s].tx].conn].key.clone(),
                a.stores[s].name.clone(),
                a.indexes[i].name.clone(),
            )
        };
        let w = world();
        Ok(w.dbs.get(&key).and_then(|d| d.stores.get(&store)).and_then(|s| s.indexes.get(&name)).map(f))
    }
    attr(
        vm,
        proto,
        "keyPath",
        |vm, c| {
            let (h, i) = id_of(vm, &c.this, C::IDBIndex)?;
            let cached = h.idb.borrow().indexes[i].key_path.clone();
            if !cached.is_undefined() {
                return Ok(cached);
            }
            let p = index_info(vm, &c, |i| i.key_path.clone())?;
            let v = key::key_path_value(vm, &p);
            h.idb.borrow_mut().indexes[i].key_path = v.clone();
            Ok(v)
        },
        None,
    );
    attr(
        vm,
        proto,
        "multiEntry",
        |vm, c| Ok(Value::Bool(index_info(vm, &c, |i| i.multi_entry)?.unwrap_or(false))),
        None,
    );
    attr(
        vm,
        proto,
        "unique",
        |vm, c| Ok(Value::Bool(index_info(vm, &c, |i| i.unique)?.unwrap_or(false))),
        None,
    );
    setup_reads(vm, proto, true);
}

// ---- IDBCursor ----

fn cursor_of(vm: &mut Vm, this: &Value) -> JsResult<(Rc<Host>, usize)> {
    id_of(vm, this, C::IDBCursor)
}

/// The cursor's source deleted, or its transaction inactive (shared checks).
fn cursor_checks(vm: &mut Vm, h: &Host, c: usize, write: bool) -> JsResult<()> {
    let (t, deleted) = {
        let a = h.idb.borrow();
        let cur = &a.cursors[c];
        (cur.tx, a.stores[cur.store].deleted || cur.index.is_some_and(|i| a.indexes[i].deleted))
    };
    active(vm, h, t)?;
    if write && h.idb.borrow().txs[t].mode == Mode::ReadOnly {
        return throw(vm, "ReadOnlyError", "the transaction is read-only");
    }
    if deleted {
        return throw(vm, "InvalidStateError", "the cursor's source has been deleted");
    }
    Ok(())
}

fn got_value(vm: &mut Vm, h: &Host, c: usize) -> JsResult<()> {
    if !h.idb.borrow().cursors[c].got_value {
        return throw(vm, "InvalidStateError", "the cursor is iterating or past its end");
    }
    Ok(())
}

/// Re-run the cursor's request with an iterate operation.
fn iterate_again(vm: &mut Vm, h: &Host, c: usize, key: Option<Key>, primary: Option<Key>, count: u32) -> R {
    let (t, r, source) = {
        let mut a = h.idb.borrow_mut();
        let cur = &mut a.cursors[c];
        cur.got_value = false;
        let (t, r) = (cur.tx, cur.request);
        (t, r, a.reqs[r].source.clone())
    };
    {
        let mut a = h.idb.borrow_mut();
        a.reqs[r].result = Value::Undefined;
    }
    place(vm, h, t, source, OpKind::Iterate { cursor: c, key, primary, count }, Some(r))?;
    Ok(Value::Undefined)
}

pub fn setup_cursor(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "source",
        |vm, c| {
            let (h, i) = cursor_of(vm, &c.this)?;
            let a = h.idb.borrow();
            let cur = &a.cursors[i];
            Ok(Value::Object(match cur.index {
                Some(x) => a.indexes[x].obj,
                None => a.stores[cur.store].obj,
            }))
        },
        None,
    );
    attr(
        vm,
        proto,
        "direction",
        |vm, c| {
            let (h, i) = cursor_of(vm, &c.this)?;
            let d = h.idb.borrow().cursors[i].dir;
            Ok(js(d.name()))
        },
        None,
    );
    fn cached_key(vm: &mut Vm, c: &NativeCall, slot: usize) -> R {
        let (h, i) = cursor_of(vm, &c.this)?;
        let (cached, k) = {
            let a = h.idb.borrow();
            let cur = &a.cursors[i];
            (cur.cache[slot].clone(), if slot == 0 { cur.key.clone() } else { cur.primary.clone() })
        };
        if !cached.is_undefined() {
            return Ok(cached);
        }
        let Some(k) = k else { return Ok(Value::Undefined) };
        let v = key::key_to_value(vm, &k);
        h.idb.borrow_mut().cursors[i].cache[slot] = v.clone();
        Ok(v)
    }
    attr(vm, proto, "key", |vm, c| cached_key(vm, &c, 0), None);
    attr(vm, proto, "primaryKey", |vm, c| cached_key(vm, &c, 1), None);
    attr(
        vm,
        proto,
        "request",
        |vm, c| {
            let (h, i) = cursor_of(vm, &c.this)?;
            let a = h.idb.borrow();
            Ok(Value::Object(a.reqs[a.cursors[i].request].obj))
        },
        None,
    );
    op(vm, proto, "advance", 1, |vm, c| {
        let (h, i) = cursor_of(vm, &c.this)?;
        if c.args.is_empty() {
            return vm.type_error("advance needs a count");
        }
        let n = enforce_u32(vm, &c.arg(0))?;
        if n == 0 {
            return vm.type_error("the count must not be 0");
        }
        cursor_checks(vm, &h, i, false)?;
        got_value(vm, &h, i)?;
        iterate_again(vm, &h, i, None, None, n)
    });
    op(vm, proto, "continue", 0, |vm, c| {
        let (h, i) = cursor_of(vm, &c.this)?;
        cursor_checks(vm, &h, i, false)?;
        got_value(vm, &h, i)?;
        let key = if c.arg(0).is_undefined() {
            None
        } else {
            let k = key::to_key_or_throw(vm, &c.arg(0))?;
            let (dir, pos) = {
                let a = h.idb.borrow();
                (a.cursors[i].dir, a.cursors[i].position.clone())
            };
            let bad = pos.is_some_and(|p| match dir {
                Dir::Next | Dir::NextUnique => k <= p,
                Dir::Prev | Dir::PrevUnique => k >= p,
            });
            if bad {
                return throw(vm, "DataError", "the key is not ahead of the cursor");
            }
            Some(k)
        };
        iterate_again(vm, &h, i, key, None, 1)
    });
    op(vm, proto, "continuePrimaryKey", 2, |vm, c| {
        let (h, i) = cursor_of(vm, &c.this)?;
        if c.args.len() < 2 {
            return vm.type_error("continuePrimaryKey needs a key and a primary key");
        }
        cursor_checks(vm, &h, i, false)?;
        let (is_index, dir) = {
            let a = h.idb.borrow();
            (a.cursors[i].index.is_some(), a.cursors[i].dir)
        };
        if !is_index {
            return throw(vm, "InvalidAccessError", "the cursor's source is not an index");
        }
        if !matches!(dir, Dir::Next | Dir::Prev) {
            return throw(vm, "InvalidAccessError", "the cursor's direction is unique");
        }
        got_value(vm, &h, i)?;
        let k = key::to_key_or_throw(vm, &c.arg(0))?;
        let p = key::to_key_or_throw(vm, &c.arg(1))?;
        let (pos, spos) = {
            let a = h.idb.borrow();
            (a.cursors[i].position.clone(), a.cursors[i].store_position.clone())
        };
        if let (Some(pos), Some(spos)) = (pos, spos) {
            let bad = match dir {
                Dir::Next => k < pos || (k == pos && p <= spos),
                _ => k > pos || (k == pos && p >= spos),
            };
            if bad {
                return throw(vm, "DataError", "the key is not ahead of the cursor");
            }
        }
        iterate_again(vm, &h, i, Some(k), Some(p), 1)
    });
    op(vm, proto, "update", 1, |vm, c| {
        let (h, i) = cursor_of(vm, &c.this)?;
        if c.args.is_empty() {
            return vm.type_error("update needs a value");
        }
        cursor_checks(vm, &h, i, true)?;
        got_value(vm, &h, i)?;
        let (t, store, primary, key_only, obj) = {
            let a = h.idb.borrow();
            let cur = &a.cursors[i];
            (cur.tx, cur.store, cur.primary.clone(), cur.key_only, cur.obj)
        };
        if key_only {
            return throw(vm, "InvalidStateError", "a key cursor has no value");
        }
        h_state(&h, t, TxState::Inactive);
        let cloned = clone_value(vm, &c.arg(0));
        h_state(&h, t, TxState::Active);
        let ser = cloned?;
        let key = tx_key(&h, t);
        let store_name = h.idb.borrow().stores[store].name.clone();
        let path = {
            let w = world();
            w.dbs.get(&key).and_then(|d| d.stores.get(&store_name)).and_then(|s| s.key_path.clone())
        };
        if let Some(p) = &path {
            let copy = deserialize(vm, &ser)?;
            let same = match key::extract_key(vm, &copy, p, false)? {
                Some(Some(k)) => k.first() == primary.as_ref(),
                _ => false,
            };
            if !same {
                return throw(vm, "DataError", "the value's key differs from the cursor's primary key");
            }
        }
        place(
            vm,
            &h,
            t,
            Value::Object(obj),
            OpKind::Put { store, value: ser, key: primary, no_overwrite: false, inject: false },
            None,
        )
    });
    op(vm, proto, "delete", 0, |vm, c| {
        let (h, i) = cursor_of(vm, &c.this)?;
        cursor_checks(vm, &h, i, true)?;
        got_value(vm, &h, i)?;
        let (t, store, primary, key_only, obj) = {
            let a = h.idb.borrow();
            let cur = &a.cursors[i];
            (cur.tx, cur.store, cur.primary.clone(), cur.key_only, cur.obj)
        };
        if key_only {
            return throw(vm, "InvalidStateError", "a key cursor has no value");
        }
        let Some(p) = primary else { return throw(vm, "InvalidStateError", "the cursor has no record") };
        place(vm, &h, t, Value::Object(obj), OpKind::Delete { store, range: Range::only(p) }, None)
    });
}

pub fn setup_cursor_with_value(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "value",
        |vm, c| {
            let (h, i) = id_of(vm, &c.this, C::IDBCursorWithValue)?;
            let (cached, v) = {
                let a = h.idb.borrow();
                (a.cursors[i].cache[2].clone(), a.cursors[i].value.clone())
            };
            if !cached.is_undefined() {
                return Ok(cached);
            }
            let Some(v) = v else { return Ok(Value::Undefined) };
            let v = deserialize(vm, &v)?;
            h.idb.borrow_mut().cursors[i].cache[2] = v.clone();
            Ok(v)
        },
        None,
    );
}
