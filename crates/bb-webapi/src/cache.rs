//! The Cache API (W3C Service Workers §5: Cache §5.4, CacheStorage §5.5).
//!
//! Caches live in a process-wide store by storage key (the global's origin plus the
//! embedder's storage partition, like service worker registrations) and name. Each named
//! cache is a request response list with an id; Cache objects refer to the list by id, so
//! one keeps working after `caches.delete()` removes its name (§5.5.5). Responses are
//! stored whole: bodies are read to their end when they go in. The store is not kept
//! across restarts.
//!
//! Every operation settles its promise in a queued task, after its work is done (the
//! spec's parallel steps, then a task). `put()` and `addAll()` are Batch Cache Operations:
//! their entries go in together, replacing the entries their requests match.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::realm::native_with;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::host::{dict_get, host, js, rstr, this_of, Host, Task};
use crate::idl::{callee_slots, op};
use crate::net::{ResponseSnapshot, Snapshot};

type R = JsResult<Value>;

/// A cached request: what Request Matches Cached Item compares.
#[derive(Clone, Debug)]
struct CachedRequest {
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    mode: String,
}

type Entry = (CachedRequest, ResponseSnapshot);

#[derive(Default)]
struct Store {
    /// Each storage key's named caches, in creation order: (name, list id).
    names: HashMap<String, Vec<(String, u64)>>,
    /// Request response lists by id.
    lists: HashMap<u64, Vec<Entry>>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn with_store<T>(f: impl FnOnce(&mut Store) -> T) -> T {
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Store::default))
}

/// The CacheQueryOptions dictionary (§5.4).
#[derive(Default, Clone, Copy)]
struct Options {
    ignore_search: bool,
    ignore_method: bool,
    ignore_vary: bool,
}

fn options(vm: &mut Vm, v: &Value) -> JsResult<Options> {
    if !v.is_nullish() && !matches!(v, Value::Object(_)) {
        return vm.type_error("CacheQueryOptions must be a dictionary");
    }
    // WebIDL dictionary members in lexicographic order.
    let mut member = |name: &'static str| -> JsResult<bool> {
        let x = dict_get(vm, v, name)?;
        Ok(vm.to_boolean(&x))
    };
    let ignore_method = member("ignoreMethod")?;
    let ignore_search = member("ignoreSearch")?;
    let ignore_vary = member("ignoreVary")?;
    Ok(Options { ignore_search, ignore_method, ignore_vary })
}

