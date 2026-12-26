//! Session history for scripts: the History interface (HTML §7.2.4), session history entries
//! and the joint session history of a top-level traversable (HTML §7.4.1), fragment
//! navigation (HTML §7.4.2.3.3), and traversal (HTML §7.4.6).
//!
//! A top-level traversable's history is a list of steps. Each navigable in its tree (the
//! top-level one, and each frame's) keeps its entries, each made at a step:
//! - a frame navigation, `pushState()` or a fragment navigation adds a step, dropping the
//!   entries after the current one;
//! - a replacing navigation or `replaceState()` changes the navigable's current entry.
//!
//! A navigable shows its entry with the greatest step not past the current step.
//! Traversal moves the current step:
//! - a navigable whose entry is of the same document gets `popstate` (and `hashchange`);
//! - a frame whose entry is another document loads it again.
//!
//! `history.length` counts the steps. The browser keeps the tab's own history of top-level
//! documents; this one starts with the page's document.
//!
//! Not done yet:
//! - a top-level traversal across documents goes to the embedder (`Embedder::traverse_history`);
//! - the Navigation API;
//! - bfcache;
//! - scroll position restoration (`scrollRestoration` is kept, not applied).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bb_js::vm::clone::Serialized;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::exception::throw;
use crate::frames::{self, Nav};
use crate::host::*;
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// A session history entry (HTML §7.4.1.1).
#[derive(Clone)]
pub struct Entry {
    /// The step that made it.
    pub step: usize,
    pub url: Url,
    /// The classic history API state, serialized (None: null).
    pub state: Option<Rc<Serialized>>,
    /// The document it shows (`FrameState::doc_id`).
    pub doc: u64,
    /// The scroll restoration mode is "manual".
    pub manual_scroll: bool,
    /// The document itself, for one that isn't fetched again (a blob URL's or a `srcdoc`).
    pub document: Option<frames::BlobDocument>,
}

/// A top-level traversable's joint session history (HTML §7.4.1.2).
#[derive(Default)]
pub struct Joint {
    pub current: Cell<usize>,
    /// The number of steps.
    pub steps: Cell<usize>,
    /// The navigables of its tree, in the order they were made.
    pub navs: RefCell<Vec<Weak<Nav>>>,
}

/// How a navigation changes the session history (HTML §7.4.2.1 "history handling").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handling {
    Push,
    Replace,
    /// A traversal to the entry made at this step: its document loads again.
    Traverse(usize),
}

/// "The navigation must be a replace" (HTML §7.4.2.1): a navigation away from window `old`'s
/// document replaces its entry if that is the initial about:blank document.
pub fn handling_for(old: &Host, handling: Handling) -> Handling {
    match handling {
        Handling::Push if old.frames.borrow().initial_blank => Handling::Replace,
        h => h,
    }
}

/// Whether a navigation of window `t` to `url` that code of window `source` asks for, with the
/// history handling "auto", replaces the session history entry (HTML §7.4.2.2 "navigate"):
/// to the document's own URL, or away from the initial about:blank document.
pub fn auto_replaces(source: &Host, t: &Host, url: &Url) -> bool {
    t.frames.borrow().initial_blank || *t.url.borrow() == *url && frames::same_origin(source, t)
}

/// Whether a navigation of window `t` through its Location by code of window `source`
/// replaces the session history entry (HTML §7.2.4 "Location-object navigate"): while
/// the document isn't completely loaded, unless a user's input is behind it.
pub fn location_replaces(source: &Host, t: &Host) -> bool {
    !t.loading.completed.get() && !crate::auxiliary::has_transient(source)
}

/// The top-level traversable's navigable of window `h`.
fn top_nav(h: &Rc<Host>) -> Rc<Nav> {
    frames::top_of(h).frames.borrow().nav.clone()
}

fn joint(h: &Rc<Host>) -> Rc<Joint> {
    top_nav(h).joint.clone()
}

/// A navigable's entry at step `step`: its last entry made at or before it.
fn entry_at(nav: &Nav, step: usize) -> Option<usize> {
    nav.entries.borrow().iter().rposition(|e| e.step <= step)
}

