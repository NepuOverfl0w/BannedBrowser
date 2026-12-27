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
//! - bfcache;
//! - scroll positions of frames: the browser restores the page's own (`restores_scroll`).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bb_js::vm::clone::Serialized;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::exception::throw;
use crate::frames::{self, FrameOrigin, Nav};
use crate::host::*;
use crate::idl::{attr, op};
use crate::navigation::{Initiation, Kind};

type R = JsResult<Value>;

/// A session history entry (HTML §7.4.1.1). The navigable's list and the Navigation API's
/// objects share it: its identity is the `Rc`'s. A reload or a traversal shows another
/// document in the same entry; a replacing navigation makes a new entry at the same step.
pub struct Entry {
    /// The step that made it.
    pub step: usize,
    pub url: RefCell<Url>,
    /// The classic history API state, serialized (None: null).
    pub state: RefCell<Option<Rc<Serialized>>>,
    /// The document it shows (`FrameState::doc_id`).
    pub doc: Cell<u64>,
    /// The scroll restoration mode is "manual".
    pub manual_scroll: Cell<bool>,
    /// Where its document was scrolled when it was left (its "scroll position data").
    pub scroll: Cell<Option<(f64, f64)>>,
    /// The document itself, for one that isn't fetched again (a blob URL's or a `srcdoc`).
    pub document: RefCell<Option<frames::BlobDocument>>,
    /// Its document's origin.
    pub origin: RefCell<FrameOrigin>,
    /// The document is its navigable's initial about:blank document.
    pub initial_blank: Cell<bool>,
    /// The navigation API key and ID (random UUIDs).
    pub key: String,
    pub id: String,
    /// The navigation API state, serialized (None: undefined).
    pub nav_state: RefCell<Option<Rc<Serialized>>>,
    /// The document's referrer policy hides its URL from other documents.
    pub hides_url: Cell<bool>,
}

impl Entry {
    /// An entry at step `step` for what window `h` shows now, but for its URL and states.
    fn new(h: &Host, step: usize, url: Url, states: States, key: Option<String>) -> Rc<Entry> {
        let f = h.frames.borrow();
        Rc::new(Entry {
            step,
            url: RefCell::new(url),
            state: RefCell::new(states.classic),
            doc: Cell::new(f.doc_id),
            manual_scroll: Cell::new(false),
            scroll: Cell::new(None),
            document: RefCell::new(f.blob_document.as_ref().map(|(_, d)| d.clone())),
            origin: RefCell::new(f.origin.clone()),
            initial_blank: Cell::new(f.initial_blank),
            key: key.unwrap_or_else(crate::blob::uuid),
            id: crate::blob::uuid(),
            nav_state: RefCell::new(states.navigation),
            hides_url: Cell::new(false),
        })
    }

    /// The document of window `h` is shown in it now (after a reload or a traversal).
    fn shows(&self, h: &Host) {
        let f = h.frames.borrow();
        self.doc.set(f.doc_id);
        *self.url.borrow_mut() = h.url.borrow().clone();
        *self.document.borrow_mut() = f.blob_document.as_ref().map(|(_, d)| d.clone());
        *self.origin.borrow_mut() = f.origin.clone();
        self.initial_blank.set(f.initial_blank);
    }
}