/// A header's combined value in a header list (Fetch §2.2.2 "get").
fn header(list: &[(String, String)], name: &str) -> Option<String> {
    let values: Vec<&str> =
        list.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// A URL serialized with its fragment excluded, and its query too with `ignore_search`.
fn compared(url: &str, ignore_search: bool) -> &str {
    let url = url.split('#').next().unwrap_or(url);
    if ignore_search {
        url.split('?').next().unwrap_or(url)
    } else {
        url
    }
}

/// §5.4 Request Matches Cached Item.
fn matches(q: &CachedRequest, req: &CachedRequest, resp: Option<&ResponseSnapshot>, o: Options) -> bool {
    if !o.ignore_method && q.method != "GET" {
        return false;
    }
    if compared(&q.url, o.ignore_search) != compared(&req.url, o.ignore_search) {
        return false;
    }
    let Some(resp) = resp else { return true };
    // The Vary header is read from the response's header list, which an opaque (or
    // opaque-redirect) response hides; its stored internal headers don't count.
    if o.ignore_vary || matches!(resp.ty.as_str(), "opaque" | "opaqueredirect") {
        return true;
    }
    let Some(vary) = header(&resp.headers, "vary") else { return true };
    for field in vary.split(',').map(str::trim).filter(|f| !f.is_empty()) {
        if field == "*" || header(&q.headers, field) != header(&req.headers, field) {
            return false;
        }
    }
    true
}

/// §5.4 Query Cache: the indexes of the matching entries, in order.
fn query(list: &[Entry], q: &CachedRequest, o: Options) -> Vec<usize> {
    list.iter()
        .enumerate()
        .filter(|(_, (req, resp))| matches(q, req, Some(resp), o))
        .map(|(i, _)| i)
        .collect()
}

/// Handle Fetch's "cache" router source: the first response, in creation order of the storage
/// key's caches (only the one named `cache_name` when given), whose request matches the
/// request (Query Cache with default options).
pub(crate) fn router_lookup(
    key: &str,
    cache_name: Option<&str>,
    url: &Url,
    method: &str,
    headers: &[(String, String)],
    mode: &str,
) -> Option<ResponseSnapshot> {
    let q = CachedRequest {
        url: url.href(),
        method: method.to_string(),
        headers: headers.to_vec(),
        mode: mode.into(),
    };
    with_store(|s| {
        let caches = s.names.get(key)?;
        for (name, id) in caches {
            if cache_name.is_some_and(|n| n != name) {
                continue;
            }
            let found = s.lists.get(id).and_then(|list| {
                list.iter()
                    .find(|(req, resp)| matches(&q, req, Some(resp), Options::default()))
                    .map(|e| e.1.clone())
            });
            if found.is_some() {
                return found;
            }
        }
        None
    })
}

fn vary_star(headers: &[(String, String)]) -> bool {
    header(headers, "vary").is_some_and(|v| v.split(',').any(|f| f.trim() == "*"))
}

// ---- promises ----

fn new_promise(vm: &mut Vm) -> (ObjRef, Value, Value) {
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.create_resolving_functions(p);
    (p, resolve, reject)
}

/// Call `f(v)` in a queued task.
fn later(h: &Host, f: Value, v: Value) {
    h.tasks.borrow_mut().push_back(Task::Call(f, Value::Undefined, vec![v]));
}

/// A promise resolved with `v` in a queued task.
fn resolve_later(vm: &mut Vm, h: &Host, v: Value) -> R {
    let (p, resolve, _) = new_promise(vm);
    later(h, resolve, v);
    Ok(Value::Object(p))
}

/// A promise rejected with a TypeError in a queued task.
fn reject_later(vm: &mut Vm, h: &Host, msg: &str) -> R {
    let (p, _, reject) = new_promise(vm);
    let e = vm.error(bb_js::vm::ErrorKind::Type, msg);
    later(h, reject, e);
    Ok(Value::Object(p))
}

/// WebIDL §3.7.6: too few arguments is a TypeError (a rejection, for these operations).
fn required(vm: &mut Vm, c: &NativeCall, n: usize, what: &str) -> JsResult<()> {
    if c.args.len() < n {
        return vm.type_error(&format!("{what} needs {n} argument{}", if n == 1 { "" } else { "s" }));
    }
    Ok(())
}

/// WebIDL: an operation returning a promise rejects it instead of throwing.
fn promised(vm: &mut Vm, f: impl FnOnce(&mut Vm) -> R) -> R {
    match f(vm) {
        Ok(v) => Ok(v),
        Err(e) if vm.terminated => Err(e),
        Err(e) => {
            let (p, _, reject) = new_promise(vm);
            vm.call(&reject, Value::Undefined, vec![e])?;
            Ok(Value::Object(p))
        }
    }
}

// ---- requests and responses ----

/// RequestInfo as a Request object: a string goes through the Request constructor.
fn to_request(vm: &mut Vm, h: &Host, v: &Value) -> JsResult<ObjRef> {
    if let Some(o) = crate::net::as_request(vm, v) {
        return Ok(o);
    }
    match vm.construct(h.ctor(C::Request), vec![v.clone()], None)? {
        Value::Object(o) => Ok(o),
        _ => vm.type_error("not a Request"),
    }
}

fn cached_request(vm: &mut Vm, o: ObjRef) -> JsResult<CachedRequest> {
    let (url, method, headers, mode) = crate::net::request_parts(vm, o)?;
    Ok(CachedRequest { url, method, headers, mode })
}

fn request_object(vm: &mut Vm, h: &Host, r: &CachedRequest) -> Value {
    let Ok(url) = Url::parse(&r.url) else { return Value::Undefined };
    let req = crate::net::HttpRequest {
        method: r.method.clone(),
        url,
        headers: r.headers.clone(),
        body: None,
        credentials: crate::net::Credentials::Omit,
        allowed_origin: None,
        redirect: crate::net::RedirectMode::Follow,
        cache: crate::net::CacheMode::Default,
        referrer: None,
        referrer_policy: String::new(),
        keepalive: false,
        site_for_cookies: None,
    };
    Value::Object(crate::net::request_object(vm, h, &req, &r.mode, "", ""))
}

// ---- the global's `caches` and CacheStorage (§5.5) ----

/// `caches` (§5.5 [SecureContext]): installed on secure globals only.
pub fn install(vm: &mut Vm, g: ObjRef) {
    let Ok(h) = host(vm) else { return };
    let secure = {
        let u = h.url.borrow();
        crate::service_worker::potentially_trustworthy(&u) || matches!(u.scheme(), "about" | "blob")
    };
    if !secure {
        return;
    }
    crate::idl::attr(
        vm,
        g,
        "caches",
        |vm, _| {
            let h = host(vm)?;
            if let Some(o) = *h.caches.borrow() {
                return Ok(Value::Object(o));
            }
            let o = vm.new_host_object(Some(h.proto(C::CacheStorage)), C::CacheStorage as u32, 0, false);
            *h.caches.borrow_mut() = Some(o);
            Ok(Value::Object(o))
        },
        None,
    );
}

/// The storage key of window or worker `h`'s caches, or a SecurityError: an opaque origin has
/// none (Storage §4.2).
fn storage_key(vm: &mut Vm, h: &Host) -> JsResult<String> {
    if matches!(crate::frames::origin(h), crate::frames::FrameOrigin::Opaque(_)) {
        return crate::exception::throw(vm, "SecurityError", "an opaque origin has no caches");
    }
    Ok(crate::service_worker::storage_key_of(h))
}

fn cache_object(vm: &mut Vm, h: &Host, id: u64) -> Value {
    let o = vm.new_host_object(Some(h.proto(C::Cache)), C::Cache as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![Value::Number(id as f64)];
    }
    Value::Object(o)
}

fn named(key: &str, name: &str) -> Option<u64> {
    with_store(|s| s.names.get(key).and_then(|l| l.iter().find(|(n, _)| n == name).map(|x| x.1)))
}

pub fn setup_cache_storage(vm: &mut Vm, proto: ObjRef) {
    // §5.5.1 match(request, options): the first match in the named cache, or in each.
    op(vm, proto, "match", 1, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 1, "CacheStorage.match()")?;
            this_of(vm, &c.this, C::CacheStorage)?;
            let h = host(vm)?;
            let r = to_request(vm, &h, &c.arg(0))?;
            let q = cached_request(vm, r)?;
            let opts = options(vm, &c.arg(1))?;
            let cache_name = match dict_get(vm, &c.arg(1), "cacheName")? {
                Value::Undefined => None,
                v => Some(rstr(vm, &v)?),
            };
            let key = storage_key(vm, &h)?;
            let ids: Vec<u64> = match cache_name {
                Some(n) => named(&key, &n).into_iter().collect(),
                None => with_store(|s| {
                    s.names.get(&key).map(|l| l.iter().map(|x| x.1).collect()).unwrap_or_default()
                }),
            };
            let found = with_store(|s| {
                ids.iter().find_map(|id| {
                    let list = s.lists.get(id)?;
                    query(list, &q, opts).first().map(|&i| list[i].1.clone())
                })
            });
            let v = match found {
                Some(resp) => Value::Object(crate::net::response_from_snapshot(vm, &h, &resp)),
                None => Value::Undefined,
            };
            resolve_later(vm, &h, v)
        })
    });
    // §5.5.2 has(cacheName).
    op(vm, proto, "has", 1, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 1, "CacheStorage.has()")?;
            this_of(vm, &c.this, C::CacheStorage)?;
            let h = host(vm)?;
            let name = rstr(vm, &c.arg(0))?;
            let found = named(&storage_key(vm, &h)?, &name).is_some();
            resolve_later(vm, &h, Value::Bool(found))
        })
    });
    // §5.5.3 open(cacheName): the named cache, created if missing; a new Cache object.
    op(vm, proto, "open", 1, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 1, "CacheStorage.open()")?;
            this_of(vm, &c.this, C::CacheStorage)?;
            let h = host(vm)?;
            let name = rstr(vm, &c.arg(0))?;
            let key = storage_key(vm, &h)?;
            let id = with_store(|s| {
                let l = s.names.entry(key).or_default();
                if let Some((_, id)) = l.iter().find(|(n, _)| *n == name) {
                    return *id;
                }
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                l.push((name, id));
                s.lists.insert(id, Vec::new());
                id
            });
            let cache = cache_object(vm, &h, id);
            resolve_later(vm, &h, cache)
        })
    });
    // §5.5.4 delete(cacheName): forget the name (Cache objects keep their list).
    op(vm, proto, "delete", 1, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 1, "CacheStorage.delete()")?;
            this_of(vm, &c.this, C::CacheStorage)?;
            let h = host(vm)?;
            let name = rstr(vm, &c.arg(0))?;
            let key = storage_key(vm, &h)?;
            let removed = with_store(|s| {
                let Some(l) = s.names.get_mut(&key) else { return false };
                let before = l.len();
                l.retain(|(n, _)| *n != name);
                l.len() != before
            });
            resolve_later(vm, &h, Value::Bool(removed))
        })
    });
    // §5.5.5 keys(): the cache names, in creation order.
    op(vm, proto, "keys", 0, |vm, c| {
        promised(vm, |vm| {
            this_of(vm, &c.this, C::CacheStorage)?;
            let h = host(vm)?;
            let key = storage_key(vm, &h)?;
            let names: Vec<String> = with_store(|s| {
                s.names.get(&key).map(|l| l.iter().map(|x| x.0.clone()).collect()).unwrap_or_default()
            });
            let values: Vec<Value> = names.iter().map(|n| js(n)).collect();
            let a = vm.new_array(values);
            resolve_later(vm, &h, Value::Object(a))
        })
    });
}