/// Window `h`'s document, if a traversal to it shows it from memory.
fn document_of(h: &Host) -> Option<frames::BlobDocument> {
    h.frames.borrow().blob_document.as_ref().map(|(_, d)| d.clone())
}

/// Record window `h`'s document in its navigable's session history when the window is
/// made: a new navigable's first entry (at the current step), or the entry its navigation
/// replaced, pushed or traversed to.
pub fn document_shown(h: &Rc<Host>, handling: Handling) {
    let nav = h.frames.borrow().nav.clone();
    let joint = joint(h);
    let doc = h.frames.borrow().doc_id;
    let url = h.url.borrow().clone();
    let document = document_of(h);
    if nav.entries.borrow().is_empty() {
        let mut navs = joint.navs.borrow_mut();
        navs.retain(|n| n.strong_count() > 0);
        navs.push(Rc::downgrade(&nav));
        if joint.steps.get() == 0 {
            joint.steps.set(1);
        }
        let step = joint.current.get();
        nav.entries.borrow_mut().push(Entry { step, url, state: None, doc, manual_scroll: false, document });
        return;
    }
    match handling {
        Handling::Traverse(step) => {
            if let Some(e) = nav.entries.borrow_mut().iter_mut().find(|e| e.step == step) {
                e.doc = doc;
                e.url = url;
                e.document = document;
            }
        }
        Handling::Replace => replace_entry(h, &nav, url, None, doc),
        Handling::Push => push_entry(h, &nav, url, None, doc),
    }
}

/// Add a step for navigable `nav`'s new entry, dropping the steps after the current one.
fn push_entry(h: &Rc<Host>, nav: &Rc<Nav>, url: Url, state: Option<Rc<Serialized>>, doc: u64) {
    let joint = joint(h);
    let cur = joint.current.get();
    for n in joint.navs.borrow().iter().filter_map(Weak::upgrade) {
        n.entries.borrow_mut().retain(|e| e.step <= cur);
    }
    let manual_scroll = entry_at(nav, cur).is_some_and(|i| nav.entries.borrow()[i].manual_scroll);
    let step = cur + 1;
    nav.entries.borrow_mut().push(Entry { step, url, state, doc, manual_scroll, document: document_of(h) });
    joint.current.set(step);
    joint.steps.set(step + 1);
}

fn replace_entry(h: &Rc<Host>, nav: &Nav, url: Url, state: Option<Rc<Serialized>>, doc: u64) {
    let joint = joint(h);
    let document = document_of(h);
    let cur = joint.current.get();
    let i = entry_at(nav, cur);
    let mut entries = nav.entries.borrow_mut();
    match i {
        Some(i) => {
            let e = &mut entries[i];
            e.url = url;
            e.state = state;
            e.doc = doc;
            e.document = document;
        }
        None => entries.push(Entry { step: cur, url, state, doc, manual_scroll: false, document }),
    }
}

/// Tell the embedder that the joint session history of window `h`'s page changed (`push`:
/// by a new step): `Embedder::url_changed` of the page's top-level window, with its URL.
/// A window opened by script has a top-level traversable of its own, which the page's
/// embedder doesn't show.
fn notify(h: &Rc<Host>, push: bool) {
    let top = frames::top_of(h);
    if top.frames.borrow().nav.auxiliary.get() {
        return;
    }
    let url = top.url.borrow().clone();
    top.embedder.url_changed(&url, push);
}

/// Set window `h`'s document URL (its `location`, `document.URL` and base).
fn set_document_url(h: &Host, url: &Url) {
    *h.url.borrow_mut() = url.clone();
    if let Ok(mut docs) = h.docs.try_borrow_mut() {
        docs[h.main() as usize].url = url.href();
    }
}

/// The "URL and history update steps" (HTML §7.4.4.2) for `document.open()` called from another
/// document, whose URL is `url`: window `h`'s document and its session history entry get it.
pub fn opened_at(h: &Rc<Host>, url: Url) {
    let nav = h.frames.borrow().nav.clone();
    let doc = h.frames.borrow().doc_id;
    // (The entry keeps its state.)
    let state = entry_at(&nav, joint(h).current.get()).and_then(|i| nav.entries.borrow()[i].state.clone());
    set_document_url(h, &url);
    replace_entry(h, &nav, url, state, doc);
}

