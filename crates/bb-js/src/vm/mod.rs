//! The interpreter: a bytecode stack machine over a garbage-collected heap.
//!
//! * `value`: language values and number/string conversions.
//! * `heap`: objects, properties, environment records, mark-sweep GC.
//! * `code`, `compiler`: bytecode and the AST → bytecode compiler.
//! * `object`: the essential internal methods (§10.1) incl. array and string exotics.
//! * `ops`: type conversions and operators (§7, §13).
//! * `env`: identifier resolution over environment records (§9.1).
//! * `realm` and `builtins`: the intrinsics and the global object (§9.3, §19–§28).
//!
//! The collector runs only between instructions of the outermost execution (no Rust frame
//! then holds a heap reference that isn't on a VM stack); nested runs (getters, natives
//! calling back) defer it.

mod async_gen;
mod atomics;
pub mod bigint;
pub mod builtins;
mod class;
pub mod clone;
pub mod code;
pub mod compiler;
mod dispose;
mod env;
pub mod fx;
mod generator;
pub mod heap;
pub mod host;
pub mod jsstring;
pub mod module;
pub mod normalize;
pub mod object;
pub mod ops;
pub mod promise;
mod proxy;
pub mod realm;
pub mod regex;
mod shadow;
pub mod typed;
pub mod tz;
pub mod value;

use crate::vm::fx::HashMap;
use code::{Code, FuncTemplate, Op};
use compiler::{Compiler, Unit};
use heap::*;
use realm::Realm;
use std::rc::Rc;
pub use value::{js_str, to_rust, JsString, PropKey, Value};

pub type JsResult<T> = Result<T, Value>;

/// A try handler: where to continue and what to restore.
#[derive(Clone)]
pub struct Handler {
    pc: u32,
    stack: usize,
    env: EnvRef,
    refs: usize,
}

/// An activation: a function body, script or eval code being run.
pub struct Frame {
    pub code: Rc<Code>,
    pub pc: usize,
    pub stack: Vec<Value>,
    pub env: EnvRef,
    pub var_env: EnvRef,
    handlers: Vec<Handler>,
    pub callee: Option<ObjRef>,
    pub args: Vec<Value>,
    ret: Value,
    completion: Value,
    /// The function environment (for `this` of derived constructors at return).
    fenv: Option<EnvRef>,
    /// [[Construct]]: the allocated `this` (base constructors) or `None` (derived).
    construct: Option<Option<Value>>,
    /// The generator (or async function state) this frame belongs to.
    pub generator: Option<ObjRef>,
    /// How the frame was resumed after its last `yield`.
    pub resume: Resume,
    /// Evaluating parameter initializers.
    pub in_params: bool,
    /// The realm the frame's code runs in.
    pub realm: u32,
    /// Resolved identifier references (`Op::ResolveVar`); `None` is unresolvable.
    pub refs: Vec<Option<EnvRef>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Resume {
    #[default]
    Next,
    Throw,
    Return,
}

impl Frame {
    pub fn trace(&self, os: &mut Vec<ObjRef>, es: &mut Vec<EnvRef>) {
        let push = |v: &Value, os: &mut Vec<ObjRef>| {
            if let Value::Object(o) = v {
                os.push(*o)
            }
        };
        self.stack.iter().for_each(|v| push(v, os));
        self.args.iter().for_each(|v| push(v, os));
        es.extend(self.refs.iter().flatten());
        push(&self.ret, os);
        push(&self.completion, os);
        if let Some(Some(v)) = &self.construct {
            push(v, os);
        }
        es.push(self.env);
        es.push(self.var_env);
        es.extend(self.fenv);
        es.extend(self.handlers.iter().map(|h| h.env));
        os.extend(self.callee);
        os.extend(self.generator);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrorKind {
    Error,
    Type,
    Range,
    Reference,
    Syntax,
    Eval,
    Uri,
}

/// Limits that keep hostile scripts from exhausting the host.
const MAX_FRAMES: usize = 4000;
const MAX_NESTED_RUNS: usize = 200;
const GC_EVERY: usize = 200_000;

/// What the host is asked to allow to compile (HostEnsureCanCompileStrings).
pub struct Compiling<'a> {
    /// The whole source text.
    pub source: &'a JsString,
    /// By the Function constructor or one of its kin, not `eval`.
    pub function: bool,
    /// The arguments it was made of, and as strings: the parameters and then the body.
    pub args: &'a [(&'a Value, &'a JsString)],
}

pub struct Vm {
    pub heap: Heap,
    pub realm: Realm,
    frames: Vec<Frame>,
    nested: usize,
    /// Symbol.for registry (§20.4.2.2).
    pub registry: HashMap<Vec<u16>, value::Sym>,
    templates: HashMap<(usize, u32), ObjRef>,
    /// The last suspension was `yield*` passing an inner result object through as-is.
    pub(crate) yield_raw: bool,
    /// Property keys of binding names, by the name's allocation (kept alive here).
    name_keys: HashMap<usize, (Rc<str>, PropKey)>,
    /// The job queue (§9.5): run by `run_jobs`.
    pub(crate) jobs: std::collections::VecDeque<Job>,
    /// HostPromiseRejectionTracker (ECMA-262 §27.2.1.9) calls, when the host turned tracking
    /// on: (promise, true) for "reject" of a promise without handlers, (promise, false) for
    /// "handle" of a rejected one that had none. The host takes them (they are GC roots).
    pub promise_rejections: Option<Vec<(ObjRef, bool)>>,
    /// The modules loaded in all realms (§16.2.1.5); each realm's `module_map` finds its own.
    pub(crate) modules: Vec<module::ModuleRecord>,
    /// Host hook (HostLoadImportedModule): (specifier, referrer key) → (module key, source).
    #[allow(clippy::type_complexity)]
    /// HostLoadImportedModule: (vm, specifier, referrer URL) → (module key, source bytes). The
    /// hook is taken out while it runs.
    pub loader: Option<Box<dyn FnMut(&mut Vm, &str, Option<&str>) -> Result<(String, Vec<u8>), String>>>,
    /// Why preparing a module graph failed: the loader couldn't fetch one of its modules (a
    /// host reports that differently from a module that doesn't parse or resolve).
    pub module_fetch_failed: bool,
    /// The type of the module the loader is asked for: an import attribute's (`json`), or ""
    /// for a JavaScript module.
    pub module_request_type: String,
    #[allow(clippy::type_complexity)]
    /// The host's module specifier resolution (vm, specifier, referrer URL) → URL, for
    /// `import()` and `import.meta.resolve`. Without one, `import.meta` has no `resolve`.
    pub resolver: Option<Box<dyn FnMut(&mut Vm, &str, Option<&str>) -> Result<String, String>>>,
    /// Pending module evaluations waiting on async modules.
    /// [[ModuleAsyncEvaluationCount]] (§16.2.1.6.3 IncrementModuleAsyncEvaluationCount).
    pub(crate) module_async_count: u64,
    /// Emptied operand stacks of returned frames, for the next calls.
    stack_pool: Vec<Vec<Value>>,
    /// The time zone (a primary tz database identifier or "UTC") for Date's local time and
    /// Temporal.Now: the system's, unless the host calls `set_time_zone`.
    time_zone: String,
    /// Its database entry, cached for Date's LocalTime and UTC.
    local_zone: Option<Option<&'static tz::Zone>>,
    /// Values hosts keep alive across calls.
    pub roots: Vec<Value>,
    /// Nesting levels entered through GC-safe natives (two per native).
    safe_levels: usize,
    /// The host's state for its natives (`host.rs`).
    pub host: Option<Rc<dyn std::any::Any>>,
    /// Reports errors no script caught (jobs' errors; HTML §8.1.4.6 "report an exception").
    pub host_report: Option<fn(&mut Vm, Value)>,
    /// HostEnsureCanCompileStrings (§19.2.1.2): whether the current realm may not compile what
    /// it is asked to.
    pub host_refuses_code: Option<fn(&mut Vm, &Compiling) -> bool>,
    /// HostGetCodeForEval (the "dynamic code brand checks" proposal): the source text that an
    /// object given to `eval` stands for, if it is one of the host's that do.
    pub host_code_for_eval: Option<fn(&Vm, &Value) -> Option<JsString>>,
    /// The host's legacy platform object hooks.
    pub host_exotic: Option<Rc<dyn host::HostExotic>>,
    /// Whether a platform object of class `class` made in realm `realm` is the current
    /// realm's too (its host state is shared, e.g. a node of a document of another frame of
    /// the page); `host_data` then sees it from here.
    pub host_shares: Option<fn(&Vm, u32, u32) -> bool>,
    /// Told when the collector frees a detached realm (no object of it was reachable), so
    /// the host can forget what it kept for it.
    #[allow(clippy::type_complexity)]
    pub host_realm_freed: Option<Box<dyn Fn(u32)>>,
    /// Objects the host keeps (e.g. its wrapper cache), reported at each collection.
    #[allow(clippy::type_complexity)]
    pub host_trace: Option<Box<dyn Fn(&mut Vec<ObjRef>)>>,
    /// The object a host's WindowProxy for navigable `id` forwards to now, for code of the
    /// current realm (None: the navigable is gone; the proxy keeps its last target).
    pub window_proxy_target: Option<fn(&mut Vm, u64) -> Option<ObjRef>>,
    /// Serializes a platform object for structured clone (None: not serializable).
    #[allow(clippy::type_complexity)]
    pub host_serialize: Option<fn(&mut Vm, ObjRef) -> Option<JsResult<clone::HostSerialization>>>,
    /// Recreates a serialized platform object.
    pub host_deserialize: Option<fn(&mut Vm, &clone::HostSer) -> JsResult<Value>>,
    /// Restore a platform object's managed child fields after registering its
    /// newly allocated identity in structured clone's memory map.
    pub host_deserialize_fields: Option<fn(&mut Vm, ObjRef, Vec<Value>) -> JsResult<()>>,
    /// Trace host-managed references only when a detached realm is reached
    /// through the live object graph, rather than rooting detached hosts forever.
    pub host_trace_realm: Option<fn(&dyn std::any::Any, &mut Vec<ObjRef>)>,
    /// Makes the DataCloneError structured clone throws.
    pub host_clone_error: Option<fn(&mut Vm, &str) -> Value>,
    /// Whether a platform object is transferable (a MessagePort that isn't detached).
    pub host_transferable: Option<fn(&mut Vm, ObjRef) -> bool>,
    /// Whether an ordinary object is one of the host's platform objects implemented in
    /// script (which can't be serialized, only transferred: HTML §2.7.3 step 26).
    pub host_platform_object: Option<fn(&mut Vm, ObjRef) -> bool>,
    /// Detaches a transferable platform object into something another agent can receive.
    #[allow(clippy::type_complexity)]
    pub host_transfer: Option<fn(&mut Vm, ObjRef) -> JsResult<Box<dyn std::any::Any + Send>>>,
    /// Recreates a transferred platform object here.
    #[allow(clippy::type_complexity)]
    pub host_receive: Option<fn(&mut Vm, Box<dyn std::any::Any + Send>) -> JsResult<Value>>,
    /// Queue a task that calls a function (no arguments): what a host does when a fetch
    /// finishes. Dynamic `import()` loads its module in one; without the hook, in a job.
    pub host_enqueue_task: Option<fn(&mut Vm, Value)>,
    /// The transferred platform objects of the deserialization in progress.
    host_revived: Vec<Value>,
    /// Pending Atomics.waitAsync promises of this agent.
    async_waits: Vec<atomics::AsyncWait>,
    /// [[CanBlock]]: whether Atomics.wait may suspend this agent (hosts like a browser's
    /// main thread say no).
    pub can_block: bool,
    /// Every realm by id; the current one is moved out into `realm` (its slot is `None`).
    realms: Vec<Option<Realm>>,
    /// The id of the current realm.
    pub cur_realm: u32,
    /// Realms the host dropped (`drop_realm`): their code no longer runs.
    dropped: Vec<u32>,
    /// Realms to drop at the next collection where no frame uses them.
    doomed: Vec<u32>,
    /// Detached documents stop participating in their event loop, but their
    /// callable objects keep their realm/host alive until no live graph reaches it.
    detached: Vec<u32>,
    /// The realm of the code that called the running native (the host's approximation of
    /// HTML's incumbent settings object).
    pub caller_realm: u32,
    /// Text written by `print` (test harnesses).
    pub output: Vec<String>,
    /// Instructions left before the script is terminated (`None`: unlimited).
    pub fuel: Option<u64>,
    /// Set from another thread to stop the running script (a worker's terminate()); checked
    /// every few thousand instructions.
    pub interrupt: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The current time for `Date`, in milliseconds since the epoch (`None`: the system
    /// clock). A host sets it so `Date` keeps to its own clock (ECMA-262 §21.4.2.1 leaves
    /// "the current time" to the host).
    pub clock: Option<std::rc::Rc<dyn Fn() -> f64>>,
    ticks: u32,
    /// Set when execution was terminated (out of fuel): no handler runs, every run unwinds.
    pub terminated: bool,
}

impl Default for Vm {
    fn default() -> Self {
        Vm::new()
    }
}

impl Vm {
    pub fn new() -> Vm {
        let mut heap = Heap::default();
        let realm = Realm::placeholder(&mut heap);
        let mut vm = Vm {
            heap,
            realm,
            frames: Vec::new(),
            nested: 0,
            registry: HashMap::default(),
            templates: HashMap::default(),
            roots: Vec::new(),
            safe_levels: 0,
            host: None,
            host_exotic: None,
            host_shares: None,
            host_realm_freed: None,
            host_report: None,
            host_refuses_code: None,
            host_code_for_eval: None,
            host_trace: None,
            window_proxy_target: None,
            host_serialize: None,
            host_deserialize: None,
            host_deserialize_fields: None,
            host_trace_realm: None,
            host_clone_error: None,
            host_transferable: None,
            host_platform_object: None,
            host_transfer: None,
            host_receive: None,
            host_enqueue_task: None,
            host_revived: Vec::new(),
            async_waits: Vec::new(),
            can_block: true,
            realms: vec![None],
            detached: Vec::new(),
            cur_realm: 0,
            dropped: Vec::new(),
            doomed: Vec::new(),
            caller_realm: 0,
            yield_raw: false,
            jobs: Default::default(),
            promise_rejections: None,
            modules: Vec::new(),
            loader: None,
            module_fetch_failed: false,
            module_request_type: String::new(),
            resolver: None,
            module_async_count: 0,
            stack_pool: Vec::new(),
            time_zone: tz::system_zone().to_string(),
            local_zone: None,
            name_keys: HashMap::default(),
            output: Vec::new(),
            fuel: None,
            interrupt: None,
            clock: None,
            ticks: 0,
            terminated: false,
        };
        realm::init(&mut vm);
        vm
    }