// ---- Cache (§5.4) ----

fn list_id(vm: &mut Vm, this: &Value) -> JsResult<u64> {
    this_of(vm, this, C::Cache)?;
    let Value::Object(o) = this else { return vm.type_error("not a Cache") };
    match vm.host_obj(*o).and_then(|h| h.slots.first().cloned()) {
        Some(Value::Number(n)) => Ok(n as u64),
        _ => vm.type_error("not a Cache"),
    }
}

/// The responses matchAll() would give (`None`: the request isn't GET and the method
/// isn't ignored).
fn match_all(
    vm: &mut Vm,
    h: &Host,
    id: u64,
    request: &Value,
    opts: &Value,
) -> JsResult<Vec<ResponseSnapshot>> {
    let q = match request {
        Value::Undefined => None,
        v => {
            let r = to_request(vm, h, v)?;
            Some(cached_request(vm, r)?)
        }
    };
    let o = options(vm, opts)?;
    Ok(with_store(|s| {
        let Some(list) = s.lists.get(&id) else { return Vec::new() };
        match &q {
            None => list.iter().map(|e| e.1.clone()).collect(),
            Some(q) => query(list, q, o).into_iter().map(|i| list[i].1.clone()).collect(),
        }
    }))
}

pub fn setup_cache(vm: &mut Vm, proto: ObjRef) {
    // §5.4.2 match(request, options).
    op(vm, proto, "match", 1, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 1, "Cache.match()")?;
            let id = list_id(vm, &c.this)?;
            let h = host(vm)?;
            let found = match_all(vm, &h, id, &c.arg(0), &c.arg(1))?;
            let v = match found.first() {
                Some(r) => Value::Object(crate::net::response_from_snapshot(vm, &h, r)),
                None => Value::Undefined,
            };
            resolve_later(vm, &h, v)
        })
    });
    // §5.4.3 matchAll(request, options).
    op(vm, proto, "matchAll", 0, |vm, c| {
        promised(vm, |vm| {
            let id = list_id(vm, &c.this)?;
            let h = host(vm)?;
            let found = match_all(vm, &h, id, &c.arg(0), &c.arg(1))?;
            let values: Vec<Value> =
                found.iter().map(|r| Value::Object(crate::net::response_from_snapshot(vm, &h, r))).collect();
            let a = vm.new_array(values);
            resolve_later(vm, &h, Value::Object(a))
        })
    });
    // §5.4.4 add(request): addAll([request]).
    op(vm, proto, "add", 1, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 1, "Cache.add()")?;
            let id = list_id(vm, &c.this)?;
            let h = host(vm)?;
            add_all(vm, &h, c.callee, id, vec![c.arg(0)])
        })
    });
    // §5.4.5 addAll(requests).
    op(vm, proto, "addAll", 1, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 1, "Cache.addAll()")?;
            let id = list_id(vm, &c.this)?;
            let h = host(vm)?;
            let requests = vm.iterate_to_vec(&c.arg(0))?;
            add_all(vm, &h, c.callee, id, requests)
        })
    });
    // §5.4.6 put(request, response).
    op(vm, proto, "put", 2, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 2, "Cache.put()")?;
            let id = list_id(vm, &c.this)?;
            let h = host(vm)?;
            let r = match crate::net::as_request(vm, &c.arg(0)) {
                Some(o) => {
                    let q = cached_request(vm, o)?;
                    if q.method != "GET" {
                        return reject_later(vm, &h, "Cache.put() only takes GET requests");
                    }
                    q
                }
                None => {
                    let o = to_request(vm, &h, &c.arg(0))?;
                    cached_request(vm, o)?
                }
            };
            if !(r.url.starts_with("http:") || r.url.starts_with("https:")) {
                return reject_later(vm, &h, "Cache.put() only takes http(s) requests");
            }
            let Some(resp) = crate::net::as_response(vm, &c.arg(1)) else {
                return vm.type_error("Cache.put() needs a Response");
            };
            let (p, resolve, reject) = new_promise(vm);
            let batch = new_batch(id, vec![r], false);
            let state = batch_state(vm, resolve, reject, batch);
            item_response(vm, &h, &state, 0, &Value::Object(resp))?;
            Ok(Value::Object(p))
        })
    });
    // §5.4.7 delete(request, options).
    op(vm, proto, "delete", 1, |vm, c| {
        promised(vm, |vm| {
            required(vm, &c, 1, "Cache.delete()")?;
            let id = list_id(vm, &c.this)?;
            let h = host(vm)?;
            let r = to_request(vm, &h, &c.arg(0))?;
            let q = cached_request(vm, r)?;
            let o = options(vm, &c.arg(1))?;
            let removed = with_store(|s| {
                let Some(list) = s.lists.get_mut(&id) else { return false };
                let hits = query(list, &q, o);
                for i in hits.iter().rev() {
                    list.remove(*i);
                }
                !hits.is_empty()
            });
            resolve_later(vm, &h, Value::Bool(removed))
        })
    });
    // §5.4.8 keys(request, options): the matching entries' requests.
    op(vm, proto, "keys", 0, |vm, c| {
        promised(vm, |vm| {
            let id = list_id(vm, &c.this)?;
            let h = host(vm)?;
            let q = match c.arg(0) {
                Value::Undefined => None,
                v => {
                    let r = to_request(vm, &h, &v)?;
                    Some(cached_request(vm, r)?)
                }
            };
            let o = options(vm, &c.arg(1))?;
            let requests: Vec<CachedRequest> = with_store(|s| {
                let Some(list) = s.lists.get(&id) else { return Vec::new() };
                match &q {
                    None => list.iter().map(|e| e.0.clone()).collect(),
                    Some(q) => query(list, q, o).into_iter().map(|i| list[i].0.clone()).collect(),
                }
            });
            let values: Vec<Value> = requests.iter().map(|r| request_object(vm, &h, r)).collect();
            let a = vm.new_array(values);
            resolve_later(vm, &h, Value::Object(a))
        })
    });
}