/// The same steps for a new navigable whose initial about:blank document stays, for a URL that
/// matches about:blank (`about:blank?a#b`; HTML §4.8.5 "shared attribute processing steps",
/// §7.2.2.1 "window open steps").
pub fn initial_url(h: &Rc<Host>, url: Url) {
    opened_at(h, url)
}

/// HTML §7.4.2.3.3 "navigate to a fragment": window `h`'s document moves to `url` (its URL
/// but for the fragment) at once, in a new entry (or the current one), with a null state.
/// A hashchange event follows in a task.
pub fn fragment_navigate(h: &Rc<Host>, url: Url, replace: bool) {
    let old = h.url.borrow().clone();
    let nav = h.frames.borrow().nav.clone();
    let doc = h.frames.borrow().doc_id;
    if replace {
        replace_entry(h, &nav, url.clone(), None, doc);
    } else {
        push_entry(h, &nav, url.clone(), None, doc);
    }
    set_document_url(h, &url);
    h.frames.borrow_mut().history_state = Value::Null;
    notify(h, !replace);
    if old.fragment() != url.fragment() {
        h.tasks.borrow_mut().push_back(Task::HashChange(old.href(), url.href()));
    }
}

/// Whether a navigation of window `h` to `url` is one to a fragment of its document (HTML
/// §7.4.2.2 step 15).
pub fn is_fragment_navigation(h: &Host, url: &Url) -> bool {
    if url.fragment().is_none() {
        return false;
    }
    let cur = h.url.borrow();
    let mut a = cur.clone();
    let mut b = url.clone();
    a.set_fragment(None);
    b.set_fragment(None);
    a.href() == b.href()
}

/// HTML §7.4.6.1 "traverse the history by a delta", queued for window `h`'s top-level
/// traversable. `source`: the window whose code asks for it (None: the user does).
pub fn traverse(h: &Rc<Host>, delta: i64, source: Option<&Host>) {
    let top = frames::top_of(h);
    top.tasks.borrow_mut().push_back(Task::Traverse(delta, source.map(crate::sandbox::Source::of)));
}

/// Run a `Task::Traverse` of window `h`'s top-level traversable.
pub fn traverse_now(
    vm: &mut Vm,
    h: &Rc<Host>,
    delta: i64,
    source: Option<crate::sandbox::Source>,
) -> JsResult<()> {
    let joint = joint(h);
    let cur = joint.current.get() as i64;
    let target = cur + delta;
    if delta == 0 || target < 0 || target >= joint.steps.get() as i64 {
        return Ok(());
    }
    let target = target as usize;
    let navs: Vec<Rc<Nav>> = joint.navs.borrow().iter().filter_map(Weak::upgrade).collect();
    let mut changes = Vec::new();
    for nav in navs {
        let (Some(from), Some(to)) = (entry_at(&nav, cur as usize), entry_at(&nav, target)) else { continue };
        if from == to {
            continue;
        }
        let Some(w) = nav.host() else { continue };
        let entry = nav.entries.borrow()[to].clone();
        changes.push((nav, w, entry));
    }
    // "apply the history step" step 3: all the navigables that change, or none.
    if source.is_some_and(|s| changes.iter().any(|(_, w, _)| !s.may_navigate(w))) {
        return Ok(());
    }
    joint.current.set(target);
    for (nav, w, entry) in changes {
        if entry.doc == w.frames.borrow().doc_id {
            restore(vm, &w, &entry)?;
        } else {
            reload_entry(vm, &nav, &w, &entry);
        }
    }
    Ok(())
}

