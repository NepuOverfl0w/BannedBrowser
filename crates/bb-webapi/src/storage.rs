//! Web storage (HTML §12.2: Storage, localStorage, sessionStorage) and `document.cookie`
//! (HTML §3.1.5). localStorage areas belong to the embedder (shared by the client's pages,
//! saved with the profile), or to the page when it keeps none. sessionStorage areas belong
//! to the top-level traversable, so they last across its navigations: the embedder keeps a
//! browser tab's, and a popup's navigable its own (a copy of its opener's to start with).
//! Both are by storage key. A change queues a `storage` event at the page's other windows
//! that share the area (not at other tabs' pages yet). Storage objects are legacy platform
//! objects: their keys are named properties (the hooks in collections.rs).

use std::rc::Rc;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::object::PropDesc;
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, op};

/// HTML §12.2.1: an area holds at most this many UTF-16 code units of keys and values.
const QUOTA: usize = 5_000_000;

fn is_local(id: u64) -> bool {
    id == 0
}

/// A storage area: its keys and values in insertion order.
pub type Area = Vec<(String, String)>;

/// The top-level window of `h`'s tree (None: `h` itself).
fn top(h: &Host) -> Option<Rc<Host>> {
    crate::frames::parent_of(h).map(|(p, _)| crate::frames::top_of(&p))
}

/// The storage key of `h`'s areas (Storage §4.2): its origin, with the top-level origin for
/// a frame of another site. Pages from files share one; other opaque origins are alone.
fn key(h: &Host) -> String {
    let own = crate::frames::origin(h);
    let name = if h.url.borrow().scheme() == "file" { "file://".to_string() } else { own.unique() };
    let Some(top) = top(h) else { return name };
    let outer = crate::frames::origin(&top);
    if own.same(&outer) {
        return name;
    }
    let outer = outer.unique();
    match (bb_url::Url::parse(&name), bb_url::Url::parse(&outer)) {
        (Ok(a), Ok(b)) if h.embedder.same_site(&a, &b) => name,
        _ => format!("{name} {outer}"),
    }
}

/// Run `f` on the session storage of `h`'s top-level traversable: the embedder's, for a
/// browser tab, else (None) the navigable's.
fn session<T>(h: &Host, f: impl FnOnce(&Host, Option<&dyn Embedder>) -> T) -> T {
    let top = top(h);
    let top = top.as_deref().unwrap_or(h);
    let tab = !top.frames.borrow().nav.auxiliary.get() && top.embedder.has_session_storage();
    f(top, tab.then_some(&*top.embedder))
}

/// Run `f` on `h`'s area in place: its result, and whether it changed the area (an area can
/// hold megabytes, so it isn't copied out and back). `f` mustn't use storage itself.
fn with_area<T>(h: &Host, local: bool, f: impl FnOnce(&mut Area) -> (T, bool)) -> Option<T> {
    let (mut f, mut out) = (Some(f), None);
    let mut visit = |a: &mut Area| {
        let Some(f) = f.take() else { return false };
        let (value, changed) = f(a);
        out = Some(value);
        changed
    };
    if local && h.embedder.has_storage() {
        h.embedder.with_storage_area(&mut visit);
    } else if local {
        visit(h.local_areas.borrow_mut().entry(key(h)).or_default());
    } else {
        let key = key(h);
        session(h, |top, tab| match tab {
            Some(e) => e.with_session_area(&key, &mut visit),
            None => {
                let nav = top.frames.borrow().nav.clone();
                visit(nav.session.borrow_mut().entry(key).or_default());
            }
        });
    }
    out
}

/// Read `h`'s area.
fn read<T: Default>(h: &Host, local: bool, f: impl FnOnce(&Area) -> T) -> T {
    with_area(h, local, |a| (f(a), false)).unwrap_or_default()
}

/// An item's value.
pub fn get_item(h: &Host, local: bool, k: &str) -> Option<String> {
    read(h, local, |a| a.iter().find(|x| x.0 == k).map(|x| x.1.clone()))
}

/// Whether `a` stays within the quota with item `k` set to `v`.
fn fits(a: &Area, k: &str, v: &str) -> bool {
    // A string is never longer in UTF-16 code units than in bytes, so most areas needn't
    // be counted exactly.
    let sum = |len: fn(&str) -> usize| {
        a.iter().filter(|x| x.0 != k).map(|x| len(&x.0) + len(&x.1)).sum::<usize>() + len(k) + len(v)
    };
    sum(str::len) <= QUOTA || sum(utf16_len) <= QUOTA
}