// ---- batches: put() and addAll() ----

/// A batch's progress: its requests and the responses read so far.
struct Batch {
    list: u64,
    requests: Vec<CachedRequest>,
    responses: Vec<Option<ResponseSnapshot>>,
    /// Responses whose stream body is being read.
    reading: HashMap<usize, ResponseSnapshot>,
    /// addAll(): responses must be ok (Fetch "ok status") and not errors.
    fetched: bool,
}

thread_local! {
    static BATCHES: RefCell<HashMap<u64, Batch>> = RefCell::new(HashMap::new());
}

fn new_batch(list: u64, requests: Vec<CachedRequest>, fetched: bool) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let n = requests.len();
    let b = Batch { list, requests, responses: vec![None; n], reading: HashMap::new(), fetched };
    BATCHES.with(|m| m.borrow_mut().insert(id, b));
    id
}

/// What the batch's continuations hold: [resolve, reject, batch id].
fn batch_state(vm: &mut Vm, resolve: Value, reject: Value, batch: u64) -> Value {
    Value::Object(vm.new_array(vec![resolve, reject, Value::Number(batch as f64)]))
}

fn state_parts(vm: &mut Vm, state: &Value) -> JsResult<(Value, Value, u64)> {
    let Value::Object(a) = state else { return vm.type_error("no batch") };
    let a = *a;
    let resolve = vm.get(a, &bb_js::vm::PropKey::Index(0))?;
    let reject = vm.get(a, &bb_js::vm::PropKey::Index(1))?;
    let id = match vm.get(a, &bb_js::vm::PropKey::Index(2))? {
        Value::Number(n) => n as u64,
        _ => 0,
    };
    Ok((resolve, reject, id))
}

