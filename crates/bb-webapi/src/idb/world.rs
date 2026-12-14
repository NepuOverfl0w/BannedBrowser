//! The process-wide Indexed Database state: databases by storage key and name (IndexedDB
//! 3.0 §2.1), their object stores (§2.5) and indexes (§2.6) with their records, open
//! connections (§2.2), and the transactions they schedule (§2.7.2). Every agent (window,
//! worker) of the process reaches it through [`world`], so connections in different
//! threads see one database. It lives in memory for the life of the process.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};

use bb_js::vm::clone::Ser;

use super::key::{Key, KeyPath, Range};

/// A name (of a database, object store or index), as UTF-16 code units: names compare and
/// sort by code unit (DOMStringList order).
pub type Name = Vec<u16>;

#[derive(Clone)]
pub struct Index {
    pub key_path: KeyPath,
    pub unique: bool,
    pub multi_entry: bool,
    /// (index key, primary key) pairs, in index order.
    pub records: BTreeSet<(Key, Key)>,
    /// Created, and not yet populated by its queued step (requests placed before ignore it).
    pub pending: bool,
}

#[derive(Clone)]
pub struct Store {
    pub key_path: Option<KeyPath>,
    pub auto_increment: bool,
    /// The key generator's current number (§2.11).
    pub generator: f64,
    pub records: BTreeMap<Key, Ser>,
    pub indexes: BTreeMap<Name, Index>,
}

impl Store {
    pub fn new(key_path: Option<KeyPath>, auto_increment: bool) -> Store {
        Store { key_path, auto_increment, generator: 1.0, records: BTreeMap::new(), indexes: BTreeMap::new() }
    }