/// HTML §7.4.6.4 "update document for history step application" for a same-document
/// entry: the URL and state come back, then popstate (and hashchange) fire.
fn restore(vm: &mut Vm, w: &Rc<Host>, entry: &Entry) -> JsResult<()> {
    let old = w.url.borrow().clone();
    set_document_url(w, &entry.url);
    notify(w, false);
    let realm = w.frames.borrow().realm;
    let state = match &entry.state {
        Some(s) => vm
            .try_in_realm(realm, |vm| vm.structured_deserialize(copy(s)))
            .unwrap_or(Ok(Value::Null))
            .unwrap_or(Value::Null),
        None => Value::Null,
    };
    w.frames.borrow_mut().history_state = state.clone();
    let Some(g) = w.window.get() else { return Ok(()) };
    vm.try_in_realm(realm, |vm| -> JsResult<()> {
        let e = crate::events::trusted_event(vm, w, C::PopStateEvent, "popstate", false, false);
        crate::events::set_field(vm, e, "state", state.clone());
        if let Err(err) = crate::events::dispatch(vm, w, e, Value::Object(g)) {
            crate::events::report_exception(vm, err);
        }
        Ok(())
    })
    .unwrap_or(Ok(()))?;
    if old.fragment() != entry.url.fragment() {
        w.tasks.borrow_mut().push_back(Task::HashChange(old.href(), entry.url.href()));
    }
    Ok(())
}

/// A traversal to another document of navigable `nav`: a frame loads the entry's URL again.
fn reload_entry(vm: &mut Vm, nav: &Rc<Nav>, w: &Rc<Host>, entry: &Entry) {
    let target = match &entry.document {
        Some(d) => frames::NavTarget::Blob { url: entry.url.clone(), document: Some(d.clone()) },
        None => frames::navigation_target(vm, w, entry.url.clone()),
    };
    match frames::parent_of(w) {
        Some((p, container)) => {
            let sandbox = crate::sandbox::creation_flags(&p, container);
            let handling = Handling::Traverse(entry.step);
            p.tasks.borrow_mut().push_back(Task::Navigate(container, target, handling, sandbox))
        }
        None if nav.auxiliary.get() => {
            w.tasks.borrow_mut().push_back(Task::NavigateTop(target, Handling::Traverse(entry.step)))
        }
        None => w.embedder.traverse_history(entry.url.clone()),
    }
}

/// A copy of a serialized state without transfers (StructuredSerializeForStorage keeps none).
fn copy(s: &Serialized) -> Serialized {
    Serialized { root: s.root.clone(), transferred: Vec::new(), host_transferred: Vec::new() }
}

/// Run a `Task::HashChange`: a HashChangeEvent at the window (HTML §7.4.2.3.3 step 12).
pub fn fire_hashchange(vm: &mut Vm, h: &Rc<Host>, old: &str, new: &str) -> JsResult<()> {
    let Some(g) = h.window.get() else { return Ok(()) };
    let e = crate::events::trusted_event(vm, h, C::HashChangeEvent, "hashchange", true, false);
    crate::events::set_field(vm, e, "oldURL", js(old));
    crate::events::set_field(vm, e, "newURL", js(new));
    crate::events::dispatch(vm, h, e, Value::Object(g)).map(|_| ())
}

// ---- the History interface (HTML §7.2.4) ----

/// The window's `history` ([SameObject]).
pub fn history_getter(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    if let Some(o) = h.misc.borrow().get("history").copied() {
        return Ok(Value::Object(o));
    }
    let proto = h.proto(C::History);
    let o = vm.new_host_object(Some(proto), C::History as u32, 0, false);
    h.misc.borrow_mut().insert("history", o);
    Ok(Value::Object(o))
}