/// Fail the batch once, with `reason`.
fn fail(vm: &mut Vm, h: &Host, state: &Value, reason: Value) -> JsResult<()> {
    let (_, reject, id) = state_parts(vm, state)?;
    // Only the first failure settles it: the batch is gone for the others.
    let first = BATCHES.with(|m| m.borrow_mut().remove(&id).is_some());
    if first {
        later(h, reject, reason);
    }
    Ok(())
}

fn fail_type(vm: &mut Vm, h: &Host, state: &Value, msg: &str) -> JsResult<()> {
    let e = vm.error(bb_js::vm::ErrorKind::Type, msg);
    fail(vm, h, state, e)
}

/// addAll(): check each request, fetch them all, and store the responses together.
fn add_all(vm: &mut Vm, h: &Host, callee: ObjRef, list: u64, inputs: Vec<Value>) -> R {
    let mut objects = Vec::new();
    let mut requests = Vec::new();
    for v in &inputs {
        let o = to_request(vm, h, v)?;
        let r = cached_request(vm, o)?;
        if !(r.url.starts_with("http:") || r.url.starts_with("https:")) || r.method != "GET" {
            return reject_later(vm, h, "Cache.addAll() only takes http(s) GET requests");
        }
        objects.push(o);
        requests.push(r);
    }
    let (p, resolve, reject) = new_promise(vm);
    let batch = new_batch(list, requests, true);
    let state = batch_state(vm, resolve, reject, batch);
    if objects.is_empty() {
        commit(vm, h, &state)?;
        return Ok(Value::Object(p));
    }
    for (i, o) in objects.into_iter().enumerate() {
        // The fetch algorithm itself, not the global's (possibly replaced) fetch().
        let call =
            NativeCall { callee, this: Value::Undefined, args: vec![Value::Object(o)], new_target: None };
        let fetched = crate::net::fetch(vm, call)?;
        let ok =
            native_with(vm, "", 1, fetched_response, false, vec![state.clone(), Value::Number(i as f64)]);
        let err = native_with(vm, "", 1, fetch_failed, false, vec![state.clone()]);
        if let Value::Object(fp) = fetched {
            vm.perform_then(fp, Value::Object(ok), Value::Object(err), None);
        }
    }
    Ok(Value::Object(p))
}