    // ---- entry points ----

    /// Run a script in the global environment (§16.1.6 ScriptEvaluation); the result is its
    /// completion value.
    pub fn run_script(&mut self, src: &str) -> JsResult<Value> {
        self.run_script_at(src, None)
    }

    /// Run a script whose location is `key` (the referrer of its `import()` calls).
    pub fn run_script_at(&mut self, src: &str, key: Option<&str>) -> JsResult<Value> {
        let prog = match crate::parse_script(src) {
            Ok(p) => p,
            Err(e) => return Err(self.error(ErrorKind::Syntax, &e.msg)),
        };
        let source: Rc<[char]> = src.chars().collect::<Vec<_>>().into();
        let code = Rc::new(Compiler::compile_unit(Unit::Script(&prog), source, key.map(Into::into)));
        let genv = self.realm.global_env;
        let frame = self.frame(code, genv, genv);
        self.execute(frame)
    }

    // ---- realms (§9.3) ----

    /// Make realm `id` the current one; false (and nothing changes) if it was dropped.
    #[inline]
    pub fn switch_realm(&mut self, id: u32) -> bool {
        // Almost every switch is to the current realm: keep that check inlined at callers.
        id == self.cur_realm || self.switch_realm_slow(id)
    }

    fn switch_realm_slow(&mut self, id: u32) -> bool {
        let Some(r) = self.realms.get_mut(id as usize).and_then(Option::take) else { return false };
        let old = std::mem::replace(&mut self.realm, r);
        self.realms[self.cur_realm as usize] = Some(old);
        self.cur_realm = id;
        true
    }

    /// HTML §8.1.3.5 the entry realm: the realm of the outermost code running now (the
    /// bottom frame: a task's script or callback), else the current realm.
    pub fn entry_realm(&self) -> u32 {
        self.frames.first().map_or(self.cur_realm, |f| f.realm)
    }

    /// Whether realm `id` exists and wasn't dropped.
    pub fn realm_alive(&self, id: u32) -> bool {
        id == self.cur_realm || self.realms.get(id as usize).is_some_and(Option::is_some)
    }

    /// The realm owning an actual global object (not a proxy or an arbitrary
    /// object). Reachable detached globals retain this association.
    pub fn global_realm(&self, global: ObjRef) -> Option<u32> {
        if self.realm.global == global && !self.realm_dropped(self.cur_realm) {
            return Some(self.cur_realm);
        }
        self.realms.iter().enumerate().find_map(|(id, realm)| {
            let realm = realm.as_ref()?;
            (realm.global == global && !self.realm_dropped(id as u32)).then_some(id as u32)
        })
    }

    /// Forcibly drop realm `id` (host shutdown): from now on its functions throw instead of
    /// running, and its intrinsics are freed at a collection once no running code uses them.
    pub fn drop_realm(&mut self, id: u32) {
        if id != 0 && !self.doomed.contains(&id) && !self.dropped.contains(&id) {
            self.doomed.push(id);
        }
    }

    /// ECMA-262 §9.3 / HTML §7.3.1.4: discard a browsing context without
    /// invalidating objects/functions that are still referenced by other realms.
    /// The embedder separately stops that document's event loop.
    pub fn detach_realm(&mut self, id: u32) {
        if id == 0 || !self.realm_alive(id) || self.realm_dropped(id) || self.detached.contains(&id) {
            return;
        }
        self.detached.push(id);
        let realm = if id == self.cur_realm {
            Some(&mut self.realm)
        } else {
            self.realms.get_mut(id as usize).and_then(Option::as_mut)
        };
        if let Some(realm) = realm {
            realm.retained_host = realm.host.as_ref().and_then(std::rc::Weak::upgrade);
        }
    }

    /// Whether realm `id` was dropped (or is about to be).
    pub fn realm_dropped(&self, id: u32) -> bool {
        self.dropped.contains(&id) || self.doomed.contains(&id)
    }

    /// Drop the doomed realms no frame is running in.
    fn reap_realms(&mut self) {
        let busy: Vec<u32> = self.frames.iter().map(|f| f.realm).collect();
        let mut keep = Vec::new();
        for id in std::mem::take(&mut self.doomed) {
            if id == self.cur_realm || busy.contains(&id) {
                keep.push(id);
            } else if let Some(slot) = self.realms.get_mut(id as usize) {
                *slot = None;
                self.dropped.push(id);
            }
        }
        self.doomed = keep;
    }

    /// InitializeHostDefinedRealm for a new realm (`$262.createRealm`): its id.
    pub fn create_realm(&mut self) -> u32 {
        let id = self.realms.len() as u32;
        let mut r = Realm::placeholder(&mut self.heap);
        r.share_symbols(&self.realm);
        self.realms.push(Some(r));
        let saved = self.cur_realm;
        self.switch_realm(id);
        realm::init(self);
        self.switch_realm(saved);
        id
    }

    /// Run `f` with realm `id` current (in the current realm if `id` was dropped; hosts use
    /// `try_in_realm`).
    #[inline]
    pub fn in_realm<T>(&mut self, id: u32, f: impl FnOnce(&mut Vm) -> T) -> T {
        if id == self.cur_realm {
            return f(self);
        }
        let saved = self.cur_realm;
        self.switch_realm(id);
        let r = f(self);
        self.switch_realm(saved);
        r
    }

    /// Run `f` with realm `id` current; `None` if that realm was dropped.
    pub fn try_in_realm<T>(&mut self, id: u32, f: impl FnOnce(&mut Vm) -> T) -> Option<T> {
        if self.realm_dropped(id) {
            return None;
        }
        let saved = self.cur_realm;
        if !self.switch_realm(id) {
            return None;
        }
        let r = f(self);
        self.switch_realm(saved);
        Some(r)
    }

    /// GetFunctionRealm (§7.3.24).
    pub fn function_realm(&mut self, f: ObjRef) -> JsResult<u32> {
        let mut f = f;
        loop {
            match &self.heap.obj(f).kind {
                Kind::Function(c) => return Ok(c.realm),
                Kind::Native(n) => return Ok(n.realm),
                Kind::Bound(b) => f = b.target,
                Kind::Proxy(p) => match (p.handler, p.target) {
                    (Some(_), Some(t)) => f = t,
                    _ => return self.type_error("Cannot perform operation on a revoked proxy"),
                },
                _ => return Ok(self.cur_realm),
            }
        }
    }

    /// The realm an ordinary object most likely came from, for a host that must name an
    /// object's "associated realm": a function's realm, else the realm whose
    /// %Object.prototype% ends the object's prototype chain (None for a null-prototype
    /// object or a chain into no live realm).
    pub fn object_realm(&self, o: ObjRef) -> Option<u32> {
        let mut cur = Some(o);
        for _ in 0..256 {
            let x = cur?;
            match &self.heap.obj(x).kind {
                Kind::Function(c) => return Some(c.realm),
                Kind::Native(n) => return Some(n.realm),
                _ => {}
            }
            if x == self.realm.object_proto {
                return Some(self.cur_realm);
            }
            let found = self
                .realms
                .iter()
                .enumerate()
                .find_map(|(id, r)| r.as_ref().filter(|r| r.object_proto == x).map(|_| id as u32));
            if found.is_some() {
                return found;
            }
            cur = self.heap.obj(x).proto;
        }
        None
    }

    /// The realm with id `id` (current or not).
    pub(crate) fn realm_by_id(&self, id: u32) -> &Realm {
        if id == self.cur_realm {
            return &self.realm;
        }
        self.realms.get(id as usize).and_then(Option::as_ref).unwrap_or(&self.realm)
    }

    /// Run compiled script code in the global environment.
    pub(super) fn run_global_code(&mut self, code: Rc<Code>) -> JsResult<Value> {
        let genv = self.realm.global_env;
        let frame = self.frame(code, genv, genv);
        self.execute(frame)
    }

    /// The host time zone (SystemTimeZoneIdentifier, ECMA-262 §21.4.1): a tz database
    /// identifier, or "UTC".
    pub fn time_zone(&self) -> &str {
        &self.time_zone
    }

    /// Set the host time zone; names the tz database doesn't know mean UTC.
    pub fn set_time_zone(&mut self, name: &str) {
        let id = tz::lookup(name).map_or("UTC", |x| x.1);
        self.time_zone = id.to_string();
        self.local_zone = None;
    }

    /// The host time zone's database entry (None only if the database lacks it).
    pub(crate) fn local_zone(&mut self) -> Option<&'static tz::Zone> {
        if let Some(z) = self.local_zone {
            return z;
        }
        let z = tz::zone(&self.time_zone);
        self.local_zone = Some(z);
        z
    }

    /// The message of a thrown value, for hosts: `Name: message` for errors.
    pub fn describe(&mut self, v: &Value) -> String {
        if let Value::Object(o) = v {
            let name = self.get(*o, &PropKey::lit("name")).ok();
            let msg = self.get(*o, &PropKey::lit("message")).ok();
            if let (Some(Value::String(n)), Some(Value::String(m))) = (&name, &msg) {
                return format!("{}: {}", to_rust(n), to_rust(m));
            }
        }
        match self.to_string(v) {
            Ok(s) => to_rust(&s),
            Err(_) => "<exception>".into(),
        }
    }

    fn frame(&self, code: Rc<Code>, env: EnvRef, var_env: EnvRef) -> Frame {
        Frame {
            code,
            pc: 0,
            stack: Vec::new(),
            env,
            var_env,
            handlers: Vec::new(),
            callee: None,
            args: Vec::new(),
            ret: Value::Undefined,
            completion: Value::Undefined,
            fenv: None,
            construct: None,
            generator: None,
            resume: Resume::Next,
            in_params: false,
            realm: self.cur_realm,
            refs: Vec::new(),
        }
    }

    /// Charge one unit of fuel from native code that loops (property access).
    pub fn burn(&mut self) -> JsResult<()> {
        if self.terminated {
            return Err(Value::Undefined);
        }
        if let Some(f) = &mut self.fuel {
            if *f == 0 {
                self.terminated = true;
                return Err(Value::str("execution terminated: out of fuel"));
            }
            *f -= 1;
        }
        Ok(())
    }