/// The states of an entry: the classic history API's and the Navigation API's.
#[derive(Default, Clone)]
pub struct States {
    pub classic: Option<Rc<Serialized>>,
    pub navigation: Option<Rc<Serialized>>,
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
    /// The entry stays, with a new document.
    Reload,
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

/// The entry window `h`'s navigable is at.
pub fn current_entry(h: &Rc<Host>) -> Option<Rc<Entry>> {
    let nav = h.frames.borrow().nav.clone();
    let i = entry_at(&nav, joint(h).current.get())?;
    let entry = nav.entries.borrow()[i].clone();
    Some(entry)
}

/// Whether the scroll position is to be restored for the entry that window `h` shows, after a
/// traversal to it: neither its "scroll restoration mode" (HTML §7.4.1.1) nor a `navigate`
/// event's listener that handles the traversal leaves that to the page.
pub fn restores_scroll(h: &Rc<Host>) -> bool {
    current_entry(h).is_some_and(|e| !e.manual_scroll.get()) && !crate::navigation::scrolls_itself(h)
}

/// "Save persisted state" (HTML §7.4.6.5) to `entry`, which window `h` shows and is leaving.
fn save_scroll(h: &Host, entry: &Entry) {
    entry.scroll.set(Some(crate::scroll::offset(h)));
}

/// Record window `h`'s document in its navigable's session history when the window is
/// made: a new navigable's first entry (at the current step), or the entry its navigation
/// replaced, pushed, reloaded or traversed to. `old`: the window it takes the place of.
pub fn document_shown(vm: &mut Vm, h: &Rc<Host>, old: Option<&Rc<Host>>, handling: Handling) {
    let nav = h.frames.borrow().nav.clone();
    let joint = joint(h);
    let url = h.url.borrow().clone();
    if nav.entries.borrow().is_empty() {
        {
            let mut navs = joint.navs.borrow_mut();
            navs.retain(|n| n.strong_count() > 0);
            navs.push(Rc::downgrade(&nav));
        }
        if joint.steps.get() == 0 {
            joint.steps.set(1);
        }
        let entry = Entry::new(h, joint.current.get(), url, States::default(), None);
        nav.entries.borrow_mut().push(entry.clone());
        crate::navigation::document_shown(h, &entry, None);
        return;
    }
    let handling = old.map_or(handling, |old| handling_for(old, handling));
    let previous = old.and_then(crate::navigation::latest_entry).or_else(|| current_entry(h));
    if let (Some(old), Some(previous)) = (old, &previous) {
        save_scroll(old, previous);
        // HTML §7.2.6.5 the url getter: "no-referrer" and "origin" hide it from the others.
        let policy = crate::net::document_referrer_policy(old).unwrap_or_default();
        let hides = matches!(policy.as_str(), "no-referrer" | "origin");
        for e in nav.entries.borrow().iter().filter(|e| e.doc.get() == previous.doc.get()) {
            e.hides_url.set(hides);
        }
    }
    let kept = match handling {
        Handling::Traverse(step) => nav.entries.borrow().iter().find(|e| e.step == step).cloned(),
        Handling::Reload => current_entry(h),
        _ => None,
    };
    let entry = match (kept, handling) {
        (Some(entry), _) => {
            // The entries that shared its document share the new one.
            let was = entry.doc.get();
            for e in nav.entries.borrow().iter().filter(|e| e.doc.get() == was) {
                e.doc.set(h.frames.borrow().doc_id);
            }
            entry.shows(h);
            crate::scroll::returns_to(h, &entry);
            // "Restore the history object state".
            let state = entry.state.borrow().clone();
            restore_state(vm, h, state.as_deref());
            entry
        }
        (None, Handling::Push) => push_entry(h, &nav, url, States::default()),
        (None, _) => replace_entry(h, &nav, url, States::default()),
    };
    let kind = match handling {
        Handling::Push => Kind::Push,
        Handling::Replace => Kind::Replace,
        Handling::Reload => Kind::Reload,
        Handling::Traverse(_) => Kind::Traverse,
    };
    crate::navigation::document_shown(h, &entry, previous.map(|p| (p, kind)));
    if handling == Handling::Push {
        crate::navigation::entries_pruned(vm, h);
    }
}

/// The navigables of window `h`'s top-level traversable that have entries.
pub fn navigables(h: &Rc<Host>) -> Vec<Rc<Nav>> {
    joint(h).navs.borrow().iter().filter_map(Weak::upgrade).collect()
}

/// Add a step for navigable `nav`'s new entry, dropping the steps after the current one.
fn push_entry(h: &Rc<Host>, nav: &Rc<Nav>, url: Url, states: States) -> Rc<Entry> {
    let joint = joint(h);
    let cur = joint.current.get();
    for n in navigables(h) {
        n.entries.borrow_mut().retain(|e| e.step <= cur);
    }
    let left = entry_at(nav, cur).map(|i| nav.entries.borrow()[i].clone());
    let manual_scroll = left.as_ref().is_some_and(|e| e.manual_scroll.get());
    if let Some(left) = left.filter(|e| e.doc.get() == h.frames.borrow().doc_id) {
        save_scroll(h, &left);
    }
    let step = cur + 1;
    let entry = Entry::new(h, step, url, states, None);
    entry.manual_scroll.set(manual_scroll);
    nav.entries.borrow_mut().push(entry.clone());
    joint.current.set(step);
    joint.steps.set(step + 1);
    entry
}

/// Put a new entry in the place of navigable `nav`'s current one, whose navigation API key it
/// keeps if both are of one origin (HTML §7.4.6.2 "finalize a cross-document navigation").
fn replace_entry(h: &Rc<Host>, nav: &Nav, url: Url, states: States) -> Rc<Entry> {
    let cur = joint(h).current.get();
    let i = entry_at(nav, cur);
    let mut entries = nav.entries.borrow_mut();
    match i {
        Some(i) => {
            let old = entries[i].clone();
            let same = old.origin.borrow().same(&h.frames.borrow().origin);
            let entry = Entry::new(h, old.step, url, states, same.then(|| old.key.clone()));
            entry.manual_scroll.set(old.manual_scroll.get());
            entries[i] = entry.clone();
            entry
        }
        None => {
            let entry = Entry::new(h, cur, url, states, None);
            entries.push(entry.clone());
            entry
        }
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

/// The "URL and history update steps" (HTML §7.4.4): window `h`'s document gets URL `url`, in
/// a new entry (`push`) or in the current one's place. `state` is the entry's classic history
/// API state (None: the current entry's).
pub fn update_entry(
    vm: &mut Vm,
    h: &Rc<Host>,
    url: Url,
    state: Option<Option<Rc<Serialized>>>,
    push: bool,
) -> JsResult<()> {
    let nav = h.frames.borrow().nav.clone();
    // They never add an entry after the initial about:blank document's.
    let push = push && !h.frames.borrow().initial_blank;
    let classic = match &state {
        Some(s) => s.clone(),
        None => current_entry(h).and_then(|e| e.state.borrow().clone()),
    };
    let states = States { classic, navigation: None };
    let entry = if push {
        push_entry(h, &nav, url.clone(), states)
    } else {
        replace_entry(h, &nav, url.clone(), states)
    };
    // "Set history's state to StructuredDeserialize(serializedData, this's relevant realm)."
    let restored = match &state {
        Some(s) => try_restore_state(vm, h, s.as_deref()),
        None => Ok(()),
    };
    set_document_url(h, &url);
    notify(h, push);
    crate::navigation::entry_changed(vm, h, &entry, if push { Kind::Push } else { Kind::Replace });
    if push {
        crate::navigation::entries_pruned(vm, h);
    }
    restored
}

/// The same steps for `document.open()` called from another document, whose URL is `url`, and
/// for a new navigable whose initial about:blank document stays, for a URL that matches
/// about:blank (`about:blank?a#b`; HTML §4.8.5 "shared attribute processing steps", §7.2.2.1
/// "window open steps").
pub fn opened_at(vm: &mut Vm, h: &Rc<Host>, url: Url) {
    let _ = update_entry(vm, h, url, None, false);
}

/// "Restore the history object state": `history.state` is what `state` holds, null if it can't
/// be read.
fn restore_state(vm: &mut Vm, h: &Rc<Host>, state: Option<&Serialized>) {
    if try_restore_state(vm, h, state).is_err() {
        h.frames.borrow_mut().history_state = Value::Null;
    }
}

fn try_restore_state(vm: &mut Vm, h: &Rc<Host>, state: Option<&Serialized>) -> JsResult<()> {
    let realm = h.frames.borrow().realm;
    let value = match state {
        Some(s) => {
            vm.try_in_realm(realm, |vm| vm.structured_deserialize(copy(s))).unwrap_or(Ok(Value::Null))?
        }
        None => Value::Null,
    };
    h.frames.borrow_mut().history_state = value;
    Ok(())
}

/// HTML §7.4.2.3.3 "navigate to a fragment": window `h`'s document moves to `url` (its URL
/// but for the fragment) at once, in a new entry (or the current one's place), with a null
/// state, unless a `navigate` event's listener has something else in mind.
/// Returns whether it moved.
pub fn fragment_navigate(vm: &mut Vm, h: &Rc<Host>, url: Url, replace: bool, by: Initiation) -> bool {
    let nav = h.frames.borrow().nav.clone();
    // The Navigation API state goes on with the document unless the navigation has another.
    let navigation = match &by.state {
        Some(state) => state.clone(),
        None => current_entry(h).and_then(|e| e.nav_state.borrow().clone()),
    };
    let kind = if replace { Kind::Replace } else { Kind::Push };
    let by = Initiation { state: Some(navigation.clone()), ..by };
    if !crate::navigation::fire_navigate(vm, h, kind, &url, true, by) || h.frames.borrow().destroyed {
        return false;
    }
    let states = States { classic: None, navigation };
    let entry = if replace { replace_entry(h, &nav, url, states) } else { push_entry(h, &nav, url, states) };
    show_entry(vm, h, &entry, kind);
    if !replace {
        crate::navigation::entries_pruned(vm, h);
    }
    true
}

/// Whether a navigation of window `h` to `url` is one to a fragment of its document (HTML
/// §7.4.2.2 step 15).
pub fn is_fragment_navigation(h: &Host, url: &Url) -> bool {
    if url.fragment().is_none() || h.frames.borrow().error {
        return false;
    }
    let cur = h.url.borrow();
    let mut a = cur.clone();
    let mut b = url.clone();
    a.set_fragment(None);
    b.set_fragment(None);
    a.href() == b.href()
}

/// Where a traversal goes.
pub enum Jump {
    /// So many steps forward, or back (HTML §7.4.6.1 "traverse the history by a delta").
    By(i64),
    /// To the entry with this navigation API key of the window's navigable (HTML §7.2.6.7
    /// "perform a navigation API traversal").
    To(Weak<Host>, String),
    /// To this step, after a `navigate` event's listener intercepted the traversal (HTML
    /// §7.4.6.1 "resume applying the traverse history step").
    Resume(usize),
}

/// HTML §7.4.6.1 "traverse the history by a delta", queued for window `h`'s top-level
/// traversable. `source`: the window whose code asks for it (None: the user does).
pub fn traverse(h: &Rc<Host>, delta: i64, source: Option<&Host>) {
    queue_traversal(h, Jump::By(delta), source);
}

/// Queue a traversal of window `h`'s top-level traversable.
pub fn queue_traversal(h: &Rc<Host>, jump: Jump, source: Option<&Host>) {
    let top = frames::top_of(h);
    top.tasks.borrow_mut().push_back(Task::Traverse(jump, source.map(crate::sandbox::Source::of)));
}

/// Run a `Task::Traverse` of window `h`'s top-level traversable (HTML §7.4.6.1 "apply the
/// traverse history step").
pub fn traverse_now(
    vm: &mut Vm,
    h: &Rc<Host>,
    jump: Jump,
    source: Option<crate::sandbox::Source>,
) -> JsResult<()> {
    use crate::navigation::{Outcome, UserInvolvement};
    let joint = joint(h);
    let cur = joint.current.get();
    // What a traversal that doesn't happen does to the promises `navigation.traverseTo()` gave.
    let fail = |vm: &mut Vm, name: &str, message: &str| {
        if let Jump::To(w, key) = &jump {
            if let Some(w) = w.upgrade() {
                crate::navigation::reject_traversal(vm, &w, key, name, message);
            }
        }
    };
    let target = match &jump {
        Jump::By(delta) => match i64::try_from(cur).ok().and_then(|c| c.checked_add(*delta)) {
            Some(t) if t >= 0 => t as usize,
            _ => return Ok(()),
        },
        Jump::Resume(step) => *step,
        Jump::To(w, key) => {
            let Some(w) = w.upgrade().filter(|w| !w.frames.borrow().destroyed) else { return Ok(()) };
            let nav = w.frames.borrow().nav.clone();
            // The nearest step that shows the entry: it lasts until the next one's.
            let step = {
                let entries = nav.entries.borrow();
                entries.iter().position(|e| e.key == *key).map(|i| match entries.get(i + 1) {
                    Some(next) if next.step <= cur => next.step - 1,
                    _ => entries[i].step,
                })
            };
            let here = entry_at(&nav, cur).map(|i| nav.entries.borrow()[i].step);
            match step {
                Some(step) if here.is_none_or(|here| step < here || step > cur) => step,
                _ => {
                    fail(vm, "AbortError", "there is no such entry to go to any more");
                    return Ok(());
                }
            }
        }
    };
    if target == cur || target >= joint.steps.get() {
        return Ok(());
    }
    let mut changes = Vec::new();
    for nav in navigables(h) {
        let (Some(from), Some(to)) = (entry_at(&nav, cur), entry_at(&nav, target)) else { continue };
        if from == to {
            continue;
        }
        let Some(w) = nav.host() else { continue };
        let (from, to) = (nav.entries.borrow()[from].clone(), nav.entries.borrow()[to].clone());
        let same_origin = from.origin.borrow().same(&to.origin.borrow());
        changes.push((nav, w, (from, to), same_origin));
    }
    let involvement = match source {
        None => UserInvolvement::BrowserUi,
        Some(_) => UserInvolvement::None,
    };
    if !matches!(jump, Jump::Resume(_)) {
        // "Apply the history step" step 3: all the navigables that change, or none.
        if source.is_some_and(|s| changes.iter().any(|(_, w, ..)| !s.may_navigate(w))) {
            fail(vm, "SecurityError", "the sandbox doesn't let this document navigate another");
            return Ok(());
        }
        // "Check if unloading is canceled": the top-level window's navigate event, which can
        // stop the traversal of every navigable.
        let top = changes.iter().find(|(_, w, _, same_origin)| Rc::ptr_eq(w, h) && *same_origin);
        if let Some((_, w, (_, entry), _)) = top {
            match crate::navigation::fire_traverse(vm, w, entry, involvement) {
                Outcome::Continue => {}
                // It resumes once the event's handlers let it.
                Outcome::Intercepted => return Ok(()),
                Outcome::Canceled => {
                    fail(vm, "AbortError", "the traversal was canceled");
                    return Ok(());
                }
            }
            if joint.current.get() != cur || h.frames.borrow().destroyed {
                return Ok(());
            }
        }
    }
    joint.current.set(target);
    for (nav, w, (left, entry), same_origin) in changes {
        let gone = |w: &Host| w.frames.borrow().destroyed;
        if gone(&w) {
            continue;
        }
        let same_document = entry.doc.get() == w.frames.borrow().doc_id;
        if !same_document {
            crate::navigation::leaving(&w);
        }
        if same_origin && !Rc::ptr_eq(&w, h) {
            crate::navigation::fire_traverse(vm, &w, &entry, involvement);
            if gone(&w) {
                continue;
            }
        }
        if same_document {
            save_scroll(&w, &left);
            show_entry(vm, &w, &entry, Kind::Traverse);
        } else {
            reload_entry(vm, &nav, &w, &entry);
        }
    }
    Ok(())
}

/// HTML §7.4.6.4 "update document for history step application" for entry `entry` of window
/// `w`'s document: the entry's URL and state are the document's, then popstate (and
/// hashchange) fire.
fn show_entry(vm: &mut Vm, w: &Rc<Host>, entry: &Rc<Entry>, kind: Kind) {
    let old = w.url.borrow().clone();
    let url = entry.url.borrow().clone();
    set_document_url(w, &url);
    let state = entry.state.borrow().clone();
    restore_state(vm, w, state.as_deref());
    notify(w, kind == Kind::Push);
    crate::navigation::entry_changed(vm, w, entry, kind);
    if w.frames.borrow().destroyed {
        return;
    }
    if let Some(g) = w.window.get() {
        let realm = w.frames.borrow().realm;
        let state = w.frames.borrow().history_state.clone();
        vm.try_in_realm(realm, |vm| {
            let e = crate::events::trusted_event(vm, w, C::PopStateEvent, "popstate", false, false);
            crate::events::set_field(vm, e, "state", state);
            if let Err(err) = crate::events::dispatch(vm, w, e, Value::Object(g)) {
                crate::events::report_exception(vm, err);
            }
        });
    }
    // "Restore persisted state", or what a navigation to a fragment goes on with.
    let r = match kind {
        Kind::Traverse => crate::scroll::restore(vm, w, entry),
        _ => crate::scroll::to_fragment(vm, w).map(|_| ()),
    };
    if let Err(e) = r {
        crate::events::report_exception(vm, e);
    }
    if old.fragment() != url.fragment() {
        w.tasks.borrow_mut().push_back(Task::HashChange(old.href(), url.href()));
    }
    if vm.stack_empty() {
        vm.run_jobs();
    }
}

/// A traversal to another document of navigable `nav`: a frame loads the entry's URL again.
fn reload_entry(vm: &mut Vm, nav: &Rc<Nav>, w: &Rc<Host>, entry: &Entry) {
    let url = entry.url.borrow().clone();
    let target = match &*entry.document.borrow() {
        Some(d) => frames::NavTarget::Blob { url: url.clone(), document: Some(d.clone()) },
        None => frames::navigation_target(vm, w, url.clone()),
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
        None => w.embedder.traverse_history(url),
    }
}

/// A copy of a serialized state without transfers (StructuredSerializeForStorage keeps none).
pub(crate) fn copy(s: &Serialized) -> Serialized {
    Serialized { root: s.root.clone(), transferred: Vec::new(), host_transferred: Vec::new() }
}

/// Run a `Task::HashChange`: a HashChangeEvent at the window (HTML §7.4.2.3.3 step 12).
pub fn fire_hashchange(vm: &mut Vm, h: &Rc<Host>, old: &str, new: &str) -> JsResult<()> {
    let Some(g) = h.window.get() else { return Ok(()) };
    let e = crate::events::trusted_event(vm, h, C::HashChangeEvent, "hashchange", false, false);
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
            let manual = current_entry(&h).is_some_and(|e| e.manual_scroll.get());
            Ok(js(if manual { "manual" } else { "auto" }))
        },
        Some(|vm, c| {
            let h = active(vm, &c)?;
            // ScrollRestoration enum: other values are ignored (WebIDL §3.2.18).
            let v = rstr(vm, &c.arg(0))?;
            if v != "auto" && v != "manual" {
                return Ok(Value::Undefined);
            }
            if let Some(e) = current_entry(&h) {
                e.manual_scroll.set(v == "manual");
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
            frames::reload(vm, &source, &h, Initiation::default());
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
    let serialized = vm.structured_serialize_for_storage(&data)?;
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
    let push = push && !h.frames.borrow().initial_blank;
    let kind = if push { Kind::Push } else { Kind::Replace };
    let by = Initiation { classic: Some(state.clone()), ..Default::default() };
    if crate::navigation::exhausted(&h) {
        return throw(vm, "SecurityError", "navigate events led to too many navigations");
    }
    if !crate::navigation::fire_navigate(vm, &h, kind, &new_url, true, by) || h.frames.borrow().destroyed {
        return Ok(Value::Undefined);
    }
    update_entry(vm, &h, new_url, Some(Some(state)), push)?;
    Ok(Value::Undefined)
}

/// HTML §7.4.4.3 "can have its URL rewritten".
pub fn can_rewrite(doc: &Url, target: &Url) -> bool {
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