/// HTML §7.3.1.4: a popup with an opener starts with a copy of its session storage.
pub fn copy_session(from: &Host, to: &crate::frames::Nav) {
    let areas = session(from, |top, tab| match tab {
        Some(e) => e.session_areas(),
        None => {
            let nav = top.frames.borrow().nav.clone();
            let areas = nav.session.borrow();
            areas.iter().map(|(k, a)| (k.clone(), a.clone())).collect()
        }
    });
    to.session.borrow_mut().extend(areas);
}

/// A change of a storage area, as its `storage` event tells it (`key` None: cleared).
pub struct Change {
    local: bool,
    key: Option<String>,
    old: Option<String>,
    new: Option<String>,
    url: String,
}

/// HTML §12.2.1 "broadcast": queue a `storage` event at each other window of the page that
/// shares the area (for sessionStorage, in the same top-level traversable).
fn broadcast(h: &Host, local: bool, key_name: Option<&str>, old: Option<String>, new: Option<&str>) {
    let nav_of = |w: &Host| session(w, |top, _| top.frames.borrow().nav.id);
    let (own_key, own_nav) = (key(h), nav_of(h));
    for w in crate::frames::family(h) {
        if std::ptr::eq(&*w, h) || key(&w) != own_key || (!local && nav_of(&w) != own_nav) {
            continue;
        }
        let change = Change {
            local,
            key: key_name.map(str::to_string),
            old: old.clone(),
            new: new.map(str::to_string),
            url: h.url.borrow().href(),
        };
        w.tasks.borrow_mut().push_back(Task::Storage(Box::new(change)));
    }
}

/// Fire the `storage` event of `change` at window `h`.
pub fn fire(vm: &mut Vm, h: &Rc<Host>, change: Change) -> JsResult<()> {
    let Some(g) = h.window.get() else { return Ok(()) };
    let area = storage_object(vm, change.local)?;
    let e = crate::events::trusted_event(vm, h, C::StorageEvent, "storage", false, false);
    let text = |s: &Option<String>| s.as_deref().map_or(Value::Null, js);
    crate::events::set_field(vm, e, "key", text(&change.key));
    crate::events::set_field(vm, e, "oldValue", text(&change.old));
    crate::events::set_field(vm, e, "newValue", text(&change.new));
    crate::events::set_field(vm, e, "url", js(&change.url));
    crate::events::set_field(vm, e, "storageArea", area);
    crate::events::dispatch(vm, h, e, Value::Object(g)).map(|_| ())
}

/// The Storage object (`id`: 0 local, 1 session), made once.
fn storage_object(vm: &mut Vm, local: bool) -> JsResult<Value> {
    let h = host(vm)?;
    // Storage §4.2: an opaque origin has no storage key. file: pages get theirs, like in the
    // major engines, and so do an embedder's about: pages.
    let opaque = matches!(crate::frames::origin(&h), crate::frames::FrameOrigin::Opaque(_));
    let local_page = matches!(h.url.borrow().scheme(), "file" | "about")
        && !crate::sandbox::has(&h, crate::sandbox::ORIGIN);
    if opaque && !local_page {
        return crate::exception::throw(vm, "SecurityError", "an opaque origin has no storage");
    }
    let key = if local { "localStorage" } else { "sessionStorage" };
    if let Some(o) = h.misc.borrow().get(key) {
        return Ok(Value::Object(*o));
    }
    let o = vm.new_host_object(Some(h.proto(C::Storage)), C::Storage as u32, if local { 0 } else { 1 }, true);
    h.misc.borrow_mut().insert(key, o);
    Ok(Value::Object(o))
}

fn this_area(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, bool)> {
    let (_, id) = this_of(vm, &c.this, C::Storage)?;
    Ok((host(vm)?, is_local(id)))
}

pub fn set_item(vm: &mut Vm, h: &Host, local: bool, k: &str, v: &str) -> JsResult<()> {
    enum Set {
        Same,
        Full,
        Done(Option<String>),
    }
    let set = with_area(h, local, |a| {
        let at = a.iter().position(|x| x.0 == k);
        if at.is_some_and(|i| a[i].1 == v) {
            return (Set::Same, false);
        }
        if !fits(a, k, v) {
            return (Set::Full, false);
        }
        let old = match at {
            Some(i) => Some(std::mem::replace(&mut a[i].1, v.to_string())),
            None => {
                a.push((k.to_string(), v.to_string()));
                None
            }
        };
        (Set::Done(old), true)
    });
    match set {
        Some(Set::Full) => throw(vm, "QuotaExceededError", "the storage quota is exceeded"),
        Some(Set::Done(old)) => {
            broadcast(h, local, Some(k), old, Some(v));
            Ok(())
        }
        Some(Set::Same) | None => Ok(()),
    }
}