    pub fn collect_garbage(&mut self) {
        if !self.doomed.is_empty() {
            self.reap_realms();
        }
        let mut roots = Roots::default();
        self.realm.trace(&mut roots);
        let mut detached_roots = HashMap::default();
        let mut detached_globals = HashMap::default();
        for (id, realm) in self.realms.iter().enumerate() {
            let Some(realm) = realm else { continue };
            if self.detached.contains(&(id as u32)) {
                let mut extra = Roots::default();
                realm.trace(&mut extra);
                if let (Some(trace), Some(host)) = (self.host_trace_realm, realm.retained_host.as_deref()) {
                    trace(host, &mut extra.objects);
                }
                detached_globals.insert(realm.global, id as u32);
                detached_roots.insert(id as u32, extra);
            } else {
                realm.trace(&mut roots);
            }
        }
        if let (Some(trace), Some(host)) = (self.host_trace_realm, self.realm.retained_host.as_deref()) {
            trace(host, &mut roots.objects);
        }
        for f in &self.frames {
            f.trace(&mut roots.objects, &mut roots.envs);
        }
        roots.objects.extend(self.templates.values());
        roots.values.extend(self.roots.iter().cloned());
        if let Some(t) = &self.host_trace {
            t(&mut roots.objects);
        }
        roots.values.extend(self.async_waits.iter().map(|w| w.resolve.clone()));
        for j in &self.jobs {
            j.trace(&mut roots.objects);
        }
        if let Some(r) = &self.promise_rejections {
            roots.objects.extend(r.iter().map(|x| x.0));
        }
        for m in &self.modules {
            // A module lives as long as its realm.
            m.trace(detached_roots.get_mut(&m.realm).unwrap_or(&mut roots));
        }
        let module_realms: Vec<u32> = self.modules.iter().map(|m| m.realm).collect();
        // A running frame's realm is an explicit root, even if its function's
        // prototype has been replaced and it no longer reaches any intrinsic.
        let busy: Vec<u32> = self.frames.iter().map(|frame| frame.realm).collect();
        for id in &busy {
            if let Some(extra) = detached_roots.get(id) {
                roots.objects.extend(&extra.objects);
                roots.envs.extend(&extra.envs);
                roots.values.extend(extra.values.iter().cloned());
            }
        }
        let reached =
            self.heap.collect_with_realms(&roots, &detached_roots, &detached_globals, &module_realms);
        let mut freed = Vec::new();
        self.detached.retain(|id| {
            if *id == self.cur_realm || busy.contains(id) || reached.contains(id) {
                true
            } else {
                if let Some(slot) = self.realms.get_mut(*id as usize) {
                    *slot = None;
                }
                freed.push(*id);
                false
            }
        });
        if !freed.is_empty() {
            for m in self.modules.iter_mut().filter(|m| freed.contains(&m.realm)) {
                m.release();
            }
        }
        if let Some(f) = &self.host_realm_freed {
            for id in freed {
                f(id);
            }
        }
    }

    // ---- errors ----

    pub fn error(&mut self, kind: ErrorKind, msg: &str) -> Value {
        let proto = self.realm.error_proto(kind);
        let o = self.heap.alloc(Object::new(Some(proto), Kind::Error(Default::default())));
        if !msg.is_empty() {
            self.heap.obj_mut(o).props.insert(PropKey::lit("message"), Prop::method(Value::str(msg)));
        }
        let name = match kind {
            ErrorKind::Error => "Error",
            ErrorKind::Type => "TypeError",
            ErrorKind::Range => "RangeError",
            ErrorKind::Reference => "ReferenceError",
            ErrorKind::Syntax => "SyntaxError",
            ErrorKind::Eval => "EvalError",
            ErrorKind::Uri => "URIError",
        };
        self.capture_stack(o, name);
        Value::Object(o)
    }

    /// Record the stack trace of a new error: `Name: message`, then a line per frame.
    pub(crate) fn capture_stack(&mut self, o: ObjRef, name: &str) {
        let mut s = String::from(name);
        if let Some(Prop { slot: Slot::Data(Value::String(m)), .. }) =
            self.heap.obj(o).props.get(&PropKey::lit("message"))
        {
            if !m.is_empty() {
                s.push_str(": ");
                s.push_str(&to_rust(m));
            }
        }
        for f in self.frames.iter().rev().take(10) {
            let fname = f.callee.and_then(|c| match self.heap.obj(c).props.get(&PropKey::lit("name")) {
                Some(Prop { slot: Slot::Data(Value::String(n)), .. }) if !n.is_empty() => Some(to_rust(n)),
                _ => None,
            });
            s.push_str("\n    at ");
            match (fname, f.callee) {
                (Some(n), _) => s.push_str(&n),
                (None, Some(_)) => s.push_str("<anonymous>"),
                // (An inline module's key is its base URL, a NUL, and a number.)
                (None, None) => s.push_str(
                    f.code.referrer.as_deref().map_or("<script>", |r| r.split('\0').next().unwrap_or(r)),
                ),
            }
        }
        if let Kind::Error(st) = &mut self.heap.obj_mut(o).kind {
            *st = s.into();
        }
    }
    pub fn type_error<T>(&mut self, msg: &str) -> JsResult<T> {
        Err(self.error(ErrorKind::Type, msg))
    }
    pub fn range_error<T>(&mut self, msg: &str) -> JsResult<T> {
        Err(self.error(ErrorKind::Range, msg))
    }
    pub fn reference_error<T>(&mut self, msg: &str) -> JsResult<T> {
        Err(self.error(ErrorKind::Reference, msg))
    }
    pub fn syntax_error<T>(&mut self, msg: &str) -> JsResult<T> {
        Err(self.error(ErrorKind::Syntax, msg))
    }

    // ---- calls ----

    /// Call (§7.3.14).
    pub fn call(&mut self, f: &Value, this: Value, args: Vec<Value>) -> JsResult<Value> {
        let Value::Object(fo) = f else {
            return self.type_error("not a function");
        };
        // enter_closure switches to the callee's realm; the caller's comes back after.
        let saved = self.cur_realm;
        match self.begin_call(*fo, this, args, None)? {
            Some(v) => Ok(v),
            None => {
                let frame = self.frames.pop().expect("pushed frame");
                let r = self.execute(frame);
                self.switch_realm(saved);
                r
            }
        }
    }

    /// Construct (§7.3.15).
    pub fn construct(&mut self, f: ObjRef, args: Vec<Value>, new_target: Option<ObjRef>) -> JsResult<Value> {
        let nt = new_target.unwrap_or(f);
        let saved = self.cur_realm;
        match self.begin_call(f, Value::Undefined, args, Some(nt))? {
            Some(v) => Ok(v),
            None => {
                let frame = self.frames.pop().expect("pushed frame");
                let r = self.execute(frame);
                self.switch_realm(saved);
                r
            }
        }
    }

    /// Start a call: natives run to completion (`Some`), closures push a frame (`None`).
    fn begin_call(
        &mut self,
        f: ObjRef,
        this: Value,
        args: Vec<Value>,
        new_target: Option<ObjRef>,
    ) -> JsResult<Option<Value>> {
        enum K {
            Closure,
            Native(NativeFn, bool, bool, u32),
            Bound(ObjRef, Value, Vec<Value>),
            Proxy(bool, bool),
            None,
        }
        let k = match &self.heap.obj(f).kind {
            Kind::Function(_) => K::Closure,
            Kind::Native(n) => K::Native(n.f, n.constructor, n.gc_safe, n.min_args),
            Kind::Host(h) if h.call.is_some() => K::Native(h.call.expect("checked"), false, false, 0),
            Kind::Bound(b) => K::Bound(b.target, b.this.clone(), b.args.clone()),
            Kind::Proxy(p) => K::Proxy(p.callable, p.constructor),
            _ => K::None,
        };
        match k {
            K::Proxy(callable, ctor) => {
                if (new_target.is_some() && !ctor) || !callable {
                    return self.type_error(if new_target.is_some() {
                        "not a constructor"
                    } else {
                        "not a function"
                    });
                }
                if self.nested >= MAX_NESTED_RUNS || self.frames.len() >= MAX_FRAMES {
                    return self.range_error("Maximum call stack size exceeded");
                }
                self.nested += 1;
                let r = self.proxy_call(f, this, args, new_target);
                self.nested -= 1;
                r.map(Some)
            }
            K::None => {
                if new_target.is_some() {
                    self.type_error("not a constructor")
                } else {
                    self.type_error("not a function")
                }
            }
            K::Native(nf, ctor, gc_safe, min_args) => {
                if new_target.is_some() && !ctor {
                    return self.type_error("not a constructor");
                }
                if self.nested >= MAX_NESTED_RUNS || self.frames.len() >= MAX_FRAMES {
                    return self.range_error("Maximum call stack size exceeded");
                }
                self.nested += 1;
                let saved = self.cur_realm;
                let nr = match &self.heap.obj(f).kind {
                    Kind::Native(n) => n.realm,
                    Kind::Host(h) => h.realm,
                    _ => saved,
                };
                if self.realm_dropped(nr) || !self.switch_realm(nr) {
                    self.nested -= 1;
                    return self.type_error("the realm of this function is gone");
                }
                // Too few arguments for a host's operation: a TypeError from its realm.
                if (args.len() as u32) < min_args {
                    let s = if min_args == 1 { "" } else { "s" };
                    let msg = format!("{min_args} argument{s} required, but only {} present", args.len());
                    let r = self.type_error(&msg);
                    self.switch_realm(saved);
                    self.nested -= 1;
                    return r;
                }
                let caller = std::mem::replace(&mut self.caller_realm, saved);
                // A GC-safe native's `this` and arguments are rooted, and the run it calls
                // into may collect (see `maybe_gc`).
                let base = self.roots.len();
                if gc_safe {
                    self.roots.push(this.clone());
                    self.roots.push(Value::Object(f));
                    self.roots.extend(args.iter().cloned());
                    self.safe_levels += 2;
                }
                let r = nf(self, NativeCall { callee: f, this, args, new_target });
                if gc_safe {
                    self.safe_levels -= 2;
                    self.roots.truncate(base);
                }
                self.caller_realm = caller;
                self.switch_realm(saved);
                self.nested -= 1;
                r.map(Some)
            }
            K::Bound(target, bthis, mut bargs) => {
                bargs.extend(args);
                match new_target {
                    Some(nt) => {
                        if !self.is_constructor(&Value::Object(target)) {
                            return self.type_error("not a constructor");
                        }
                        let nt = if nt == f { target } else { nt };
                        self.begin_call(target, Value::Undefined, bargs, Some(nt))
                    }
                    None => self.begin_call(target, bthis, bargs, None),
                }
            }
            K::Closure => {
                self.enter_closure(f, this, args, new_target)?;
                Ok(None)
            }
        }
    }

    /// PrepareForOrdinaryCall + OrdinaryCallBindThis (§10.2.1.1–2): push the frame.
    fn enter_closure(
        &mut self,
        f: ObjRef,
        this: Value,
        args: Vec<Value>,
        new_target: Option<ObjRef>,
    ) -> JsResult<()> {
        if self.frames.len() >= MAX_FRAMES {
            return self.range_error("Maximum call stack size exceeded");
        }
        let (tmpl, scope, this_mode, constructor, derived, class_ctor, realm) = match &self.heap.obj(f).kind {
            Kind::Function(c) => {
                (c.tmpl.clone(), c.env, c.this_mode, c.constructor, c.derived, c.class_ctor, c.realm)
            }
            _ => unreachable!("closure"),
        };
        // PrepareForOrdinaryCall: the callee's realm is current from here on.
        let saved = self.cur_realm;
        if self.realm_dropped(realm) || !self.switch_realm(realm) {
            return self.type_error("the realm of this function is gone");
        }
        let r = self.enter_closure_in_realm(
            f,
            this,
            args,
            new_target,
            (tmpl, scope, this_mode, constructor, derived, class_ctor),
        );
        if r.is_err() {
            self.switch_realm(saved);
        }
        r
    }