fn continuation_parts(vm: &Vm, c: &NativeCall) -> (Value, usize) {
    let s = callee_slots(vm, c.callee);
    let index = match s.get(1) {
        Some(Value::Number(n)) => *n as usize,
        _ => 0,
    };
    (s.first().cloned().unwrap_or_default(), index)
}

fn fetched_response(vm: &mut Vm, c: NativeCall) -> R {
    let (state, index) = continuation_parts(vm, &c);
    let h = host(vm)?;
    item_response(vm, &h, &state, index, &c.arg(0))?;
    Ok(Value::Undefined)
}

fn fetch_failed(vm: &mut Vm, c: NativeCall) -> R {
    let (state, _) = continuation_parts(vm, &c);
    let h = host(vm)?;
    fail(vm, &h, &state, c.arg(0))?;
    Ok(Value::Undefined)
}

/// A batch item's response arrived: check it and read it.
fn item_response(vm: &mut Vm, h: &Host, state: &Value, index: usize, response: &Value) -> JsResult<()> {
    let (_, _, id) = state_parts(vm, state)?;
    let Some(fetched) = BATCHES.with(|m| m.borrow().get(&id).map(|b| b.fetched)) else { return Ok(()) };
    let Some(o) = crate::net::as_response(vm, response) else {
        return fail_type(vm, h, state, "not a Response");
    };
    // §5.4.5 addAll step 5.5 / §5.4.6 put steps 5–8, before the body is read.
    let check = |head: &ResponseSnapshot| {
        if fetched && (head.ty == "error" || !(200..300).contains(&head.status)) {
            return Err("Cache.addAll() got a response that isn't ok".to_string());
        }
        if head.status == 206 {
            return Err("the Cache API doesn't store partial (206) responses".into());
        }
        if vary_star(&head.headers) {
            return Err("the Cache API doesn't store responses that vary on *".into());
        }
        Ok(())
    };
    let snap = match crate::net::snapshot_response(vm, o, check)? {
        Ok(s) => s,
        Err(msg) => return fail_type(vm, h, state, &msg),
    };
    match snap {
        Snapshot::Ready(s) => item_done(vm, h, state, index, s),
        Snapshot::Reading(s, Value::Object(all)) => {
            BATCHES.with(|m| {
                if let Some(b) = m.borrow_mut().get_mut(&id) {
                    b.reading.insert(index, s);
                }
            });
            let ok =
                native_with(vm, "", 1, body_read, false, vec![state.clone(), Value::Number(index as f64)]);
            let err = native_with(vm, "", 1, fetch_failed, false, vec![state.clone()]);
            vm.perform_then(all, Value::Object(ok), Value::Object(err), None);
            Ok(())
        }
        Snapshot::Reading(..) => fail_type(vm, h, state, "the body couldn't be read"),
    }
}