/// The History object's window, which must be fully active.
fn active(vm: &mut Vm, c: &NativeCall) -> JsResult<Rc<Host>> {
    this_of(vm, &c.this, C::History)?;
    let h = host(vm)?;
    if h.frames.borrow().destroyed {
        return throw(vm, "SecurityError", "the document isn't fully active");
    }
    Ok(h)
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let h = active(vm, &c)?;
            let steps = joint(&h).steps.get().max(1);
            Ok(Value::Number(steps as f64))
        },
        None,
    );
    attr(
        vm,
        proto,
        "scrollRestoration",
        |vm, c| {
            let h = active(vm, &c)?;
            let nav = h.frames.borrow().nav.clone();
            let cur = joint(&h).current.get();
            let manual = entry_at(&nav, cur).is_some_and(|i| nav.entries.borrow()[i].manual_scroll);
            Ok(js(if manual { "manual" } else { "auto" }))
        },
        Some(|vm, c| {
            let h = active(vm, &c)?;
            // ScrollRestoration enum: other values are ignored (WebIDL §3.2.18).
            let v = rstr(vm, &c.arg(0))?;
            if v != "auto" && v != "manual" {
                return Ok(Value::Undefined);
            }
            let nav = h.frames.borrow().nav.clone();
            let cur = joint(&h).current.get();
            if let Some(i) = entry_at(&nav, cur) {
                nav.entries.borrow_mut()[i].manual_scroll = v == "manual";
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "state",
        |vm, c| {
            let h = active(vm, &c)?;
            let state = h.frames.borrow().history_state.clone();
            Ok(state)
        },
        None,
    );
    op(vm, proto, "go", 0, |vm, c| {
        let h = active(vm, &c)?;
        let delta = vm.to_int32(&c.arg(0))? as i64;
        if delta == 0 {
            // "reload".
            let source = vm.realm_host::<Host>(vm.entry_realm()).unwrap_or_else(|| h.clone());
            frames::reload(vm, &source, &h);
        } else {
            traverse(&h, delta, Some(&h));
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "back", 0, |vm, c| {
        let h = active(vm, &c)?;
        traverse(&h, -1, Some(&h));
        Ok(Value::Undefined)
    });
    op(vm, proto, "forward", 0, |vm, c| {
        let h = active(vm, &c)?;
        traverse(&h, 1, Some(&h));
        Ok(Value::Undefined)
    });
    op(vm, proto, "pushState", 2, |vm, c| update(vm, c, true));
    op(vm, proto, "replaceState", 2, |vm, c| update(vm, c, false));
}

/// HTML §7.2.4 "shared history push/replace state steps".
fn update(vm: &mut Vm, c: NativeCall, push: bool) -> R {
    let h = active(vm, &c)?;
    let data = c.arg(0);
    // The second argument is unused (a DOMString, converted all the same).
    rstr(vm, &c.arg(1))?;
    let serialized = vm.structured_serialize(&data, &[])?;
    let mut new_url = h.url.borrow().clone();
    let url_arg = c.arg(2);
    if !url_arg.is_nullish() {
        let text = rstr(vm, &url_arg)?;
        let Some(u) = crate::host::encoding_parse_url(&h, h.main(), &text) else {
            return throw(vm, "SecurityError", &format!("'{text}' is not a valid URL"));
        };
        if !can_rewrite(&h.url.borrow(), &u) {
            return throw(vm, "SecurityError", &format!("the document's URL can't become {}", u.href()));
        }
        new_url = u;
    }
    let state = Rc::new(serialized);
    let nav = h.frames.borrow().nav.clone();
    let doc = h.frames.borrow().doc_id;
    // The URL and history update steps (§7.4.4.2) never add an entry after the initial
    // about:blank document's.
    let push = push && !h.frames.borrow().initial_blank;
    if push {
        push_entry(&h, &nav, new_url.clone(), Some(state.clone()), doc);
    } else {
        replace_entry(&h, &nav, new_url.clone(), Some(state.clone()), doc);
    }
    set_document_url(&h, &new_url);
    notify(&h, push);
    // "Set history's state to StructuredDeserialize(serializedData, this's relevant realm)."
    let value = vm.structured_deserialize(copy(&state))?;
    h.frames.borrow_mut().history_state = value;
    Ok(Value::Undefined)
}

/// HTML §7.4.4.3 "can have its URL rewritten".
fn can_rewrite(doc: &Url, target: &Url) -> bool {
    if doc.scheme() != target.scheme()
        || doc.username() != target.username()
        || doc.password() != target.password()
        || doc.host_with_port() != target.host_with_port()
    {
        return false;
    }
    if matches!(target.scheme(), "http" | "https") {
        return true;
    }
    if target.scheme() == "file" {
        return doc.pathname() == target.pathname();
    }
    doc.pathname() == target.pathname() && doc.search() == target.search()
}