    #[allow(clippy::type_complexity)]
    fn enter_closure_in_realm(
        &mut self,
        f: ObjRef,
        this: Value,
        args: Vec<Value>,
        new_target: Option<ObjRef>,
        parts: (Rc<FuncTemplate>, EnvRef, ThisMode, bool, bool, bool),
    ) -> JsResult<()> {
        let (tmpl, scope, this_mode, constructor, derived, class_ctor) = parts;
        if class_ctor && new_target.is_none() {
            return self.type_error("Class constructor cannot be invoked without 'new'");
        }
        if new_target.is_some() && !constructor {
            return self.type_error("not a constructor");
        }
        let code = self.code_of(&tmpl);
        let mut construct = None;
        let this_val = match new_target {
            Some(nt) if !derived => {
                let proto = self.prototype_from_ctor(nt, |r| r.object_proto)?;
                let o = self.heap.alloc(Object::new(Some(proto), Kind::Ordinary));
                construct = Some(Some(Value::Object(o)));
                Some(Value::Object(o))
            }
            Some(_) => {
                construct = Some(None);
                None
            }
            None => match this_mode {
                ThisMode::Lexical => None,
                ThisMode::Strict => Some(this),
                ThisMode::Global => Some(if this.is_nullish() {
                    self.realm.global_this.clone()
                } else {
                    Value::Object(self.to_object(&this)?)
                }),
            },
        };
        let bindings = Bindings::with_capacity(code.env_size as usize);
        let env = if this_mode == ThisMode::Lexical {
            self.heap.alloc_env(Env { outer: Some(scope), kind: EnvKind::Declarative, bindings })
        } else {
            self.heap.alloc_env(Env {
                outer: Some(scope),
                kind: EnvKind::Function {
                    this: this_val,
                    func: f,
                    new_target: new_target.map(Value::Object).unwrap_or(Value::Undefined),
                },
                bindings,
            })
        };
        let mut frame = self.frame(code, env, env);
        if let Some(st) = self.stack_pool.pop() {
            frame.stack = st;
        }
        frame.callee = Some(f);
        frame.args = args;
        frame.fenv = (this_mode != ThisMode::Lexical).then_some(env);
        frame.construct = construct;
        self.frames.push(frame);
        Ok(())
    }

    pub fn code_of(&mut self, tmpl: &Rc<FuncTemplate>) -> Rc<Code> {
        tmpl.code.get_or_init(|| Rc::new(Compiler::compile_function(tmpl))).clone()
    }

    /// GetPrototypeFromConstructor (§10.1.14).
    pub fn prototype_from_ctor(
        &mut self,
        ctor: ObjRef,
        default: impl Fn(&Realm) -> ObjRef,
    ) -> JsResult<ObjRef> {
        let p = self.get(ctor, &PropKey::lit("prototype"))?;
        Ok(match p {
            Value::Object(o) => o,
            _ => {
                let id = self.function_realm(ctor)?;
                default(self.realm_by_id(id))
            }
        })
    }

    // ---- the interpreter loop ----

    /// Run `frame` (and whatever it calls) until it returns.
    fn execute(&mut self, frame: Frame) -> JsResult<Value> {
        if self.nested >= MAX_NESTED_RUNS {
            return self.range_error("Maximum call stack size exceeded");
        }
        self.nested += 1;
        let base = self.frames.len();
        let saved = self.cur_realm;
        if self.realm_dropped(frame.realm) || !self.switch_realm(frame.realm) {
            self.nested -= 1;
            return self.type_error("the realm of this function is gone");
        }
        self.frames.push(frame);
        let r = self.run(base);
        self.switch_realm(saved);
        self.nested -= 1;
        r
    }

    fn run(&mut self, base: usize) -> JsResult<Value> {
        loop {
            let r = self.step(base);
            match r {
                Ok(Some(v)) => return Ok(v),
                Ok(None) => {}
                Err(e) => {
                    if self.terminated {
                        self.frames.truncate(base);
                        return Err(e);
                    }
                    // Unwind to the nearest handler within this run.
                    loop {
                        if self.frames.len() <= base {
                            return Err(e);
                        }
                        let f = self.frames.last_mut().expect("frame");
                        if let Some(h) = f.handlers.pop() {
                            f.stack.truncate(h.stack);
                            f.refs.truncate(h.refs);
                            f.env = h.env;
                            f.pc = h.pc as usize;
                            f.stack.push(e);
                            let r = f.realm;
                            self.switch_realm(r);
                            break;
                        }
                        if let Some(g) = self.frames.pop().and_then(|f| f.generator) {
                            self.generator_completed(g);
                        }
                        if self.frames.len() <= base {
                            return Err(e);
                        }
                    }
                }
            }
        }
    }

    fn pop(&mut self) -> Value {
        self.frames.last_mut().and_then(|f| f.stack.pop()).unwrap_or_default()
    }
    fn push(&mut self, v: Value) {
        if let Some(f) = self.frames.last_mut() {
            f.stack.push(v);
        }
    }
    fn peek(&self, n: usize) -> Value {
        let s = &self.frames.last().expect("frame").stack;
        s.get(s.len().wrapping_sub(n + 1)).cloned().unwrap_or_default()
    }
    fn pop_n(&mut self, n: usize) -> Vec<Value> {
        let f = self.frames.last_mut().expect("frame");
        let at = f.stack.len().saturating_sub(n);
        f.stack.split_off(at)
    }
    fn top(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("frame")
    }
    fn strict(&self) -> bool {
        self.frames.last().is_some_and(|f| f.code.strict)
    }
    /// Remember where `o` holds `k` for the inline cache of the op at `pc`: an own data
    /// property of an ordinary object (writable, for a store; never an array's length).
    fn ic_record(&self, pc: usize, o: &Value, k: &PropKey, store: bool) {
        let Value::Object(o) = o else { return };
        let obj = self.heap.obj(*o);
        if !object::ordinary_get_own(&obj.kind)
            || (store && matches!(obj.kind, Kind::Array) && k.is_str("length"))
        {
            return;
        }
        if let Some(ix) = obj.props.index_of(k) {
            if let Some(Prop { slot: Slot::Data(_), writable, .. }) = obj.props.at(ix, k) {
                if !store || *writable {
                    if let Some(c) = self.frames.last().and_then(|f| f.code.ic.get(pc)) {
                        c.set(ix as u32);
                    }
                }
            }
        }
    }

    /// The current environment and the static slot of the op being executed.
    #[inline]
    fn slot_here(&self) -> (EnvRef, u32) {
        let f = self.frames.last().expect("frame");
        (f.env, f.code.slots.get(f.pc.wrapping_sub(1)).copied().unwrap_or(code::NO_SLOT))
    }

    fn name(&self, i: u32) -> Rc<str> {
        self.frames.last().expect("frame").code.names[i as usize].clone()
    }
    fn jump(&mut self, to: u32) {
        let f = self.top();
        if (to as usize) < f.pc {
            self.maybe_gc();
        }
        self.top().pc = to as usize;
    }
    fn maybe_gc(&mut self) {
        // Only where no Rust code up the stack holds unrooted values: the outermost run, or
        // runs entered only through GC-safe natives (each counts two levels: itself and the
        // run it calls).
        if self.nested == 1 + self.safe_levels && self.heap.allocated > GC_EVERY {
            self.collect_garbage();
        }
    }

    /// Return from the top frame; `Some` when it was this run's base frame.
    fn do_return(&mut self, v: Value, base: usize) -> JsResult<Option<Value>> {
        let mut f = self.frames.pop().expect("frame");
        // Reuse the operand stack's allocation for the next call.
        if self.stack_pool.len() < 32 && f.stack.capacity() <= 256 {
            let mut st = std::mem::take(&mut f.stack);
            st.clear();
            self.stack_pool.push(st);
        }
        if let Some(g) = f.generator {
            self.generator_completed(g);
        }
        // Back in the caller's realm (an outer run's caller: `execute` restores it).
        if let Some(r) = self.frames.get(base..).and_then(|fs| fs.last()).map(|t| t.realm) {
            self.switch_realm(r);
        }
        let v = match f.construct {
            None => v,
            Some(this) => {
                if let Value::Object(_) = v {
                    v
                } else if let Some(t) = this {
                    t
                } else {
                    if !v.is_undefined() {
                        return self.type_error("Derived constructors may only return object or undefined");
                    }
                    match f.fenv.map(|e| &self.heap.env(e).kind) {
                        Some(EnvKind::Function { this: Some(t), .. }) => t.clone(),
                        _ => return self.reference_error("Must call super constructor before returning"),
                    }
                }
            }
        };
        if self.frames.len() <= base {
            return Ok(Some(v));
        }
        self.push(v);
        Ok(None)
    }