    /// The keys of the records in `range`, in order.
    pub fn keys_in<'a>(&'a self, range: &'a Range) -> impl DoubleEndedIterator<Item = &'a Key> + 'a {
        self.records.keys().filter(move |k| range.contains(k))
    }

    /// Delete the records in `range` and their index records.
    pub fn delete_range(&mut self, range: &Range) {
        let doomed: Vec<Key> = self.keys_in(range).cloned().collect();
        for k in doomed {
            self.records.remove(&k);
            for index in self.indexes.values_mut() {
                index.records.retain(|(_, p)| *p != k);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    ReadOnly,
    ReadWrite,
    VersionChange,
}

pub struct Conn {
    pub id: u64,
    pub agent: u64,
    pub closed: bool,
    /// The versionchange event for the current open or delete request reached it.
    pub notified: bool,
}

pub struct Tx {
    pub id: u64,
    pub conn: u64,
    pub scope: Vec<Name>,
    pub mode: Mode,
    pub started: bool,
    /// What the stores in scope (all, for an upgrade) looked like when it started, and the
    /// database's version: an abort puts them back.
    pub snapshot: Option<(u64, BTreeMap<Name, Store>)>,
}

pub struct Db {
    pub version: u64,
    pub stores: BTreeMap<Name, Store>,
    pub connections: Vec<Conn>,
    /// Unfinished transactions, in the order they were created.
    pub transactions: Vec<Tx>,
    /// Object stores deleted by the running upgrade, by the deleting handle's id: requests
    /// placed before the deletion still run against them.
    pub dropped: Vec<(u64, Store)>,
}

/// An object store as a request sees it: the live one by name, or a dropped one.
pub struct StoreRef {
    pub name: Name,
    pub dropped: Option<u64>,
}

impl Db {
    pub fn store(&self, r: &StoreRef) -> Option<&Store> {
        match r.dropped {
            Some(id) => self.dropped.iter().find(|(i, _)| *i == id).map(|(_, s)| s),
            None => self.stores.get(&r.name),
        }
    }
    pub fn store_mut(&mut self, r: &StoreRef) -> Option<&mut Store> {
        match r.dropped {
            Some(id) => self.dropped.iter_mut().find(|(i, _)| *i == id).map(|(_, s)| s),
            None => self.stores.get_mut(&r.name),
        }
    }
}

/// A message to an agent.
pub enum Msg {
    /// Fire a versionchange event at connection `conn` (§5.1 step 10.3, §5.3 step 6).
    VersionChange { conn: u64, old: u64, new: Option<u64> },
}

pub struct AgentLink {
    pub tx: Sender<Msg>,
    pub wake: Option<crate::worker::Waker>,
}

#[derive(Default)]
pub struct World {
    pub dbs: HashMap<(String, Name), Db>,
    /// Each database's connection queue (§2.2): open and delete requests by id, in order.
    pub queues: HashMap<(String, Name), VecDeque<u64>>,
    pub agents: HashMap<u64, AgentLink>,
    next_id: u64,
}

static WORLD: Mutex<Option<World>> = Mutex::new(None);

/// The process-wide state, locked.
pub struct Locked(MutexGuard<'static, Option<World>>);

impl std::ops::Deref for Locked {
    type Target = World;
    fn deref(&self) -> &World {
        self.0.as_ref().expect("initialized in world()")
    }
}

impl std::ops::DerefMut for Locked {
    fn deref_mut(&mut self) -> &mut World {
        self.0.as_mut().expect("initialized in world()")
    }
}

pub fn world() -> Locked {
    let mut g = WORLD.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = Some(World::default());
    }
    Locked(g)
}

impl World {
    pub fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Wake every agent: something they may be waiting on changed.
    pub fn wake_all(&self) {
        for a in self.agents.values() {
            if let Some(w) = &a.wake {
                w();
            }
        }
    }

    pub fn send(&self, agent: u64, msg: Msg) {
        if let Some(a) = self.agents.get(&agent) {
            let _ = a.tx.send(msg);
            if let Some(w) = &a.wake {
                w();
            }
        }
    }

    pub fn tx_mut(&mut self, key: &(String, Name), id: u64) -> Option<&mut Tx> {
        self.dbs.get_mut(key)?.transactions.iter_mut().find(|t| t.id == id)
    }

    /// §2.7.2: whether transaction `id` may start now.
    pub fn can_start(&self, key: &(String, Name), id: u64) -> bool {
        let Some(db) = self.dbs.get(key) else { return false };
        let Some(pos) = db.transactions.iter().position(|t| t.id == id) else { return false };
        let me = &db.transactions[pos];
        if me.mode == Mode::VersionChange {
            return true;
        }
        db.transactions[..pos].iter().all(|t| {
            let overlap = t.scope.iter().any(|s| me.scope.contains(s));
            let conflicting = me.mode == Mode::ReadWrite || t.mode != Mode::ReadOnly;
            !(overlap && conflicting)
        })
    }

    /// Start transaction `id`: snapshot what it may change.
    pub fn start(&mut self, key: &(String, Name), id: u64) {
        let Some(db) = self.dbs.get_mut(key) else { return };
        let version = db.version;
        let Some(t) = db.transactions.iter().position(|t| t.id == id) else { return };
        let snapshot = match db.transactions[t].mode {
            Mode::ReadOnly => None,
            Mode::ReadWrite => Some(
                db.transactions[t]
                    .scope
                    .iter()
                    .filter_map(|n| db.stores.get(n).map(|s| (n.clone(), s.clone())))
                    .collect(),
            ),
            Mode::VersionChange => Some(db.stores.clone()),
        };
        let tx = &mut db.transactions[t];
        tx.started = true;
        tx.snapshot = snapshot.map(|s| (version, s));
    }

    /// Finish transaction `id`; when `abort`, put back what it changed. Returns the version
    /// the database had before an aborted upgrade.
    pub fn finish(&mut self, key: &(String, Name), id: u64, abort: bool) -> Option<u64> {
        let db = self.dbs.get_mut(key)?;
        let pos = db.transactions.iter().position(|t| t.id == id)?;
        let tx = db.transactions.remove(pos);
        if tx.mode == Mode::VersionChange {
            db.dropped.clear();
        }
        let mut old_version = None;
        if abort {
            if let Some((version, stores)) = tx.snapshot {
                match tx.mode {
                    Mode::VersionChange => {
                        db.stores = stores;
                        old_version = Some(version);
                        db.version = version;
                    }
                    _ => {
                        for (n, s) in stores {
                            db.stores.insert(n, s);
                        }
                    }
                }
            }
        }
        self.wake_all();
        old_version
    }

    /// Close connection `id` (§2.2 "close a database connection", once its transactions
    /// finished).
    pub fn close(&mut self, key: &(String, Name), id: u64) {
        if let Some(db) = self.dbs.get_mut(key) {
            if let Some(c) = db.connections.iter_mut().find(|c| c.id == id) {
                c.closed = true;
            }
            db.connections.retain(|c| !c.closed);
        }
        self.wake_all();
    }

    /// An agent went away: its connections close and its transactions abort.
    pub fn drop_agent(&mut self, agent: u64) {
        self.agents.remove(&agent);
        let keys: Vec<(String, Name)> = self.dbs.keys().cloned().collect();
        for key in keys {
            let conns: Vec<u64> =
                self.dbs[&key].connections.iter().filter(|c| c.agent == agent).map(|c| c.id).collect();
            let txs: Vec<u64> = self.dbs[&key]
                .transactions
                .iter()
                .filter(|t| conns.contains(&t.conn))
                .map(|t| t.id)
                .collect();
            for t in txs {
                self.finish(&key, t, true);
            }
            for c in conns {
                self.close(&key, c);
            }
        }
        for q in self.queues.values_mut() {
            q.retain(|id| id >> 40 != agent);
        }
        self.wake_all();
    }
}