fn body_read(vm: &mut Vm, c: NativeCall) -> R {
    let (state, index) = continuation_parts(vm, &c);
    let h = host(vm)?;
    let (_, _, id) = state_parts(vm, &state)?;
    let head = BATCHES.with(|m| m.borrow_mut().get_mut(&id).and_then(|b| b.reading.remove(&index)));
    if let Some(mut s) = head {
        s.body = Some(crate::net::responded_body(vm, &c.arg(0)));
        item_done(vm, &h, &state, index, s)?;
    }
    Ok(Value::Undefined)
}

fn item_done(vm: &mut Vm, h: &Host, state: &Value, index: usize, s: ResponseSnapshot) -> JsResult<()> {
    let (_, _, id) = state_parts(vm, state)?;
    let complete = BATCHES.with(|m| {
        let mut m = m.borrow_mut();
        let Some(b) = m.get_mut(&id) else { return false };
        if let Some(slot) = b.responses.get_mut(index) {
            *slot = Some(s);
        }
        b.responses.iter().all(Option::is_some)
    });
    if complete {
        commit(vm, h, state)?;
    }
    Ok(())
}

/// §5.4 Batch Cache Operations for the batch's puts: each replaces the entries its
/// request matches; two requests of the batch matching each other is an InvalidStateError.
fn commit(vm: &mut Vm, h: &Host, state: &Value) -> JsResult<()> {
    let (resolve, reject, id) = state_parts(vm, state)?;
    let Some(b) = BATCHES.with(|m| m.borrow_mut().remove(&id)) else { return Ok(()) };
    let entries: Vec<Entry> = b.requests.into_iter().zip(b.responses.into_iter().flatten()).collect();
    let duplicate = entries
        .iter()
        .enumerate()
        .any(|(i, (req, _))| entries[..i].iter().any(|(r, s)| matches(req, r, Some(s), Options::default())));
    if duplicate {
        let e = crate::exception::make(vm, "InvalidStateError", "the batch has two matching requests");
        later(h, reject, e);
        return Ok(());
    }
    with_store(|s| {
        let list = s.lists.entry(b.list).or_default();
        for (req, resp) in entries {
            let hits = query(list, &req, Options::default());
            for i in hits.iter().rev() {
                list.remove(*i);
            }
            list.push((req, resp));
        }
    });
    later(h, resolve, Value::Undefined);
    Ok(())
}