    /// One instruction. `Ok(Some(v))`: the base frame returned `v`.
    /// Run instructions until one needs `run`: an error, the base frame's return, or an op
    /// that returns `Ok(None)` (calls, frame switches) to be called again.
    fn step(&mut self, base: usize) -> JsResult<Option<Value>> {
        loop {
            if self.terminated {
                return Err(Value::Undefined);
            }
            if let Some(f) = &mut self.fuel {
                if *f == 0 {
                    self.terminated = true;
                    return Err(Value::str("execution terminated: out of fuel"));
                }
                *f -= 1;
            }
            self.ticks = self.ticks.wrapping_add(1);
            if self.ticks & 0xfff == 0 {
                if let Some(i) = &self.interrupt {
                    if i.load(std::sync::atomic::Ordering::Relaxed) {
                        self.terminated = true;
                        return Err(Value::str("execution terminated"));
                    }
                }
            }
            let f = self.frames.last_mut().expect("frame");
            let Some(&op) = f.code.ops.get(f.pc) else {
                return self.do_return(Value::Undefined, base);
            };
            f.pc += 1;
            match op {
                Op::Undef => self.push(Value::Undefined),
                Op::Null => self.push(Value::Null),
                Op::True => self.push(Value::Bool(true)),
                Op::False => self.push(Value::Bool(false)),
                Op::Num(n) => self.push(Value::Number(n)),
                Op::Str(i) => {
                    let s = self.top().code.strings[i as usize].clone();
                    self.push(Value::String(s));
                }
                Op::Pop => {
                    self.pop();
                }
                Op::Dup => {
                    let v = self.peek(0);
                    self.push(v);
                }
                Op::Dup2 => {
                    let a = self.peek(1);
                    let b = self.peek(0);
                    self.push(a);
                    self.push(b);
                }
                Op::Swap => {
                    let s = &mut self.top().stack;
                    let n = s.len();
                    if n >= 2 {
                        s.swap(n - 1, n - 2);
                    }
                }
                Op::Bury(n) => {
                    let s = &mut self.top().stack;
                    if let Some(v) = s.pop() {
                        let at = s.len().saturating_sub(n as usize);
                        s.insert(at, v);
                    }
                }
                Op::Pick(n) => {
                    let v = self.peek(n as usize);
                    self.push(v);
                }
                Op::Roll(n) => {
                    let s = &mut self.top().stack;
                    let at = s.len().saturating_sub(n as usize + 1);
                    if at < s.len() {
                        let v = s.remove(at);
                        s.push(v);
                    }
                }
                Op::GetVar(i) => {
                    let (env, slot) = self.slot_here();
                    if slot != code::NO_SLOT {
                        let f = self.frames.last().expect("frame");
                        if let Some(v) = self.read_slot(env, slot, &f.code.names[i as usize]) {
                            self.push(v);
                            continue;
                        }
                    }
                    let name = self.name(i);
                    let v = self.get_var(env, &name)?;
                    self.push(v);
                }
                Op::TypeofVar(i) => {
                    let name = self.name(i);
                    let env = self.top().env;
                    let v = match self.resolve(env, &name)? {
                        None => Value::str("undefined"),
                        Some(r) => {
                            let strict = self.strict();
                            let v = self.get_binding_value(r, &name, strict)?;
                            Value::String(self.type_of(&v))
                        }
                    };
                    self.push(v);
                }
                Op::GetVarThis(i) => {
                    let (env, slot) = self.slot_here();
                    if slot != code::NO_SLOT {
                        let f = self.frames.last().expect("frame");
                        // A resolved binding is declarative: `this` is undefined.
                        if let Some(v) = self.read_slot(env, slot, &f.code.names[i as usize]) {
                            self.push(v);
                            self.push(Value::Undefined);
                            continue;
                        }
                    }
                    let name = self.name(i);
                    // Without a `with` object on the chain the base is an Environment Record:
                    // `this` is undefined, and the value is an ordinary GetValue.
                    let mut e = Some(env);
                    let mut with = false;
                    while let Some(r) = e {
                        let rec = self.heap.env(r);
                        if matches!(rec.kind, EnvKind::Object { with: true, .. }) {
                            with = true;
                            break;
                        }
                        e = rec.outer;
                    }
                    if !with {
                        let v = self.get_var(env, &name)?;
                        self.push(v);
                        self.push(Value::Undefined);
                        continue;
                    }
                    let (v, this) = match self.resolve(env, &name)? {
                        None => return self.reference_error(&format!("{name} is not defined")),
                        Some(r) => {
                            let strict = self.strict();
                            let v = self.get_binding_value(r, &name, strict)?;
                            let this = match &self.heap.env(r).kind {
                                EnvKind::Object { object, with: true } => Value::Object(*object),
                                _ => Value::Undefined,
                            };
                            (v, this)
                        }
                    };
                    self.push(v);
                    self.push(this);
                }
                Op::ResolveVar(i) => {
                    let name = self.name(i);
                    let env = self.top().env;
                    let r = self.resolve(env, &name)?;
                    self.top().refs.push(r);
                }
                Op::GetResolved(i) => {
                    let name = self.name(i);
                    let v = match self.top().refs.last().copied().flatten() {
                        None => return self.reference_error(&format!("{name} is not defined")),
                        Some(r) => {
                            let strict = self.strict();
                            self.get_binding_value(r, &name, strict)?
                        }
                    };
                    self.push(v);
                }
                Op::SetResolved(i) => {
                    let name = self.name(i);
                    let v = self.peek(0);
                    let strict = self.strict();
                    match self.top().refs.pop().flatten() {
                        None => {
                            if strict {
                                return self.reference_error(&format!("{name} is not defined"));
                            }
                            let g = self.realm.global;
                            let k = self.name_key(&name);
                            self.set(g, k, v, Value::Object(g))?;
                        }
                        Some(r) => self.set_mutable_binding(r, &name, v, strict)?,
                    }
                }
                Op::DropRef => {
                    self.top().refs.pop();
                }
                Op::SetVar(i) => {
                    let name = self.name(i);
                    let v = self.peek(0);
                    let (env, slot) = self.slot_here();
                    if let Err(v) = self.write_slot(env, slot, &name, v) {
                        self.set_var(env, &name, v)?;
                    }
                }
                Op::SetVarPop(i) => {
                    let name = self.name(i);
                    let v = self.pop();
                    let (env, slot) = self.slot_here();
                    if let Err(v) = self.write_slot(env, slot, &name, v) {
                        self.set_var(env, &name, v)?;
                    }
                }
                Op::InitBinding(i) => {
                    let name = self.name(i);
                    let v = self.pop();
                    let env = self.top().env;
                    self.init_binding(env, &name, v)?;
                }
                Op::DeclareLet(i) | Op::DeclareConst(i) | Op::DeclareCatch(i) => {
                    let name = self.name(i);
                    let env = self.top().env;
                    let mutable = !matches!(op, Op::DeclareConst(_));
                    // `strict: false` marks a simple catch parameter (see eval instantiation).
                    let strict = !matches!(op, Op::DeclareCatch(_));
                    self.heap
                        .env_mut(env)
                        .bindings
                        .get_or_insert(name, Binding { value: None, mutable, strict, deletable: false });
                }
                Op::DeclareVar(i) => {
                    let name = self.name(i);
                    let env = self.top().var_env;
                    self.heap.env_mut(env).bindings.get_or_insert(
                        name,
                        Binding {
                            value: Some(Value::Undefined),
                            mutable: true,
                            strict: false,
                            deletable: false,
                        },
                    );
                }
                Op::SetVarEnv(i) => {
                    let name = self.name(i);
                    let v = self.pop();
                    let env = self.top().var_env;
                    let strict = self.strict();
                    if matches!(self.heap.env(env).kind, EnvKind::Global { .. })
                        || self.heap.env(env).bindings.contains_key(&name)
                    {
                        self.set_mutable_binding(env, &name, v, strict)?;
                    } else {
                        self.heap.env_mut(env).bindings.insert(
                            name,
                            Binding { value: Some(v), mutable: true, strict: false, deletable: false },
                        );
                    }
                }
                Op::DeleteVar(i) => {
                    let name = self.name(i);
                    let env = self.top().env;
                    let r = self.delete_var(env, &name)?;
                    self.push(Value::Bool(r));
                }
                Op::PushScope => {
                    let outer = self.top().env;
                    let e = self.heap.alloc_env(Env {
                        outer: Some(outer),
                        kind: EnvKind::Declarative,
                        bindings: Default::default(),
                    });
                    self.top().env = e;
                }
                Op::PopScope => {
                    let e = self.top().env;
                    if let Some(o) = self.heap.env(e).outer {
                        self.top().env = o;
                    }
                }
                Op::CopyScope => {
                    let e = self.top().env;
                    let (outer, bindings) = {
                        let env = self.heap.env(e);
                        (env.outer, env.bindings.clone())
                    };
                    let n = self.heap.alloc_env(Env { outer, kind: EnvKind::Declarative, bindings });
                    self.top().env = n;
                }
                Op::PushWith => {
                    let v = self.pop();
                    let o = self.to_object(&v)?;
                    let outer = self.top().env;
                    let e = self.heap.alloc_env(Env {
                        outer: Some(outer),
                        kind: EnvKind::Object { object: o, with: true },
                        bindings: Default::default(),
                    });
                    self.top().env = e;
                }
                Op::PushVarScope => {
                    let outer = self.top().env;
                    let e = self.heap.alloc_env(Env {
                        outer: Some(outer),
                        kind: EnvKind::Declarative,
                        bindings: Default::default(),
                    });
                    let f = self.top();
                    f.env = e;
                    f.var_env = e;
                }
                Op::GlobalInit => self.global_declaration_instantiation()?,
                Op::EvalInit => self.eval_declaration_instantiation()?,
                Op::This => {
                    let env = self.top().env;
                    let v = self.resolve_this(env)?;
                    self.push(v);
                }
                Op::NewTarget => {
                    let env = self.top().env;
                    let v = self.new_target_of(env);
                    self.push(v);
                }
                Op::Object => {
                    let o = self.new_object();
                    self.push(Value::Object(o));
                }
                Op::Array => {
                    let a = self.new_array(Vec::new());
                    self.push(Value::Object(a));
                }
                Op::ArrayPush => {
                    let v = self.pop();
                    if let Value::Object(a) = self.peek(0) {
                        self.array_push(a, v)?;
                    }
                }
                Op::ArrayHole => {
                    if let Value::Object(a) = self.peek(0) {
                        let len = self.length_of_array(a);
                        self.set_array_length_raw(a, len + 1);
                    }
                }
                Op::ArraySpread => {
                    let it = self.pop();
                    if let Value::Object(a) = self.peek(0) {
                        let vals = self.iterate_to_vec(&it)?;
                        for v in vals {
                            self.array_push(a, v)?;
                        }
                    }
                }
                Op::GetProp => {
                    let k = self.pop();
                    let o = self.pop();
                    let v = self.get_value_prop(&o, &k)?;
                    self.push(v);
                }
                Op::GetNamed(i) => {
                    // Inline cache: an own data property at the entry this site saw last.
                    let f = self.frames.last().expect("frame");
                    let pc = f.pc - 1;
                    if let Some(Value::Object(o)) = f.stack.last() {
                        let obj = self.heap.obj(*o);
                        if object::ordinary_get_own(&obj.kind) {
                            let c = f.code.ic.get(pc).map_or(u32::MAX, |c| c.get()) as usize;
                            if let Some(Prop { slot: Slot::Data(v), .. }) =
                                obj.props.at(c, &f.code.keys[i as usize])
                            {
                                let v = v.clone();
                                if let Some(top) = self.frames.last_mut().and_then(|f| f.stack.last_mut()) {
                                    *top = v;
                                }
                                continue;
                            }
                        }
                    }
                    let k = self.top().code.keys[i as usize].clone();
                    let o = self.pop();
                    let v = self.get_value_key(&o, &k)?;
                    self.ic_record(pc, &o, &k, false);
                    self.push(v);
                }
                Op::SetProp | Op::SetPropPop => {
                    let v = self.pop();
                    let k = self.pop();
                    let o = self.pop();
                    if o.is_nullish() {
                        // The key isn't converted (that would run user code) for the message.
                        let ks = match &k {
                            Value::String(s) => to_rust(s),
                            Value::Number(n) => value::number_to_string(*n),
                            _ => String::new(),
                        };
                        return self.type_error(&format!(
                            "Cannot set properties of {} (setting '{ks}')",
                            ops::nullish_name(&o)
                        ));
                    }
                    let key = self.to_property_key(&k)?;
                    self.put_value(&o, key, v.clone())?;
                    if op == Op::SetProp {
                        self.push(v);
                    }
                }
                Op::SetNamed(i) | Op::SetNamedPop(i) => {
                    let f = self.frames.last().expect("frame");
                    let pc = f.pc - 1;
                    let n = f.stack.len();
                    if let Some(Value::Object(o)) = n.checked_sub(2).and_then(|j| f.stack.get(j)) {
                        let o = *o;
                        let c = f.code.ic.get(pc).map_or(u32::MAX, |c| c.get()) as usize;
                        let key = f.code.keys[i as usize].clone();
                        let obj = self.heap.obj_mut(o);
                        let array_length = matches!(obj.kind, Kind::Array) && key.is_str("length");
                        if object::ordinary_get_own(&obj.kind) && !array_length {
                            if let Some(Prop { slot: Slot::Data(slot), writable: true, .. }) =
                                obj.props.at_mut(c, &key)
                            {
                                let v =
                                    self.frames.last_mut().and_then(|f| f.stack.pop()).unwrap_or_default();
                                *slot = v.clone();
                                self.pop();
                                if matches!(op, Op::SetNamed(_)) {
                                    self.push(v);
                                }
                                continue;
                            }
                        }
                    }
                    let k = self.top().code.keys[i as usize].clone();
                    let v = self.pop();
                    let o = self.pop();
                    if o.is_nullish() {
                        return self.type_error(&format!(
                            "Cannot set properties of {} (setting '{}')",
                            ops::nullish_name(&o),
                            k.display()
                        ));
                    }
                    self.put_value(&o, k.clone(), v.clone())?;
                    self.ic_record(pc, &o, &k, true);
                    if matches!(op, Op::SetNamed(_)) {
                        self.push(v);
                    }
                }
                Op::DefineProp => {
                    let v = self.pop();
                    let k = self.pop();
                    let key = self.to_property_key(&k)?;
                    if let Value::Object(o) = self.peek(0) {
                        self.create_data_property_or_throw(o, key, v)?;
                    }
                }
                Op::DefineNamed(i) => {
                    let k = self.top().code.keys[i as usize].clone();
                    let v = self.pop();
                    if let Value::Object(o) = self.peek(0) {
                        self.create_data_property_or_throw(o, k, v)?;
                    }
                }
                Op::DefineMethod(t, kind) => {
                    let k = self.pop();
                    let key = self.to_property_key(&k)?;
                    let Value::Object(obj) = self.peek(0) else { return Ok(None) };
                    let tmpl = self.top().code.funcs[t as usize].clone();
                    let env = self.top().env;
                    let prefix = match kind {
                        1 => Some("get"),
                        2 => Some("set"),
                        _ => None,
                    };
                    let f = self.make_function(tmpl, env, Some(obj), false);
                    self.set_function_name(f, &key, prefix);
                    let pk = key;
                    match kind {
                        0 => {
                            self.define_own_property_or_throw(
                                obj,
                                pk,
                                object::PropDesc::data(Value::Object(f), true, true, true),
                            )?;
                        }
                        1 => {
                            let d = object::PropDesc {
                                get: Some(Some(f)),
                                enumerable: Some(true),
                                configurable: Some(true),
                                ..Default::default()
                            };
                            self.define_own_property_or_throw(obj, pk, d)?;
                        }
                        _ => {
                            let d = object::PropDesc {
                                set: Some(Some(f)),
                                enumerable: Some(true),
                                configurable: Some(true),
                                ..Default::default()
                            };
                            self.define_own_property_or_throw(obj, pk, d)?;
                        }
                    }
                }
                Op::SetProto => {
                    let v = self.pop();
                    if let Value::Object(o) = self.peek(0) {
                        match v {
                            Value::Object(p) => {
                                self.set_prototype_of(o, Some(p))?;
                            }
                            Value::Null => {
                                self.set_prototype_of(o, None)?;
                            }
                            _ => {}
                        }
                    }
                }
                Op::CopyData => {
                    let src = self.pop();
                    if let Value::Object(t) = self.peek(0) {
                        self.copy_data_properties(t, &src, &[])?;
                    }
                }
                Op::ObjRest => {
                    let keys = self.pop();
                    let src = self.pop();
                    let excluded = match keys {
                        Value::Object(a) => {
                            let n = self.length_of_array(a);
                            let mut out = Vec::new();
                            for i in 0..n {
                                let v = self.get(a, &PropKey::from_u32(i))?;
                                out.push(self.to_property_key(&v)?);
                            }
                            out
                        }
                        _ => Vec::new(),
                    };
                    let t = self.new_object();
                    self.copy_data_properties(t, &src, &excluded)?;
                    self.push(Value::Object(t));
                }
                Op::DeleteProp => {
                    let k = self.pop();
                    let o = self.pop();
                    let obj = self.to_object(&o)?;
                    let key = self.to_property_key(&k)?;
                    let ok = self.delete(obj, &key)?;
                    if !ok && self.strict() {
                        return self.type_error(&format!("Cannot delete property '{}'", key.display()));
                    }
                    self.push(Value::Bool(ok));
                }
                Op::AppendKey => {
                    let k = self.peek(0);
                    if let Value::Object(a) = self.peek(3) {
                        self.array_push(a, k)?;
                    }
                }
                Op::RequireCoercible => {
                    let v = self.peek(0);
                    if v.is_nullish() {
                        return self.type_error(&format!("Cannot destructure '{}'", ops::nullish_name(&v)));
                    }
                }
                Op::Call(n) => {
                    let args = self.pop_n(n as usize);
                    let this = self.pop();
                    let f = self.pop();
                    return self.op_call(f, this, args);
                }
                Op::TailCall(n) => {
                    let args = self.pop_n(n as usize);
                    let this = self.pop();
                    let f = self.pop();
                    return self.op_tail_call(f, this, args);
                }
                Op::TailCallEval(n) => {
                    let args = self.pop_n(n as usize);
                    let this = self.pop();
                    let f = self.pop();
                    if matches!(&f, Value::Object(o) if *o == self.realm.eval) {
                        // A direct eval needs this frame's environment: no tail call.
                        return self.op_call_eval(f, this, args);
                    }
                    return self.op_tail_call(f, this, args);
                }
                Op::CallSpread => {
                    let arr = self.pop();
                    let this = self.pop();
                    let f = self.pop();
                    let args = self.array_values(&arr)?;
                    return self.op_call(f, this, args);
                }
                Op::CallEval(n) => {
                    let args = self.pop_n(n as usize);
                    let this = self.pop();
                    let f = self.pop();
                    return self.op_call_eval(f, this, args);
                }
                Op::CallEvalSpread => {
                    let arr = self.pop();
                    let this = self.pop();
                    let f = self.pop();
                    let args = self.array_values(&arr)?;
                    return self.op_call_eval(f, this, args);
                }
                Op::New(n) => {
                    let args = self.pop_n(n as usize);
                    let c = self.pop();
                    return self.op_new(c, args);
                }
                Op::NewSpread => {
                    let arr = self.pop();
                    let c = self.pop();
                    let args = self.array_values(&arr)?;
                    return self.op_new(c, args);
                }
                Op::Closure(i) => {
                    let tmpl = self.top().code.funcs[i as usize].clone();
                    let env = self.top().env;
                    let f = if tmpl.is_expression {
                        // A named function expression sees its own name (§15.2.5).
                        let name: Rc<str> = tmpl.ast.name.as_deref().unwrap_or_default().into();
                        let fenv = self.heap.alloc_env(Env {
                            outer: Some(env),
                            kind: EnvKind::Declarative,
                            bindings: Default::default(),
                        });
                        let f = self.make_function(tmpl, fenv, None, true);
                        self.heap.env_mut(fenv).bindings.insert(
                            name,
                            Binding {
                                value: Some(Value::Object(f)),
                                mutable: false,
                                strict: false,
                                deletable: false,
                            },
                        );
                        f
                    } else {
                        self.make_function(tmpl, env, None, true)
                    };
                    self.push(Value::Object(f));
                }
                Op::SetFnName => {
                    let f = self.peek(0);
                    let k = self.peek(1);
                    if let (Value::Object(fo), Ok(key)) = (f, self.to_property_key(&k)) {
                        // Only functions without an own name (anonymous definitions).
                        let has_name = matches!(
                            self.heap.obj(fo).props.get(&PropKey::lit("name")).map(|p| &p.slot),
                            Some(heap::Slot::Data(Value::String(s))) if !s.is_empty()
                        );
                        if !has_name {
                            self.set_function_name(fo, &key, None);
                        }
                    }
                }
                Op::Arg(i) => {
                    let v = self.top().args.get(i as usize).cloned().unwrap_or_default();
                    self.push(v);
                }
                Op::RestArgs(i) => {
                    let rest: Vec<Value> = self.top().args.iter().skip(i as usize).cloned().collect();
                    let a = self.new_array(rest);
                    self.push(Value::Object(a));
                }
                Op::CreateArguments => {
                    let a = self.create_arguments()?;
                    self.push(Value::Object(a));
                }
                Op::CreateMappedArguments => {
                    let a = self.create_arguments()?;
                    // CreateMappedArgumentsObject (§10.4.4.7) steps 15–17: the last parameter
                    // with a name wins; only indices below the argument count are mapped.
                    let params = self.top().code.params.clone();
                    let n = self.top().args.len();
                    let mut names: Vec<Option<Rc<str>>> = vec![None; n.min(params.len())];
                    let mut seen = std::collections::HashSet::new();
                    for (i, p) in params.iter().enumerate().rev() {
                        if seen.insert(p.clone()) && i < n {
                            names[i] = Some(p.clone());
                        }
                    }
                    let env = self.top().env;
                    let callee = self.top().callee;
                    let o = self.heap.obj_mut(a);
                    o.kind = Kind::MappedArguments(Box::new(ArgMap { env, names }));
                    // A mapped object's callee is the function even though `strict` is false.
                    if let Some(c) = callee {
                        o.props.insert(PropKey::lit("callee"), Prop::method(Value::Object(c)));
                    }
                    self.push(Value::Object(a));
                }
                Op::TemplateObject(i) => {
                    let o = self.template_object(i);
                    self.push(Value::Object(o));
                }
                Op::RegExp(i) => {
                    let (src, flags) = self.top().code.regexps[i as usize].clone();
                    let r = self.regexp_create(src, flags)?;
                    self.push(Value::Object(r));
                }
                Op::Add => {
                    let b = self.pop();
                    let a = self.pop();
                    let v = self.add(&a, &b)?;
                    self.push(v);
                }
                Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::Exp
                | Op::Shl
                | Op::Shr
                | Op::UShr
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor => {
                    let b = self.pop();
                    let a = self.pop();
                    let v = self.arith(op, &a, &b)?;
                    self.push(v);
                }
                Op::Lt | Op::Gt | Op::Le | Op::Ge => {
                    let b = self.pop();
                    let a = self.pop();
                    let v = self.compare(op, &a, &b)?;
                    self.push(Value::Bool(v));
                }
                Op::Eq | Op::Ne => {
                    let b = self.pop();
                    let a = self.pop();
                    let r = self.loosely_equal(&a, &b)?;
                    self.push(Value::Bool(r == (op == Op::Eq)));
                }
                Op::UpdateVar(i, flags) => {
                    let name = self.name(i);
                    let (env, slot) = self.slot_here();
                    // A number in a resolved binding: no conversions to observe.
                    if let Some(Value::Number(n)) = self.read_slot(env, slot, &name) {
                        let new = if flags & 1 != 0 { n + 1.0 } else { n - 1.0 };
                        if self.write_slot(env, slot, &name, Value::Number(new)).is_ok() {
                            if flags & 2 != 0 {
                                self.push(Value::Number(if flags & 4 != 0 { n } else { new }));
                            }
                            continue;
                        }
                    }
                    let old = self.get_var(env, &name)?;
                    let old = match old {
                        Value::Number(_) => old,
                        v => self.to_numeric(&v)?,
                    };
                    let inc = flags & 1 != 0;
                    let new = match &old {
                        Value::Number(n) => Value::Number(if inc { n + 1.0 } else { n - 1.0 }),
                        Value::BigInt(b) => {
                            let one = bigint::BigInt::from_i64(if inc { 1 } else { -1 });
                            Value::BigInt(Rc::new(b.add(&one)))
                        }
                        _ => Value::Number(f64::NAN),
                    };
                    self.set_var(env, &name, new.clone())?;
                    if flags & 2 != 0 {
                        self.push(if flags & 4 != 0 { old } else { new });
                    }
                }
                Op::CmpJumpIfFalse(k, t) => {
                    let b = self.pop();
                    let a = self.pop();
                    let r = match k {
                        0 => self.compare(Op::Lt, &a, &b)?,
                        1 => self.compare(Op::Gt, &a, &b)?,
                        2 => self.compare(Op::Le, &a, &b)?,
                        3 => self.compare(Op::Ge, &a, &b)?,
                        4 => value::strict_equals(&a, &b),
                        5 => !value::strict_equals(&a, &b),
                        6 => self.loosely_equal(&a, &b)?,
                        _ => !self.loosely_equal(&a, &b)?,
                    };
                    if !r {
                        self.jump(t);
                    }
                }
                Op::StrictEq | Op::StrictNe => {
                    let b = self.pop();
                    let a = self.pop();
                    let r = value::strict_equals(&a, &b);
                    self.push(Value::Bool(r == (op == Op::StrictEq)));
                }
                Op::InstanceOf => {
                    let b = self.pop();
                    let a = self.pop();
                    let r = self.instance_of(&a, &b)?;
                    self.push(Value::Bool(r));
                }
                Op::In => {
                    let b = self.pop();
                    let a = self.pop();
                    let Value::Object(o) = b else {
                        return self
                            .type_error("Cannot use 'in' operator to search for a key in a non-object");
                    };
                    let k = self.to_property_key(&a)?;
                    let r = self.has_property(o, &k)?;
                    self.push(Value::Bool(r));
                }
                Op::Neg => {
                    let a = self.pop();
                    let v = match self.to_numeric(&a)? {
                        Value::BigInt(b) => Value::BigInt(Rc::new(b.neg())),
                        Value::Number(n) => Value::Number(-n),
                        v => v,
                    };
                    self.push(v);
                }
                Op::Plus => {
                    let a = self.pop();
                    let n = self.to_number(&a)?;
                    self.push(Value::Number(n));
                }
                Op::ToNumeric => {
                    let a = self.pop();
                    let v = self.to_numeric(&a)?;
                    self.push(v);
                }
                Op::BigInt(i) => {
                    let b = self.top().code.bigints[i as usize].clone();
                    self.push(Value::BigInt(b));
                }
                Op::Not => {
                    let a = self.pop();
                    self.push(Value::Bool(!self.to_boolean(&a)));
                }
                Op::BitNot => {
                    let a = self.pop();
                    let v = match self.to_numeric(&a)? {
                        Value::BigInt(b) => Value::BigInt(Rc::new(b.not())),
                        v => Value::Number(!ops::f64_to_int32(self.to_number(&v)?) as f64),
                    };
                    self.push(v);
                }
                Op::TypeOf => {
                    let a = self.pop();
                    let t = self.type_of(&a);
                    self.push(Value::String(t));
                }
                Op::Inc | Op::Dec => {
                    let a = self.pop();
                    let v = match self.to_numeric(&a)? {
                        Value::BigInt(b) => {
                            let one = bigint::BigInt::from_i64(if op == Op::Inc { 1 } else { -1 });
                            Value::BigInt(Rc::new(b.add(&one)))
                        }
                        v => {
                            let n = self.to_number(&v)?;
                            Value::Number(if op == Op::Inc { n + 1.0 } else { n - 1.0 })
                        }
                    };
                    self.push(v);
                }
                Op::ToKeyOfBase => {
                    let base = self.peek(1);
                    if base.is_nullish() {
                        let k = self.peek(0);
                        let what = if matches!(base, Value::Null) { "null" } else { "undefined" };
                        let ks = if let Value::String(s) = &k { to_rust(s) } else { String::new() };
                        return self
                            .type_error(&format!("Cannot read properties of {what} (reading '{ks}')"));
                    }
                    let a = self.pop();
                    let k = self.to_property_key(&a)?;
                    self.push(k.to_value());
                }
                Op::ToKey => {
                    let a = self.pop();
                    let k = self.to_property_key(&a)?;
                    self.push(k.to_value());
                }
                Op::ToStr => {
                    let a = self.pop();
                    let s = self.to_string(&a)?;
                    self.push(Value::String(s));
                }
                Op::Jump(t) => self.jump(t),
                Op::JumpIfFalse(t) => {
                    let v = self.pop();
                    if !self.to_boolean(&v) {
                        self.jump(t);
                    }
                }
                Op::JumpIfTrue(t) => {
                    let v = self.pop();
                    if self.to_boolean(&v) {
                        self.jump(t);
                    }
                }
                Op::JumpIfFalseKeep(t) => {
                    if !self.to_boolean(&self.peek(0)) {
                        self.jump(t);
                    } else {
                        self.pop();
                    }
                }
                Op::JumpIfTrueKeep(t) => {
                    if self.to_boolean(&self.peek(0)) {
                        self.jump(t);
                    } else {
                        self.pop();
                    }
                }
                Op::JumpIfNotNullishKeep(t) => {
                    if !self.peek(0).is_nullish() {
                        self.jump(t);
                    } else {
                        self.pop();
                    }
                }
                Op::JumpIfNotUndef(t) => {
                    if !self.peek(0).is_undefined() {
                        self.jump(t);
                    }
                }
                Op::OptCheck(t, extra) => {
                    if self.peek(0).is_nullish() {
                        self.pop_n(extra as usize + 1);
                        self.push(Value::Undefined);
                        self.jump(t);
                    }
                }
                Op::Throw => {
                    let v = self.pop();
                    return Err(v);
                }
                Op::SetRet => {
                    let v = self.pop();
                    self.top().ret = v;
                }
                Op::GetRet => {
                    let v = std::mem::take(&mut self.top().ret);
                    self.push(v);
                }
                Op::Ret => {
                    let v = self.pop();
                    // Script and eval code return their completion value.
                    let v = if self.top().code.decls_kind_unit() {
                        std::mem::take(&mut self.top().completion)
                    } else {
                        v
                    };
                    return self.do_return(v, base);
                }
                Op::TryStart(t) => {
                    let f = self.top();
                    let h = Handler { pc: t, stack: f.stack.len(), env: f.env, refs: f.refs.len() };
                    f.handlers.push(h);
                }
                Op::TryEnd => {
                    self.top().handlers.pop();
                }
                Op::ForInStart => {
                    let v = self.pop();
                    let object = if v.is_nullish() { None } else { Some(self.to_object(&v)?) };
                    let st = ForIn {
                        object,
                        visited: Default::default(),
                        queue: Default::default(),
                        started: false,
                    };
                    let it = self.heap.alloc(Object::new(None, Kind::ForIn(Box::new(st))));
                    self.push(Value::Object(it));
                }
                Op::ForInNext(t) => {
                    let Value::Object(it) = self.peek(0) else { return Ok(None) };
                    match self.for_in_next(it)? {
                        Some(k) => self.push(k),
                        None => {
                            self.pop();
                            self.jump(t);
                        }
                    }
                }
                Op::GetIter => {
                    let v = self.pop();
                    let r = self.get_iterator(&v)?;
                    self.push(Value::Object(r));
                }
                Op::IterNext(t) => {
                    let Value::Object(r) = self.peek(0) else { return Ok(None) };
                    match self.iter_step(r)? {
                        Some(v) => self.push(v),
                        None => {
                            self.pop();
                            self.jump(t);
                        }
                    }
                }
                Op::IterValue => {
                    let Value::Object(r) = self.peek(0) else { return Ok(None) };
                    let v = if self.iter_done(r) { None } else { self.iter_step(r)? };
                    self.push(v.unwrap_or_default());
                }
                Op::IterRest => {
                    let Value::Object(r) = self.peek(0) else { return Ok(None) };
                    let mut vals = Vec::new();
                    while !self.iter_done(r) {
                        match self.iter_step(r)? {
                            Some(v) => vals.push(v),
                            None => break,
                        }
                    }
                    let a = self.new_array(vals);
                    self.push(Value::Object(a));
                }
                Op::IterClose => {
                    let Value::Object(r) = self.pop() else { return Ok(None) };
                    if !self.iter_done(r) {
                        self.iterator_close(r)?;
                    }
                }
                Op::IterCloseThrow => {
                    let exc = self.pop();
                    if let Value::Object(r) = self.pop() {
                        if !self.iter_done(r) {
                            let _ = self.iterator_close(r);
                        }
                    }
                    return Err(exc);
                }
                Op::SetCompletion => {
                    let v = self.pop();
                    self.top().completion = v;
                }
                Op::GetCompletion => {
                    let v = self.top().completion.clone();
                    self.push(v);
                }
                Op::Unsupported(i) => {
                    let s = to_rust(&self.top().code.strings[i as usize]);
                    if let Some(m) = s.strip_prefix("ReferenceError:") {
                        return self.reference_error(m);
                    }
                    return self.syntax_error(&s);
                }
                Op::GeneratorStart => return self.generator_start(base),
                Op::ParamsStart => self.top().in_params = true,
                Op::ParamsEnd => self.top().in_params = false,
                Op::ImportCall => {
                    let opts = self.pop();
                    let spec = self.pop();
                    let p = self.dynamic_import(spec, opts);
                    self.push(p);
                }
                Op::ImportDeferCall => {
                    let _ = self.pop();
                    let spec = self.pop();
                    let p = self.dynamic_import_phase(spec, Value::Undefined, true);
                    self.push(p);
                }
                Op::ImportSourceCall => {
                    let _ = self.pop();
                    let spec = self.pop();
                    let p = self.import_source(spec);
                    self.push(p);
                }
                Op::ImportMeta => {
                    let v = self.import_meta();
                    self.push(v);
                }
                Op::AsyncStart => return self.async_start(base),
                Op::AsyncGenStart => return self.async_gen_start(base),
                Op::AsyncYield => return self.async_yield(base),
                Op::YieldStarAsync(t) => self.yield_star_async(t)?,
                Op::YieldStarAsyncCheck(d, r) => self.yield_star_async_check(d, r)?,
                Op::GetAsyncIter => {
                    let v = self.pop();
                    let r = self.get_async_iterator(&v)?;
                    self.push(Value::Object(r));
                }
                Op::IterNextAsync => {
                    let Value::Object(r) = self.peek(0) else { return Ok(None) };
                    let (it, next) = self.iter_parts(r);
                    let res = self.call(&next, it, Vec::new())?;
                    self.push(res);
                }
                Op::IterResultCheck(t) => {
                    let res = self.pop();
                    let Value::Object(ro) = res else {
                        return self.type_error("Iterator result is not an object");
                    };
                    let cond = self.get(ro, &PropKey::lit("done"))?;
                    if self.to_boolean(&cond) {
                        self.pop();
                        self.jump(t);
                    } else {
                        let v = self.get(ro, &PropKey::lit("value"))?;
                        self.push(v);
                    }
                }
                Op::DisposeScope => {
                    let c = self.new_dispose_cap();
                    self.push(c);
                }
                Op::AddDisposable(is_async) => {
                    let v = self.peek(0);
                    let Value::Object(cap) = self.peek(1) else { return Ok(None) };
                    self.add_disposable(cap, v, is_async)?;
                }
                Op::DisposeError => {
                    let e = self.pop();
                    let Value::Object(cap) = self.peek(0) else { return Ok(None) };
                    self.dispose_fold_error(cap, e);
                }
                Op::DisposeStep(t) => {
                    let Value::Object(cap) = self.peek(0) else { return Ok(None) };
                    match self.dispose_step(cap)? {
                        Some(v) => self.push(v),
                        None => self.jump(t),
                    }
                }
                Op::DisposeSync => {
                    let Value::Object(cap) = self.pop() else { return Ok(None) };
                    self.dispose_sync(cap)?;
                }
                Op::AsyncIterClose(t) => {
                    let Value::Object(r) = self.pop() else { return Ok(None) };
                    let (it, _) = self.iter_parts(r);
                    match self.get_method(&it, &PropKey::lit("return"))? {
                        Some(f) => {
                            let res = self.call(&f, it, Vec::new())?;
                            self.push(res);
                        }
                        None => self.jump(t),
                    }
                }
                Op::AsyncIterCloseThrow => {
                    let exc = self.pop();
                    if let Value::Object(r) = self.pop() {
                        let (it, _) = self.iter_parts(r);
                        if let Ok(Some(f)) = self.get_method(&it, &PropKey::lit("return")) {
                            let _ = self.call(&f, it, Vec::new());
                        }
                    }
                    if self.terminated {
                        return Err(Value::Undefined);
                    }
                    return Err(exc);
                }
                Op::CheckObject => {
                    if !matches!(self.pop(), Value::Object(_)) {
                        return self.type_error("Iterator result is not an object");
                    }
                }
                Op::Await => return self.await_value(base),
                Op::Yield => {
                    let v = self.pop();
                    self.yield_raw = false;
                    return self.suspend(v, base, false);
                }
                Op::Resume(t) => match std::mem::take(&mut self.top().resume) {
                    Resume::Next => {}
                    Resume::Throw => return Err(self.pop()),
                    Resume::Return => self.jump(t),
                },
                Op::JumpIfResumeReturn(t) => {
                    if self.top().resume == Resume::Return {
                        self.top().resume = Resume::Next;
                        self.jump(t);
                    }
                }
                Op::SetResume(m) => {
                    self.top().resume = match m {
                        1 => Resume::Throw,
                        2 => Resume::Return,
                        _ => Resume::Next,
                    };
                }
                Op::YieldStar(done, ret) => return self.yield_star(done, ret, base),
                Op::NewPrivateName(i) => {
                    let d = to_rust(&self.top().code.strings[i as usize]);
                    self.push(Value::Symbol(value::Sym::private(&d)));
                }
                Op::ClassCreate(t, h) => self.class_create(t, h)?,
                Op::ClassMethod(t, k, fl) => self.class_method(t, k, fl)?,
                Op::ClassField(t, fl) => self.class_field(t, fl)?,
                Op::ClassDecorate => self.class_decorate()?,
                Op::ClassStaticBlock(t) => self.class_static_block(t)?,
                Op::ClassFinish(d) => self.class_finish(d)?,
                Op::InitInstance => {
                    let env = self.top().env;
                    let this = self.resolve_this(env)?;
                    if let (Value::Object(o), Some(f)) = (this, self.top().callee) {
                        self.init_instance(o, f)?;
                    }
                }
                Op::SetFnNameField => {
                    if let (Value::Object(f), Some(k)) = (self.peek(0), self.current_field_name()) {
                        self.set_function_name(f, &k, None);
                    }
                }
                Op::SuperCall(n) => {
                    let args = self.pop_n(n as usize);
                    let r = self.super_call(args)?;
                    self.push(r);
                }
                Op::SuperCallSpread => {
                    let arr = self.pop();
                    let args = self.array_values(&arr)?;
                    let r = self.super_call(args)?;
                    self.push(r);
                }
                Op::SuperCallForward => {
                    let args = self.top().args.clone();
                    let r = self.super_call(args)?;
                    self.push(r);
                }
                Op::SuperRef => {
                    let k = self.pop();
                    let r = self.super_ref(k)?;
                    self.push(r);
                }
                Op::SuperGet => {
                    let k = self.pop();
                    let this = self.pop();
                    let v = self.super_get(this, &k)?;
                    self.push(v);
                }
                Op::SuperSet => {
                    let v = self.pop();
                    let k = self.pop();
                    let this = self.pop();
                    self.super_set(this, &k, v.clone())?;
                    self.push(v);
                }
                Op::PrivateGet => {
                    let n = self.pop();
                    let o = self.pop();
                    let v = self.private_get(&o, &n)?;
                    self.push(v);
                }
                Op::PrivateSet => {
                    let v = self.pop();
                    let n = self.pop();
                    let o = self.pop();
                    self.private_set(&o, &n, v.clone())?;
                    self.push(v);
                }
                Op::PrivateIn => {
                    let o = self.pop();
                    let n = self.pop();
                    let r = self.private_in(&n, &o)?;
                    self.push(Value::Bool(r));
                }
                Op::Nop => {}
            }
        }
    }