/// Remove an item; whether there was one.
pub fn remove_item(h: &Host, local: bool, k: &str) -> bool {
    let old = with_area(h, local, |a| {
        let old = a.iter().position(|x| x.0 == k).map(|i| a.remove(i).1);
        let changed = old.is_some();
        (old, changed)
    });
    let Some(old) = old.flatten() else { return false };
    broadcast(h, local, Some(k), Some(old), None);
    true
}

pub fn setup_storage(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, l) = this_area(vm, &c)?;
            Ok(Value::Number(read(&h, l, Vec::len) as f64))
        },
        None,
    );
    op(vm, proto, "key", 1, |vm, c| {
        let i = to_ulong(vm, &c.arg(0))?;
        let (h, l) = this_area(vm, &c)?;
        let k = read(&h, l, |a| a.get(i as usize).map(|x| x.0.clone()));
        Ok(k.map_or(Value::Null, |k| js(&k)))
    });
    op(vm, proto, "getItem", 1, |vm, c| {
        let k = rstr(vm, &c.arg(0))?;
        let (h, l) = this_area(vm, &c)?;
        Ok(get_item(&h, l, &k).map_or(Value::Null, |v| js(&v)))
    });
    op(vm, proto, "setItem", 2, |vm, c| {
        let k = rstr(vm, &c.arg(0))?;
        let v = rstr(vm, &c.arg(1))?;
        let (h, l) = this_area(vm, &c)?;
        set_item(vm, &h, l, &k, &v)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "removeItem", 1, |vm, c| {
        let k = rstr(vm, &c.arg(0))?;
        let (h, l) = this_area(vm, &c)?;
        remove_item(&h, l, &k);
        Ok(Value::Undefined)
    });
    op(vm, proto, "clear", 0, |vm, c| {
        let (h, l) = this_area(vm, &c)?;
        let had = with_area(&h, l, |a| {
            let had = !a.is_empty();
            a.clear();
            (had, had)
        });
        if had == Some(true) {
            broadcast(&h, l, None, None, None);
        }
        Ok(Value::Undefined)
    });
}

/// The named properties of a Storage object, for the exotic hooks: their names, and one's
/// value.
pub fn names(h: &Host, id: u64) -> Vec<String> {
    read(h, is_local(id), |a| a.iter().map(|x| x.0.clone()).collect())
}

pub fn named(h: &Host, id: u64, name: &str) -> Option<String> {
    get_item(h, is_local(id), name)
}

pub fn define(vm: &mut Vm, h: &Host, id: u64, k: &PropKey, d: &PropDesc) -> JsResult<Option<bool>> {
    if matches!(k, PropKey::Sym(_)) {
        return Ok(None);
    }
    if d.get.is_some() || d.set.is_some() {
        return Ok(Some(false));
    }
    let v = match &d.value {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Some(false)),
    };
    set_item(vm, h, is_local(id), &k.display(), &v)?;
    Ok(Some(true))
}

pub fn delete(h: &Host, id: u64, k: &PropKey) -> JsResult<Option<bool>> {
    if matches!(k, PropKey::Sym(_)) {
        return Ok(None);
    }
    Ok(remove_item(h, is_local(id), &k.display()).then_some(true))
}

pub fn install(vm: &mut Vm, g: ObjRef) {
    attr(vm, g, "localStorage", |vm, _| storage_object(vm, true), None);
    attr(vm, g, "sessionStorage", |vm, _| storage_object(vm, false), None);
}

/// HTML §3.1.5: `document.cookie` throws in a document sandboxed into an opaque origin.
fn cookies_allowed(vm: &mut Vm, h: &Host) -> JsResult<()> {
    if crate::sandbox::has(h, crate::sandbox::ORIGIN) {
        return crate::exception::throw(vm, "SecurityError", "a sandboxed document has no cookies");
    }
    Ok(())
}

/// document.cookie (HTML §3.1.5): the embedder's cookie jar, as a non-HTTP API.
pub fn setup_document_cookie(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "cookie",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            if n.doc != h.main() {
                return Ok(js(""));
            }
            cookies_allowed(vm, &h)?;
            Ok(js(&h.embedder.cookie()))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            if n.doc == h.main() {
                cookies_allowed(vm, &h)?;
                h.embedder.set_cookie(&v);
            }
            Ok(Value::Undefined)
        }),
    );
}