    fn op_call(&mut self, f: Value, this: Value, args: Vec<Value>) -> JsResult<Option<Value>> {
        let Value::Object(fo) = f else {
            return self.type_error(&format!("{} is not a function", self.describe_short(&f)));
        };
        if !self.heap.obj(fo).is_callable() {
            return self.type_error("not a function");
        }
        if let Some(v) = self.begin_call(fo, this, args, None)? {
            self.push(v);
        } else {
            self.maybe_gc();
        }
        Ok(None)
    }

    /// A call in tail position: PrepareForTailCall (§15.10.3) releases this frame before the
    /// callee's starts, so tail-recursive code runs in constant frames. When the frame
    /// still has work after the call (an active handler, a [[Construct]], a generator or
    /// async function) or the callee isn't an ordinary function, it is `Call` + `Ret`.
    fn op_tail_call(&mut self, f: Value, this: Value, args: Vec<Value>) -> JsResult<Option<Value>> {
        let Value::Object(mut fo) = f else {
            return self.type_error(&format!("{} is not a function", self.describe_short(&f)));
        };
        let (mut this, mut args) = (this, args);
        // A bound function's target, with its bound `this` and arguments.
        while let Kind::Bound(b) = &self.heap.obj(fo).kind {
            let mut a = b.args.clone();
            a.extend(args);
            (fo, this, args) = (b.target, b.this.clone(), a);
        }
        let plain = match &self.heap.obj(fo).kind {
            Kind::Function(c) => !c.class_ctor && !c.tmpl.ast.is_async && !c.tmpl.ast.is_generator,
            _ => false,
        };
        let fr = self.frames.last().expect("frame");
        let releasable = plain
            && fr.callee.is_some()
            && fr.generator.is_none()
            && fr.construct.is_none()
            && fr.handlers.is_empty()
            && !fr.in_params;
        if !releasable {
            // An ordinary call; the jumps after this op still lead to `Ret`.
            return self.op_call(Value::Object(fo), this, args);
        }
        // This may be a run's base frame: the callee's frame takes its place, and its
        // return ends the run as this frame's would have.
        self.frames.pop();
        self.enter_closure(fo, this, args, None)?;
        self.maybe_gc();
        Ok(None)
    }

    fn op_new(&mut self, c: Value, args: Vec<Value>) -> JsResult<Option<Value>> {
        if !self.is_constructor(&c) {
            return self.type_error(&format!("{} is not a constructor", self.describe_short(&c)));
        }
        let Value::Object(co) = c else { unreachable!("constructor is an object") };
        if let Some(v) = self.begin_call(co, Value::Undefined, args, Some(co))? {
            self.push(v);
        }
        Ok(None)
    }

    /// A short description of a value for error messages (no user code runs).
    pub fn describe_short(&self, v: &Value) -> String {
        match v {
            Value::Undefined => "undefined".into(),
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => value::number_to_string(*n),
            Value::String(s) => format!("\"{}\"", to_rust(s)),
            Value::Symbol(_) => "a symbol".into(),
            Value::BigInt(b) => format!("{}n", b.to_string_radix(10)),
            Value::Object(o) => {
                if self.heap.obj(*o).is_callable() {
                    "function".into()
                } else {
                    "object".into()
                }
            }
        }
    }

    /// Throws an EvalError if the host doesn't let the realm compile what `code` says.
    pub fn may_compile(&mut self, code: &Compiling) -> JsResult<()> {
        let Some(refuses) = self.host_refuses_code else { return Ok(()) };
        if refuses(self, code) {
            return Err(self.error(ErrorKind::Eval, "the page's policy doesn't allow compiling text as code"));
        }
        Ok(())
    }

    /// The source text that `eval(arg)` runs, if it runs any (PerformEval steps 2–3: a string,
    /// or an object that the host has code for) and may.
    pub fn code_for_eval(&mut self, arg: &Value) -> JsResult<Option<JsString>> {
        let source = match arg {
            Value::String(s) => s.clone(),
            Value::Object(_) => match self.host_code_for_eval.and_then(|f| f(self, arg)) {
                Some(s) => s,
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        self.may_compile(&Compiling { source: &source, function: false, args: &[(arg, &source)] })?;
        Ok(Some(source))
    }

    /// `eval(...)` written as a call: a direct eval when it is %eval% (§13.3.6.1).
    fn op_call_eval(&mut self, f: Value, this: Value, args: Vec<Value>) -> JsResult<Option<Value>> {
        let is_eval = matches!(&f, Value::Object(o) if *o == self.realm.eval);
        if !is_eval {
            return self.op_call(f, this, args);
        }
        let arg = args.into_iter().next().unwrap_or_default();
        let Some(src) = self.code_for_eval(&arg)? else {
            self.push(arg);
            return Ok(None);
        };
        let strict = self.strict();
        let env = self.top().env;
        let var_env = self.top().var_env;
        let mut ctx = self.eval_context(env, strict);
        let (src, surrogates) = crate::lexer::encode_source(&src);
        ctx.surrogates = surrogates;
        let prog = match crate::parser::parse_eval(&src, ctx) {
            Ok(p) => p,
            Err(e) => return self.syntax_error(&e.msg),
        };
        let source: Rc<[char]> = src.chars().collect::<Vec<_>>().into();
        let referrer = self.current_referrer();
        let code = Rc::new(Compiler::compile_unit(Unit::Eval(&prog), source, referrer));
        // Eval in parameter initializers declares its vars outside the parameter scope
        // (FunctionDeclarationInstantiation step 20), so a parameter's name, or `arguments`
        // when that scope binds it, is a redeclaration (EvalDeclarationInstantiation 3.d).
        if self.top().in_params && !prog.strict {
            let mut params: Vec<String> = Vec::new();
            if let Some(Kind::Function(c)) = self.top().callee.map(|f| &self.heap.obj(f).kind) {
                for p in c.tmpl.ast.params.iter().chain(c.tmpl.ast.rest.iter()) {
                    compiler::pat_names(p, &mut params);
                }
            }
            if self.heap.env(var_env).bindings.contains_key("arguments") {
                params.push("arguments".into());
            }
            let d = &code.decls;
            if let Some(n) = d
                .vars
                .iter()
                .chain(d.functions.iter().map(|f| &f.0))
                .find(|n| params.iter().any(|p| p == &***n))
            {
                return self.syntax_error(&format!("Identifier '{n}' has already been declared"));
            }
        }
        let lex = self.heap.alloc_env(Env {
            outer: Some(env),
            kind: EnvKind::Declarative,
            bindings: Default::default(),
        });
        let var = if prog.strict { lex } else { var_env };
        if self.frames.len() >= MAX_FRAMES {
            return self.range_error("Maximum call stack size exceeded");
        }
        let frame = self.frame(code, lex, var);
        self.frames.push(frame);
        Ok(None)
    }

    /// Indirect eval (§19.2.1.1 PerformEval with direct = false).
    pub fn indirect_eval(&mut self, x: Value) -> JsResult<Value> {
        let Value::String(src) = x else { return Ok(x) };
        let (src, surrogates) = crate::lexer::encode_source(&src);
        let ctx = crate::parser::EvalContext { surrogates, ..Default::default() };
        let prog = match crate::parser::parse_eval(&src, ctx) {
            Ok(p) => p,
            Err(e) => return self.syntax_error(&e.msg),
        };
        let source: Rc<[char]> = src.chars().collect::<Vec<_>>().into();
        let referrer = self.current_referrer();
        let code = Rc::new(Compiler::compile_unit(Unit::Eval(&prog), source, referrer));
        let genv = self.realm.global_env;
        let lex = self.heap.alloc_env(Env {
            outer: Some(genv),
            kind: EnvKind::Declarative,
            bindings: Default::default(),
        });
        let var = if prog.strict { lex } else { genv };
        let frame = self.frame(code, lex, var);
        self.execute(frame)
    }

    /// Make a function object from a template (§10.2.3 OrdinaryFunctionCreate, §10.2.5
    /// MakeConstructor, §10.2.9 SetFunctionName, §10.2.10 SetFunctionLength).
    pub fn make_function(
        &mut self,
        tmpl: Rc<FuncTemplate>,
        env: EnvRef,
        home: Option<ObjRef>,
        may_construct: bool,
    ) -> ObjRef {
        let f = &tmpl.ast;
        let this_mode = if f.kind == crate::ast::FuncKind::Arrow {
            ThisMode::Lexical
        } else if f.strict {
            ThisMode::Strict
        } else {
            ThisMode::Global
        };
        let constructor =
            may_construct && f.kind == crate::ast::FuncKind::Normal && !f.is_generator && !f.is_async;
        let length = tmpl.length;
        let (f_gen, f_async, f_strict) = (f.is_generator, f.is_async, f.strict);
        let name: JsString = match (&f.name, &tmpl.given_name) {
            (Some(n), _) => js_str(n),
            (None, Some(g)) => js_str(g),
            _ => js_str(""),
        };
        let proto = if f.is_generator && f.is_async {
            self.realm.async_generator_function_proto
        } else if f.is_generator {
            self.realm.generator_function_proto
        } else if f.is_async {
            self.realm.async_function_proto
        } else {
            self.realm.function_proto
        };
        let closure = Closure {
            tmpl,
            realm: self.cur_realm,
            env,
            home,
            this_mode,
            constructor,
            derived: false,
            class_ctor: false,
            fields: Vec::new(),
            private_methods: Vec::new(),
            static_elems: Vec::new(),
            field_name: None,
            decor: None,
        };
        let fo = self.heap.alloc(Object::new(Some(proto), Kind::Function(Box::new(closure))));
        let o = self.heap.obj_mut(fo);
        o.props.insert(PropKey::lit("length"), Prop::data(Value::Number(length as f64), false, false, true));
        o.props.insert(PropKey::lit("name"), Prop::data(Value::String(name), false, false, true));
        if constructor && !f_strict {
            // The legacy `caller` extension, for sloppy ordinary functions only.
            let g = self.realm.legacy_caller;
            let o = self.heap.obj_mut(fo);
            o.props.insert(
                PropKey::lit("caller"),
                Prop {
                    slot: Slot::Accessor(Some(g), None),
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            );
        }
        if constructor {
            let p = self.new_object();
            self.heap.obj_mut(p).props.insert(PropKey::lit("constructor"), Prop::method(Value::Object(fo)));
            self.heap
                .obj_mut(fo)
                .props
                .insert(PropKey::lit("prototype"), Prop::data(Value::Object(p), true, false, false));
        } else if f_gen {
            // Generator functions get a prototype for their generators (§15.5.3), no constructor.
            let gp = if f_async { self.realm.async_generator_proto } else { self.realm.generator_proto };
            let p = self.new_object_with_proto(Some(gp));
            self.heap
                .obj_mut(fo)
                .props
                .insert(PropKey::lit("prototype"), Prop::data(Value::Object(p), true, false, false));
        }
        fo
    }

    /// SetFunctionName (§10.2.9).
    pub fn set_function_name(&mut self, f: ObjRef, key: &PropKey, prefix: Option<&str>) {
        let mut name = match key {
            PropKey::Sym(s) => match &s.0.description {
                Some(d) => {
                    let mut v: Vec<u16> = "[".encode_utf16().collect();
                    v.extend_from_slice(d);
                    v.push(b']' as u16);
                    v
                }
                None => Vec::new(),
            },
            k => match k.to_value() {
                Value::String(s) => s.to_vec(),
                _ => Vec::new(),
            },
        };
        if let Some(p) = prefix {
            let mut v: Vec<u16> = p.encode_utf16().collect();
            v.push(b' ' as u16);
            v.extend(name);
            name = v;
        }
        self.heap
            .obj_mut(f)
            .props
            .insert(PropKey::lit("name"), Prop::data(Value::String(name.into()), false, false, true));
    }

    /// CreateUnmappedArgumentsObject (§10.4.4.6). Mapped arguments come later.
    fn create_arguments(&mut self) -> JsResult<ObjRef> {
        let args = self.top().args.clone();
        let proto = self.realm.object_proto;
        let a = self.heap.alloc(Object::new(Some(proto), Kind::Arguments));
        let n = args.len();
        let values_fn = self.realm.array_proto_values;
        let iter_key = PropKey::Sym(self.realm.sym_iterator.clone());
        let thrower = self.realm.throw_type_error;
        let o = self.heap.obj_mut(a);
        o.props.insert(PropKey::lit("length"), Prop::method(Value::Number(n as f64)));
        for (i, v) in args.into_iter().enumerate() {
            o.props.insert(PropKey::from_u32(i as u32), Prop::data(v, true, true, true));
        }
        o.props.insert(iter_key, Prop::method(Value::Object(values_fn)));
        // CreateUnmappedArgumentsObject (§10.4.4.6) step 8: `callee` throws, also for sloppy
        // functions with non-simple parameters (the mapped object replaces it).
        o.props.insert(
            PropKey::lit("callee"),
            Prop {
                slot: Slot::Accessor(Some(thrower), Some(thrower)),
                writable: false,
                enumerable: false,
                configurable: false,
            },
        );
        Ok(a)
    }

    /// GetTemplateObject (§13.2.8.4), cached per site.
    fn template_object(&mut self, i: u32) -> ObjRef {
        let code = self.top().code.clone();
        let key = (Rc::as_ptr(&code) as usize, i);
        if let Some(&o) = self.templates.get(&key) {
            return o;
        }
        let (cooked, raw) = &code.templates[i as usize];
        let raw_vals: Vec<Value> = raw.iter().map(|s| Value::String(s.clone())).collect();
        let cooked_vals: Vec<Value> =
            cooked.iter().map(|c| c.clone().map(Value::String).unwrap_or_default()).collect();
        let raw_arr = self.new_array(raw_vals);
        let t = self.new_array(cooked_vals);
        self.heap
            .obj_mut(t)
            .props
            .insert(PropKey::lit("raw"), Prop::data(Value::Object(raw_arr), false, false, false));
        let _ = self.set_integrity(raw_arr, true);
        let _ = self.set_integrity(t, true);
        self.templates.insert(key, t);
        t
    }
}

impl Code {
    /// Script and eval code (they instantiate declarations through GlobalInit/EvalInit).
    fn decls_kind_unit(&self) -> bool {
        matches!(self.ops.first(), Some(Op::GlobalInit | Op::EvalInit))
    }
}
