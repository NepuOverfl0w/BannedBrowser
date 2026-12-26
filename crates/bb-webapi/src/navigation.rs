//! The Navigation API (HTML §7.2.6): `window.navigation`, its history entries, and the
//! `navigate` event, which lets a page see, cancel or handle its navigations.
//!
//! Each window has a Navigation object, made when script first asks for it, and the list of
//! the session history entries that script may see: those next to the current one with
//! documents of the same origin. The entries themselves are `history.rs`'s; an object for one
//! is made when script asks for it, and stays with it.
//!
//! Whatever navigates a window (`frames.rs`, `history.rs`) first asks [`fire_navigate`] or
//! [`fire_traverse`]. These fire the event and, if a listener called `intercept()`, make the
//! navigation a same-document one: the entry changes ([`entry_changed`]), then the listener's
//! handlers run, and the navigation has finished when their promises have settled.
//!
//! Not done yet:
//! - a tab's top-level documents aren't in each other's `entries()`: the browser keeps their
//!   history, and a page only knows its own document's part of it (frames and the windows
//!   that scripts open have it all);
//! - `hasUAVisualTransition` is always false: there are no such transitions.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bb_js::vm::clone::Serialized;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::realm::native_with;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::events;
use crate::exception::{make, throw};
use crate::frames::FrameOrigin;
use crate::history::{self, Entry};
use crate::host::*;
use crate::idl::{attr, callee_slots, op};

type R = JsResult<Value>;

/// HTML §7.2.6 NavigationType.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Push,
    Replace,
    Reload,
    Traverse,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Push => "push",
            Kind::Replace => "replace",
            Kind::Reload => "reload",
            Kind::Traverse => "traverse",
        }
    }
}

/// HTML §7.4.2.1 "user navigation involvement".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UserInvolvement {
    /// A script navigates by itself.
    #[default]
    None,
    /// The user clicked a link or a submit button.
    Activation,
    /// The user asked the browser (its Back button, say).
    BrowserUi,
}

/// What brought a navigation about, for its `navigate` event.
#[derive(Default)]
pub struct Initiation {
    pub involvement: UserInvolvement,
    /// The link, submit button or form behind it.
    pub element: Option<NodeRef>,
    /// The entry list of a form that is submitted with POST.
    pub form: Option<Vec<(String, bb_dom::form_data::EntryValue)>>,
    /// The link's `download` attribute.
    pub download: Option<String>,
    /// The state for the destination's entry (None: the navigation says nothing about it;
    /// Some(None): undefined).
    pub state: Option<Option<Rc<Serialized>>>,
    /// The classic history API state, for `pushState()` and `replaceState()`.
    pub classic: Option<Rc<Serialized>>,
    /// The `navigation.navigate()` or `reload()` call it is for.
    pub(crate) call: Option<Rc<Tracker>>,
}

impl Initiation {
    /// By element `element`, activated by the user or by a script's synthetic event.
    pub fn by_element(element: NodeRef, trusted: bool) -> Initiation {
        let involvement = if trusted { UserInvolvement::Activation } else { UserInvolvement::None };
        Initiation { involvement, element: Some(element), ..Default::default() }
    }
}

/// What came of a navigation that the user started, before anything is loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserNavigation {
    /// The document is to be loaded.
    Continue,
    /// The document moved to the URL's fragment.
    Fragment,
    /// A listener of the `navigate` event canceled the navigation, or handles it.
    Handled,
}

/// How firing a `navigate` event went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The navigation goes on.
    Continue,
    /// A listener canceled it, or another navigation took its place.
    Canceled,
    /// A listener handles it: it is a same-document navigation now.
    Intercepted,
}

/// A navigation API method tracker (HTML §7.2.6.8): a call of `navigate()`, `reload()`,
/// `traverseTo()`, `back()` or `forward()` and the promises it gave.
pub(crate) struct Tracker {
    /// A traversal's destination.
    key: Option<String>,
    info: Value,
    /// The state for the entry (None for a traversal, which leaves it alone).
    state: RefCell<Option<Option<Rc<Serialized>>>>,
    committed_to: Cell<Option<ObjRef>>,
    committed: ObjRef,
    finished: ObjRef,
    /// No `navigate` event took it on yet.
    pending: Cell<bool>,
}

impl Tracker {
    fn trace(&self, out: &mut Vec<ObjRef>) {
        if let Value::Object(o) = &self.info {
            out.push(*o);
        }
        out.extend(self.committed_to.get());
        out.push(self.committed);
        out.push(self.finished);
    }
}

/// A NavigateEvent's interception state (HTML §7.2.6.10.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interception {
    None,
    Intercepted,
    Committed,
    Scrolled,
    Finished,
}

/// What the window's ongoing `navigate` event has besides its attributes.
struct Ongoing {
    event: ObjRef,
    destination: ObjRef,
    signal: ObjRef,
    interception: Cell<Interception>,
    precommit_handlers: RefCell<Vec<Value>>,
    handlers: RefCell<Vec<Value>>,
    /// The focus reset and scroll behaviors are "manual".
    manual_focus: Cell<bool>,
    manual_scroll: Cell<bool>,
    /// How often the document had scrolled when the event was made.
    scrolls: u64,
    kind: Kind,
    classic: Option<Rc<Serialized>>,
    /// The entry a traversal goes to.
    entry: Option<Rc<Entry>>,
    call: RefCell<Option<Rc<Tracker>>>,
    aborted: Cell<bool>,
    /// "Wait for all": the promises still to come, and which wait it is (the precommit
    /// handlers', then the handlers').
    waiting: Cell<usize>,
    phase: Cell<u32>,
}

/// An entry of the navigation history entry list, with its object once script saw it.
struct Item {
    entry: Rc<Entry>,
    object: Option<ObjRef>,
}

/// A window's part of the Navigation API (HTML §7.2.6.2, §7.2.6.8).
#[derive(Default)]
pub struct State {
    object: Option<ObjRef>,
    entries: Vec<Item>,
    current: Option<usize>,
    /// The entry the window's document is at (its "latest entry").
    latest: Option<Rc<Entry>>,
    /// The entry the window took the place of, and how, until `activation` is made of it.
    activated: Option<(Option<Rc<Entry>>, Kind)>,
    activation: Option<ObjRef>,
    transition: Option<ObjRef>,
    ongoing: Option<Rc<Ongoing>>,
    focus_changed: bool,
    call: Option<Rc<Tracker>>,
    upcoming: Vec<Rc<Tracker>>,
    /// How deep in navigations that listeners of others' events start we are, and how many
    /// events there still may be (see [`limited`]).
    depth: u32,
    budget: u32,
}

/// The most `navigate` events and abortions that one navigation may bring about.
const MAX_NESTED: u32 = 200;

/// Run `f`, a part of a navigation of window `w`, counting what its events' listeners start: a
/// `navigate` listener that navigates, or a `navigateerror` one, could go on for ever. `f` does
/// not run (None) once there have been too many.
fn limited<T>(vm: &mut Vm, w: &Rc<Host>, f: impl FnOnce(&mut Vm) -> T) -> Option<T> {
    {
        let mut s = w.navigation.borrow_mut();
        if s.depth == 0 {
            s.budget = MAX_NESTED;
        }
        s.budget = s.budget.checked_sub(1)?;
        s.depth += 1;
    }
    let r = f(vm);
    w.navigation.borrow_mut().depth -= 1;
    Some(r)
}

/// "Suppress normal scroll restoration during ongoing navigation": a `navigate` listener
/// handles window `w`'s ongoing navigation, and its scroll position with it.
pub fn scrolls_itself(w: &Host) -> bool {
    w.navigation.borrow().ongoing.as_ref().is_some_and(|o| o.interception.get() != Interception::None)
}

/// Whether window `w`'s listeners have started too many navigations from others' events.
pub fn exhausted(w: &Host) -> bool {
    let s = w.navigation.borrow();
    s.depth > 0 && s.budget == 0
}

impl State {
    /// The Navigation object, if script asked for it.
    pub fn object(&self) -> Option<ObjRef> {
        self.object
    }

    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.object);
        out.extend(self.entries.iter().filter_map(|i| i.object));
        out.extend(self.activation);
        out.extend(self.transition);
        for c in self.call.iter().chain(&self.upcoming) {
            c.trace(out);
        }
        if let Some(o) = &self.ongoing {
            out.extend([o.event, o.destination, o.signal]);
            for v in o.precommit_handlers.borrow().iter().chain(o.handlers.borrow().iter()) {
                if let Value::Object(f) = v {
                    out.push(*f);
                }
            }
            if let Some(c) = &*o.call.borrow() {
                c.trace(out);
            }
        }
    }

    /// "Getting the navigation API entry index".
    fn index_of(&self, entry: &Rc<Entry>) -> Option<usize> {
        self.entries.iter().position(|i| Rc::ptr_eq(&i.entry, entry))
    }
}

fn destroyed(w: &Host) -> bool {
    w.frames.borrow().destroyed
}

/// Not "has entries and events disabled" (HTML §7.2.6.3).
fn enabled(w: &Host) -> bool {
    let f = w.frames.borrow();
    !f.destroyed && f.window_scope && !f.initial_blank && !matches!(f.origin, FrameOrigin::Opaque(_))
}

/// Run `f` in window `w`'s realm, or give `default` if that is gone.
fn within<T>(vm: &mut Vm, w: &Host, default: T, f: impl FnOnce(&mut Vm) -> T) -> T {
    let realm = w.frames.borrow().realm;
    vm.try_in_realm(realm, f).unwrap_or(default)
}

// ---- the entry list (HTML §7.2.6.4) ----

/// "Getting session history entries for the navigation API" for window `w`, whose document is
/// at `entry`: the entries around it with documents of its origin; and its place among them.
fn visible_entries(w: &Host, entry: &Rc<Entry>) -> (Vec<Rc<Entry>>, usize) {
    let nav = w.frames.borrow().nav.clone();
    let all = nav.entries.borrow();
    let Some(at) = all.iter().position(|e| Rc::ptr_eq(e, entry)) else { return (vec![entry.clone()], 0) };
    let origin = entry.origin.borrow();
    let same = |e: &&Rc<Entry>| Rc::ptr_eq(e, entry) || e.origin.borrow().same(&origin);
    let before = all[..at].iter().rev().take_while(same).count();
    let after = all[at..].iter().take_while(same).count();
    (all[at - before..at + after].to_vec(), before)
}

/// "Initialize the navigation API entries for a new document": window `w` shows its document,
/// at `entry`. `previous`: the entry its navigable was at, and how it left that.
pub fn document_shown(w: &Rc<Host>, entry: &Rc<Entry>, previous: Option<(Rc<Entry>, Kind)>) {
    let mut s = w.navigation.borrow_mut();
    s.latest = Some(entry.clone());
    s.activated = previous.map(|(e, kind)| (Some(e), kind));
    drop(s);
    list_entries(w);
}

/// A page's own document was shown by a navigation of type `kind` ("navigate", "reload" or
/// "back_forward", as Navigation Timing has it); the browser knows what it was at before.
pub fn page_activated(w: &Rc<Host>, kind: &str) {
    let kind = match kind {
        "reload" => Kind::Reload,
        "back_forward" => Kind::Traverse,
        _ => Kind::Push,
    };
    w.navigation.borrow_mut().activated = Some((None, kind));
}

/// Make the entry list if there is none yet: a document that was the initial about:blank one
/// has entries once `document.open()` made it another.
fn list_entries(w: &Host) {
    if !enabled(w) || w.navigation.borrow().current.is_some() {
        return;
    }
    let Some(latest) = w.navigation.borrow().latest.clone() else { return };
    let (entries, current) = visible_entries(w, &latest);
    let mut s = w.navigation.borrow_mut();
    s.entries = entries.into_iter().map(|entry| Item { entry, object: None }).collect();
    s.current = Some(current);
}

/// The entry window `w`'s document is at.
pub fn latest_entry(w: &Rc<Host>) -> Option<Rc<Entry>> {
    w.navigation.borrow().latest.clone()
}

/// A NavigationHistoryEntry for `entry` (in window `w`'s realm).
fn new_entry_object(vm: &mut Vm, w: &Host, entry: &Rc<Entry>) -> ObjRef {
    let o = vm.new_host_object(
        Some(w.proto(C::NavigationHistoryEntry)),
        C::NavigationHistoryEntry as u32,
        0,
        false,
    );
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.native = Some(Box::new(entry.clone()));
    }
    o
}

/// The object of the `i`th entry of window `w`'s list.
fn entry_object(vm: &mut Vm, w: &Host, i: usize) -> Option<ObjRef> {
    let (entry, object) = {
        let s = w.navigation.borrow();
        let item = s.entries.get(i)?;
        (item.entry.clone(), item.object)
    };
    if let Some(o) = object {
        return Some(o);
    }
    let o = new_entry_object(vm, w, &entry);
    if let Some(item) = w.navigation.borrow_mut().entries.get_mut(i) {
        item.object = Some(o);
    }
    Some(o)
}

fn current_object(vm: &mut Vm, w: &Host) -> Option<ObjRef> {
    let i = w.navigation.borrow().current?;
    entry_object(vm, w, i)
}

/// "Update the navigation API entries for a same-document navigation": window `w`'s document
/// is at `entry` now. Fires `currententrychange` and `dispose`, then runs the handlers of the
/// navigation's `navigate` event.
pub fn entry_changed(vm: &mut Vm, w: &Rc<Host>, entry: &Rc<Entry>, kind: Kind) {
    w.navigation.borrow_mut().latest = Some(entry.clone());
    if !enabled(w) {
        return;
    }
    if w.navigation.borrow().current.is_none() {
        list_entries(w);
        return;
    }
    if w.navigation.borrow().object.is_none() {
        // Script hasn't seen any of it.
        update_list(w, entry, kind);
        return;
    }
    let done = without_checkpoints(vm, w, |vm| {
        let from = current_object(vm, w);
        let disposed = update_list(w, entry, kind);
        let (ongoing, call) = {
            let s = w.navigation.borrow();
            (s.ongoing.clone(), s.call.clone())
        };
        // (Before the events, whose listeners may start another navigation.)
        if let Some(call) = &call {
            notify_committed(vm, w, call);
        }
        fire_entry_change(vm, w, Some(kind), from);
        for o in disposed {
            dispose(vm, w, o);
        }
        if let Some(ongoing) = ongoing {
            run_handlers(vm, w, &ongoing);
        }
    });
    done.unwrap_or_default()
}

/// The list's part of it; the objects of the entries that left the list.
fn update_list(w: &Host, entry: &Rc<Entry>, kind: Kind) -> Vec<ObjRef> {
    let mut s = w.navigation.borrow_mut();
    let Some(current) = s.current else { return Vec::new() };
    let new = Item { entry: entry.clone(), object: None };
    match kind {
        Kind::Traverse => {
            if let Some(i) = s.index_of(entry) {
                s.current = Some(i);
            }
            Vec::new()
        }
        Kind::Reload => Vec::new(),
        Kind::Push => {
            let end = s.entries.len().min(current + 1);
            let gone = s.entries.split_off(end);
            s.entries.push(new);
            s.current = Some(s.entries.len() - 1);
            gone.into_iter().filter_map(|i| i.object).collect()
        }
        Kind::Replace => match s.entries.get_mut(current) {
            Some(item) => std::mem::replace(item, new).object.into_iter().collect(),
            None => Vec::new(),
        },
    }
}

/// Window `h`'s navigable got a new entry, which ended the entries after the current step of
/// every navigable around it: the other windows' lists lose them too (as in other browsers;
/// the standard leaves it open, whatwg/html issue 8620).
pub fn entries_pruned(vm: &mut Vm, h: &Rc<Host>) {
    let own = h.frames.borrow().nav.clone();
    for nav in history::navigables(h) {
        let Some(w) = nav.host().filter(|_| !Rc::ptr_eq(&nav, &own)) else { continue };
        let gone: Vec<ObjRef> = {
            let mut s = w.navigation.borrow_mut();
            let State { entries, current, .. } = &mut *s;
            let kept = nav.entries.borrow();
            let mut i = 0;
            let mut gone = Vec::new();
            entries.retain(|item| {
                // (An entry a new one replaced isn't the navigable's any more either, but it
                // is never after the current one.)
                let keep = current.is_none_or(|c| i <= c) || kept.iter().any(|e| Rc::ptr_eq(e, &item.entry));
                i += 1;
                if !keep {
                    gone.extend(item.object);
                }
                keep
            });
            gone
        };
        let kept: Vec<Value> = gone.iter().copied().map(Value::Object).collect();
        within(vm, &w, (), |vm| {
            vm.with_roots(kept, |vm| {
                for o in gone {
                    dispose(vm, &w, o);
                }
            })
        });
    }
}

fn dispose(vm: &mut Vm, w: &Rc<Host>, entry: ObjRef) {
    let e = events::trusted_event(vm, w, C::Event, "dispose", false, false);
    fire_event(vm, w, e, entry);
}

/// Fire `currententrychange` (`kind`: None for `updateCurrentEntry()`).
fn fire_entry_change(vm: &mut Vm, w: &Rc<Host>, kind: Option<Kind>, from: Option<ObjRef>) {
    let (Some(target), Some(from)) = (w.navigation.borrow().object, from) else { return };
    let class = C::NavigationCurrentEntryChangeEvent;
    let e = events::trusted_event(vm, w, class, "currententrychange", false, false);
    events::set_field(vm, e, "navigationType", kind.map_or(Value::Null, |k| js(k.name())));
    events::set_field(vm, e, "from", Value::Object(from));
    fire_event(vm, w, e, target);
}

fn fire_event(vm: &mut Vm, w: &Rc<Host>, e: ObjRef, target: ObjRef) -> bool {
    events::uncomposed(vm, e);
    // (The events of a task's have no other roots.)
    let kept = [Value::Object(e), Value::Object(target)];
    match vm.with_roots(kept, |vm| events::dispatch(vm, w, e, Value::Object(target))) {
        Ok(proceed) => proceed,
        Err(err) => {
            events::report_exception(vm, err);
            true
        }
    }
}

/// Run `f` in window `w`'s realm as if a script were running ("prepare to run script"): the
/// microtasks wait until it is done, so that listeners, handlers and promise reactions come in
/// the same order whether or not a script started the navigation.
fn without_checkpoints<T>(vm: &mut Vm, w: &Rc<Host>, f: impl FnOnce(&mut Vm) -> T) -> Option<T> {
    let realm = w.frames.borrow().realm;
    let r = vm.try_in_realm(realm, |vm| vm.with_script_running(f));
    // "Clean up after running script".
    if vm.stack_empty() {
        vm.run_jobs();
    }
    r
}

// ---- ongoing navigation tracking (HTML §7.2.6.8) ----

/// A promise that never reports its rejection as unhandled ("mark as handled").
fn handled_promise(vm: &mut Vm) -> ObjRef {
    let p = vm.new_promise(None);
    vm.mark_promise_handled(p);
    p
}

/// "Set up a navigate/reload API method tracker", or "add an upcoming traverse API method
/// tracker" (with a `key`).
fn new_tracker(
    vm: &mut Vm,
    w: &Rc<Host>,
    key: Option<String>,
    info: Value,
    state: Option<Option<Rc<Serialized>>>,
) -> Rc<Tracker> {
    let pending = key.is_none() && enabled(w);
    Rc::new(Tracker {
        key,
        info,
        state: RefCell::new(state),
        committed_to: Cell::new(None),
        committed: vm.new_promise(None),
        finished: handled_promise(vm),
        pending: Cell::new(pending),
    })
}

/// "Clean up" a tracker.
fn forget(w: &Host, call: &Rc<Tracker>) {
    let mut s = w.navigation.borrow_mut();
    if s.call.as_ref().is_some_and(|c| Rc::ptr_eq(c, call)) {
        s.call = None;
    } else {
        s.upcoming.retain(|c| !Rc::ptr_eq(c, call));
    }
}

/// "Notify about the committed-to entry".
fn notify_committed(vm: &mut Vm, w: &Rc<Host>, call: &Rc<Tracker>) {
    let Some(o) = current_object(vm, w) else { return };
    call.committed_to.set(Some(o));
    if let Some(state) = call.state.borrow_mut().take() {
        let s = w.navigation.borrow();
        if let Some(item) = s.current.and_then(|i| s.entries.get(i)) {
            *item.entry.nav_state.borrow_mut() = state;
        }
    }
    vm.fulfill_promise(call.committed, Value::Object(o));
}

/// "Reject the finished promise".
fn reject_call(vm: &mut Vm, w: &Host, call: &Rc<Tracker>, reason: Value) {
    vm.reject_promise(call.committed, reason.clone());
    vm.reject_promise(call.finished, reason);
    forget(w, call);
}

/// A traversal that window `w`'s `navigation` asked for doesn't happen.
pub fn reject_traversal(vm: &mut Vm, w: &Rc<Host>, key: &str, name: &str, message: &str) {
    let call = w.navigation.borrow().upcoming.iter().find(|c| c.key.as_deref() == Some(key)).cloned();
    let Some(call) = call else { return };
    within(vm, w, (), |vm| {
        let reason = make(vm, name, message);
        reject_call(vm, w, &call, reason);
    });
}

/// "Abort a NavigateEvent".
fn abort(vm: &mut Vm, w: &Rc<Host>, ongoing: &Rc<Ongoing>, reason: Value) {
    let (target, call) = {
        let mut s = w.navigation.borrow_mut();
        s.ongoing = None;
        (s.object, s.call.clone())
    };
    ongoing.aborted.set(true);
    let transition = w.navigation.borrow().transition;
    let kept = [Some(ongoing.signal), transition, target].into_iter().flatten().map(Value::Object);
    let kept: Vec<Value> = kept.chain([reason.clone()]).collect();
    vm.with_roots(kept, |vm| abort_with(vm, w, ongoing, reason, call, target));
}

fn abort_with(
    vm: &mut Vm,
    w: &Rc<Host>,
    ongoing: &Ongoing,
    reason: Value,
    call: Option<Rc<Tracker>>,
    target: Option<ObjRef>,
) {
    if let Err(e) = crate::net::signal_abort(vm, ongoing.signal, reason.clone()) {
        events::report_exception(vm, e);
    }
    if let Some(call) = call {
        reject_call(vm, w, &call, reason.clone());
    }
    if let Some(target) = target {
        let e = events::trusted_event(vm, w, C::ErrorEvent, "navigateerror", false, false);
        events::set_error(vm, w, e, &reason);
        fire_event(vm, w, e, target);
    }
    let transition = w.navigation.borrow_mut().transition.take();
    if let Some(t) = transition {
        for i in [TRANSITION_COMMITTED, TRANSITION_FINISHED] {
            if let Some(p) = transition_promise(vm, t, i) {
                vm.reject_promise(p, reason.clone());
            }
        }
    }
}

/// "Inform the navigation API about aborting navigation" in window `w`: something else takes
/// the place of what the window's navigation was about.
pub fn abort_ongoing(vm: &mut Vm, w: &Rc<Host>) {
    // (A `navigateerror` listener may start another navigation, which is aborted in its turn.)
    loop {
        let Some(ongoing) = w.navigation.borrow().ongoing.clone() else { return };
        let aborted = limited(vm, w, |vm| {
            within(vm, w, (), |vm| {
                w.navigation.borrow_mut().focus_changed = false;
                events::cancel_dispatched(vm, ongoing.event);
                let reason = make(vm, "AbortError", "the navigation was aborted");
                abort(vm, w, &ongoing, reason);
            })
        });
        let same = w.navigation.borrow().ongoing.as_ref().is_some_and(|o| Rc::ptr_eq(o, &ongoing));
        if same || aborted.is_none() {
            ongoing.aborted.set(true);
            leaving(w);
            return;
        }
    }
}

/// "Inform the navigation API about child navigable destruction": window `w`'s frame goes away.
pub fn navigable_destroyed(vm: &mut Vm, w: &Rc<Host>) {
    let (call, upcoming) = {
        let s = w.navigation.borrow();
        (s.call.clone(), s.upcoming.clone())
    };
    // (No window is left to hear of their rejections.)
    for call in call.iter().chain(&upcoming) {
        vm.mark_promise_handled(call.committed);
    }
    abort_ongoing(vm, w);
    within(vm, w, (), |vm| {
        for call in upcoming {
            let reason = make(vm, "AbortError", "the frame was removed");
            reject_call(vm, w, &call, reason);
        }
    });
}

/// Another document takes the place of window `w`'s: the navigation succeeded, so its `navigate`
/// event isn't aborted (HTML §7.4.6.1 "apply the history step").
pub fn leaving(w: &Host) {
    let mut s = w.navigation.borrow_mut();
    s.ongoing = None;
    s.call = None;
}

/// The focus update steps moved the focus in window `w` (HTML §6.6.4).
pub fn focus_changed(w: &Host) {
    w.navigation.borrow_mut().focus_changed = true;
}

// ---- firing the navigate event (HTML §7.2.6.10.4) ----

/// "Fire a push/replace/reload navigate event" (or, for a link with a `download` attribute, "a
/// download request navigate event") at window `w`'s Navigation. Returns whether the
/// navigation goes on.
pub fn fire_navigate(
    vm: &mut Vm,
    w: &Rc<Host>,
    kind: Kind,
    url: &Url,
    same_document: bool,
    mut by: Initiation,
) -> bool {
    abort_ongoing(vm, w);
    if !enabled(w) {
        if let Some(call) = by.call.take() {
            call.pending.set(false);
        }
        return !destroyed(w);
    }
    list_entries(w);
    if w.navigation.borrow().object.is_none() {
        // No script can have asked for the event.
        return true;
    }
    let outcome = limited(vm, w, |vm| {
        within(vm, w, Outcome::Canceled, |vm| {
            let state = by.state.take().flatten();
            let to =
                Destination { url: RefCell::new(url.clone()), state: RefCell::new(state), same_document };
            let destination = new_destination(vm, w, to, None);
            fire(vm, w, kind, destination, None, by)
        })
    });
    if outcome.is_none() {
        w.console.borrow_mut().push("navigate events led to too many navigations; one was stopped".into());
    }
    outcome == Some(Outcome::Continue)
}

/// "Fire a traverse navigate event" at window `w`'s Navigation, for a traversal to `entry`.
pub fn fire_traverse(vm: &mut Vm, w: &Rc<Host>, entry: &Rc<Entry>, involvement: UserInvolvement) -> Outcome {
    if !enabled(w) || w.navigation.borrow().object.is_none() {
        return Outcome::Continue;
    }
    abort_ongoing(vm, w);
    if !enabled(w) {
        return Outcome::Canceled;
    }
    let outcome = limited(vm, w, |vm| {
        within(vm, w, Outcome::Canceled, |vm| {
            let i = w.navigation.borrow().index_of(entry);
            let object = i.and_then(|i| entry_object(vm, w, i));
            let to = Destination {
                url: RefCell::new(entry.url.borrow().clone()),
                state: RefCell::new(entry.nav_state.borrow().clone()),
                same_document: entry.doc.get() == w.frames.borrow().doc_id,
            };
            let destination = new_destination(vm, w, to, object);
            let by = Initiation { involvement, ..Default::default() };
            fire(vm, w, Kind::Traverse, destination, Some(entry.clone()), by)
        })
    });
    outcome.unwrap_or(Outcome::Canceled)
}

/// The "inner navigate event firing algorithm", in window `w`'s realm.
fn fire(
    vm: &mut Vm,
    w: &Rc<Host>,
    kind: Kind,
    destination: ObjRef,
    entry: Option<Rc<Entry>>,
    by: Initiation,
) -> Outcome {
    let Some(target) = w.navigation.borrow().object else { return Outcome::Continue };
    let Some((url, same_document)) =
        destination_of(vm, destination, |d| (d.url.borrow().clone(), d.same_document))
    else {
        return Outcome::Continue;
    };
    let mut call = by.call;
    {
        let mut s = w.navigation.borrow_mut();
        if let Some(entry) = &entry {
            let i = s.upcoming.iter().position(|c| c.key.as_ref() == Some(&entry.key));
            call = i.map(|i| s.upcoming.remove(i));
        }
        s.call = call.clone();
    }
    if let Some(call) = &call {
        call.pending.set(false);
    }
    let top_level = crate::frames::parent_of(w).is_none();
    let current_url = w.url.borrow().clone();
    let can_intercept = history::can_rewrite(&current_url, &url) && (same_document || kind != Kind::Traverse);
    let cancelable = kind != Kind::Traverse
        || top_level
            && same_document
            && (by.involvement != UserInvolvement::BrowserUi
                || crate::close_watcher::has_history_action_activation(w));
    let hash_change = by.classic.is_none()
        && same_document
        && url.href_without_fragment() == current_url.href_without_fragment()
        && url.fragment() != current_url.fragment();
    let element = by.element.and_then(|n| source_element(vm, w, n)).unwrap_or(Value::Null);
    let form =
        by.form.map_or(Value::Null, |entries| Value::Object(crate::blob::form_data_of(vm, w, entries)));
    let signal = crate::net::new_signal(vm, w);
    let e = events::trusted_event(vm, w, C::NavigateEvent, "navigate", false, cancelable);
    for (name, value) in [
        ("navigationType", js(kind.name())),
        ("destination", Value::Object(destination)),
        ("canIntercept", Value::Bool(can_intercept)),
        ("userInitiated", Value::Bool(by.involvement != UserInvolvement::None)),
        ("hashChange", Value::Bool(hash_change)),
        ("signal", Value::Object(signal)),
        ("formData", form),
        ("downloadRequest", by.download.map_or(Value::Null, |d| js(&d))),
        ("info", call.as_ref().map_or(Value::Undefined, |c| c.info.clone())),
        ("sourceElement", element),
    ] {
        events::set_field(vm, e, name, value);
    }
    let ongoing = Rc::new(Ongoing {
        event: e,
        destination,
        signal,
        interception: Cell::new(Interception::None),
        precommit_handlers: RefCell::default(),
        handlers: RefCell::default(),
        manual_focus: Cell::new(false),
        manual_scroll: Cell::new(false),
        scrolls: crate::scroll::count(w),
        kind,
        classic: by.classic,
        entry,
        call: RefCell::new(call),
        aborted: Cell::new(false),
        waiting: Cell::new(0),
        phase: Cell::new(0),
    });
    {
        let mut s = w.navigation.borrow_mut();
        s.ongoing = Some(ongoing.clone());
        s.focus_changed = false;
    }
    if !fire_event(vm, w, e, target) {
        if kind == Kind::Traverse {
            crate::close_watcher::consume_history_action_activation(w);
        }
        if !ongoing.aborted.get() {
            abort_ongoing(vm, w);
        }
        return Outcome::Canceled;
    }
    if destroyed(w) {
        return Outcome::Canceled;
    }
    let intercepted = ongoing.interception.get() != Interception::None;
    if intercepted {
        let transition = new_transition(vm, w, kind, destination);
        w.navigation.borrow_mut().transition = Some(transition);
    }
    let precommit = std::mem::take(&mut *ongoing.precommit_handlers.borrow_mut());
    if precommit.is_empty() {
        commit(vm, w, &ongoing);
    } else {
        without_checkpoints(vm, w, |vm| {
            let controller = new_controller(vm, w, e);
            let promises = precommit.iter().map(|f| invoke(vm, f, vec![Value::Object(controller)])).collect();
            wait_for_all(vm, &ongoing, promises);
        });
    }
    if intercepted {
        Outcome::Intercepted
    } else {
        Outcome::Continue
    }
}

/// The source element `n` of a navigation of window `w`, if `w`'s document may see it.
fn source_element(vm: &mut Vm, w: &Rc<Host>, n: NodeRef) -> Option<Value> {
    let owner = crate::frames::doc_window(w, n.doc)?;
    if !crate::frames::same_origin_domain(&owner, w) {
        return None;
    }
    within(vm, &owner, None, |vm| {
        let e = wrap(vm, &owner, n).ok()?;
        let document = vm.realm.global;
        // (As the document sees it: the host of the shadow tree it is in.)
        events::retarget(vm, &owner, &e, &Value::Object(document)).ok()
    })
}

/// "Commit a navigate event".
fn commit(vm: &mut Vm, w: &Rc<Host>, ongoing: &Rc<Ongoing>) {
    if destroyed(w) || ongoing.aborted.get() {
        return;
    }
    let intercepted = ongoing.interception.get() != Interception::None;
    let destination = destination_of(vm, ongoing.destination, |d| (d.url.borrow().clone(), d.same_document));
    let Some((url, same_document)) = destination else { return };
    without_checkpoints(vm, w, |vm| {
        if intercepted {
            ongoing.interception.set(Interception::Committed);
            match event_kind(vm, ongoing.event) {
                kind @ (Kind::Push | Kind::Replace) => {
                    // (Without one, history.state becomes null, as in other browsers.)
                    let classic = Some(ongoing.classic.clone());
                    if let Err(e) = history::update_entry(vm, w, url, classic, kind == Kind::Push) {
                        events::report_exception(vm, e);
                    }
                }
                Kind::Reload => {
                    if let Some(entry) = latest_entry(w) {
                        entry_changed(vm, w, &entry, Kind::Reload);
                    }
                }
                Kind::Traverse => {
                    if let Some(entry) = &ongoing.entry {
                        history::queue_traversal(w, history::Jump::Resume(entry.step), None);
                    }
                }
            }
        }
        let transition = w.navigation.borrow().transition;
        if let Some(p) = transition.and_then(|t| transition_promise(vm, t, TRANSITION_COMMITTED)) {
            vm.fulfill_promise(p, Value::Undefined);
        }
        if !intercepted && !same_document {
            if let Some(call) = &*ongoing.call.borrow() {
                forget(w, call);
            }
        }
    });
}

/// Call a handler of `intercept()`'s: the promise it gives (WebIDL §3.10: whatever it returns
/// or throws becomes one).
fn invoke(vm: &mut Vm, f: &Value, args: Vec<Value>) -> ObjRef {
    let r = vm.call(f, Value::Undefined, args);
    let promise = Value::Object(vm.realm.promise_ctor);
    match r.and_then(|v| vm.promise_resolve(&promise, v)) {
        Ok(Value::Object(p)) => p,
        Ok(_) => vm.new_promise(None),
        Err(e) => {
            let p = vm.new_promise(None);
            vm.reject_promise(p, e);
            p
        }
    }
}

/// The "navigate event intercept commit handler steps".
fn run_handlers(vm: &mut Vm, w: &Rc<Host>, ongoing: &Rc<Ongoing>) {
    if destroyed(w) {
        return;
    }
    let handlers = std::mem::take(&mut *ongoing.handlers.borrow_mut());
    let mut promises: Vec<ObjRef> = handlers.iter().map(|f| invoke(vm, f, Vec::new())).collect();
    if promises.is_empty() {
        // (So that it takes as long as with a handler that is done at once.)
        let p = vm.new_promise(None);
        vm.fulfill_promise(p, Value::Undefined);
        promises.push(p);
    }
    wait_for_all(vm, ongoing, promises);
}

/// WebIDL §3.2.23 "wait for all": [`settled`] hears about each promise.
fn wait_for_all(vm: &mut Vm, ongoing: &Rc<Ongoing>, promises: Vec<ObjRef>) {
    let phase = ongoing.phase.get() + 1;
    ongoing.phase.set(phase);
    ongoing.waiting.set(promises.len());
    for p in promises {
        let slots = |fulfilled: bool| {
            vec![Value::Object(ongoing.event), Value::Number(phase as f64), Value::Bool(fulfilled)]
        };
        let ok = native_with(vm, "", 1, settled, false, slots(true));
        let err = native_with(vm, "", 1, settled, false, slots(false));
        vm.perform_then(p, Value::Object(ok), Value::Object(err), None);
    }
}

/// A promise of a handler settled.
fn settled(vm: &mut Vm, c: NativeCall) -> R {
    let slots = callee_slots(vm, c.callee);
    let [Value::Object(event), Value::Number(phase), Value::Bool(fulfilled)] = slots[..] else {
        return Ok(Value::Undefined);
    };
    let w = host(vm)?;
    let ongoing = w.navigation.borrow().ongoing.clone();
    // (An event that isn't the ongoing one was aborted.)
    let Some(ongoing) = ongoing.filter(|o| o.event == event && o.phase.get() as f64 == phase) else {
        return Ok(Value::Undefined);
    };
    if destroyed(&w) {
        return Ok(Value::Undefined);
    }
    let precommit = ongoing.interception.get() == Interception::Intercepted;
    if !fulfilled {
        // "Process navigate event handler failure".
        ongoing.phase.set(ongoing.phase.get() + 1);
        if !precommit {
            finish(vm, &w, &ongoing, false);
        }
        abort(vm, &w, &ongoing, c.arg(0));
        return Ok(Value::Undefined);
    }
    ongoing.waiting.set(ongoing.waiting.get().saturating_sub(1));
    if ongoing.waiting.get() > 0 {
        return Ok(Value::Undefined);
    }
    if precommit {
        commit(vm, &w, &ongoing);
        return Ok(Value::Undefined);
    }
    w.navigation.borrow_mut().ongoing = None;
    finish(vm, &w, &ongoing, true);
    // (The focus events' listeners may have removed the frame.)
    let call = ongoing.call.borrow().clone();
    if let Some(call) = call {
        if let Some(entry) = call.committed_to.get() {
            vm.fulfill_promise(call.finished, Value::Object(entry));
        }
        forget(&w, &call);
    }
    let target = w.navigation.borrow().object;
    if let Some(target) = target {
        let e = events::trusted_event(vm, &w, C::Event, "navigatesuccess", false, false);
        fire_event(vm, &w, e, target);
    }
    let transition = w.navigation.borrow_mut().transition.take();
    if let Some(p) = transition.and_then(|t| transition_promise(vm, t, TRANSITION_FINISHED)) {
        vm.fulfill_promise(p, Value::Undefined);
    }
    Ok(Value::Undefined)
}

// ---- scroll and focus (HTML §7.2.6.10.5) ----

/// "Finish" a navigate event.
fn finish(vm: &mut Vm, w: &Rc<Host>, ongoing: &Rc<Ongoing>, fulfilled: bool) {
    if ongoing.interception.get() == Interception::None {
        return;
    }
    // "Potentially reset the focus".
    let changed = std::mem::take(&mut w.navigation.borrow_mut().focus_changed);
    if !changed && !ongoing.manual_focus.get() {
        if let Err(e) = crate::focus::reset(vm, w) {
            events::report_exception(vm, e);
        }
    }
    // "Potentially process scroll behavior".
    if fulfilled && ongoing.interception.get() == Interception::Committed && !ongoing.manual_scroll.get() {
        process_scroll(vm, w, ongoing);
    }
    ongoing.interception.set(Interception::Finished);
}

/// "Process scroll behavior" of window `w`'s navigate event.
fn process_scroll(vm: &mut Vm, w: &Rc<Host>, ongoing: &Ongoing) {
    ongoing.interception.set(Interception::Scrolled);
    let traversal = (ongoing.kind == Kind::Traverse).then_some(ongoing.scrolls);
    if let Err(e) = crate::scroll::after_navigation(vm, w, traversal) {
        events::report_exception(vm, e);
    }
}

// ---- the Navigation interface (HTML §7.2.6.2) ----

/// The window's `navigation`.
pub fn getter(vm: &mut Vm, _: NativeCall) -> R {
    let w = host(vm)?;
    Ok(Value::Object(object(vm, &w)))
}

/// Window `w`'s Navigation object (in its realm).
pub fn object(vm: &mut Vm, w: &Rc<Host>) -> ObjRef {
    if let Some(o) = w.navigation.borrow().object {
        return o;
    }
    let o = vm.new_host_object(Some(w.proto(C::Navigation)), C::Navigation as u32, 0, false);
    w.navigation.borrow_mut().object = Some(o);
    list_entries(w);
    activate(vm, w);
    o
}

/// Make the window's NavigationActivation (HTML §7.4.6.2 "update document for history step
/// application").
fn activate(vm: &mut Vm, w: &Rc<Host>) {
    if !enabled(w) {
        return;
    }
    let Some((previous, kind)) = w.navigation.borrow_mut().activated.take() else { return };
    let from = previous.and_then(|p| {
        let i = w.navigation.borrow().index_of(&p);
        if let Some(i) = i {
            return entry_object(vm, w, i);
        }
        let same = p.origin.borrow().same(&w.frames.borrow().origin);
        (kind == Kind::Replace && same && !p.initial_blank.get()).then(|| new_entry_object(vm, w, &p))
    });
    let entry = current_object(vm, w);
    let object = |o: Option<ObjRef>| o.map_or(Value::Null, Value::Object);
    let o =
        vm.new_host_object(Some(w.proto(C::NavigationActivation)), C::NavigationActivation as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![object(from), object(entry), js(kind.name())];
    }
    w.navigation.borrow_mut().activation = Some(o);
}

fn this(vm: &mut Vm, c: &NativeCall) -> JsResult<Rc<Host>> {
    this_of(vm, &c.this, C::Navigation)?;
    let w = host(vm)?;
    list_entries(&w);
    Ok(w)
}

fn slot_of(vm: &mut Vm, c: &NativeCall, class: C, i: usize) -> R {
    this_of(vm, &c.this, class)?;
    let Value::Object(o) = c.this else { return Ok(Value::Undefined) };
    Ok(vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or_default())
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "entries", 0, |vm, c| {
        let w = this(vm, &c)?;
        let n = if enabled(&w) { w.navigation.borrow().entries.len() } else { 0 };
        let entries = (0..n).filter_map(|i| entry_object(vm, &w, i)).map(Value::Object).collect();
        Ok(Value::Object(vm.new_array(entries)))
    });
    attr(
        vm,
        proto,
        "currentEntry",
        |vm, c| {
            let w = this(vm, &c)?;
            if !enabled(&w) {
                return Ok(Value::Null);
            }
            Ok(current_object(vm, &w).map_or(Value::Null, Value::Object))
        },
        None,
    );
    op(vm, proto, "updateCurrentEntry", 1, |vm, c| {
        let w = this(vm, &c)?;
        // NavigationUpdateCurrentEntryOptions, whose `state` is required.
        let state = dict_get(vm, &c.arg(0), "state")?;
        if state.is_undefined() {
            return vm.type_error("updateCurrentEntry() needs a state");
        }
        let current = if enabled(&w) { current_object(vm, &w) } else { None };
        let Some(current) = current else {
            return throw(vm, "InvalidStateError", "there is no current entry");
        };
        let state = vm.structured_serialize_for_storage(&state)?;
        if let Some(entry) = entry_of(vm, current) {
            *entry.nav_state.borrow_mut() = Some(Rc::new(state));
        }
        fire_entry_change(vm, &w, None, Some(current));
        Ok(Value::Undefined)
    });
    attr(
        vm,
        proto,
        "transition",
        |vm, c| {
            let w = this(vm, &c)?;
            let t = w.navigation.borrow().transition;
            Ok(t.map_or(Value::Null, Value::Object))
        },
        None,
    );
    attr(
        vm,
        proto,
        "activation",
        |vm, c| {
            let w = this(vm, &c)?;
            let a = w.navigation.borrow().activation;
            Ok(a.map_or(Value::Null, Value::Object))
        },
        None,
    );
    attr(vm, proto, "canGoBack", |vm, c| this(vm, &c).map(|w| Value::Bool(beside(&w, -1).is_some())), None);
    attr(vm, proto, "canGoForward", |vm, c| this(vm, &c).map(|w| Value::Bool(beside(&w, 1).is_some())), None);
    op(vm, proto, "navigate", 1, navigate);
    op(vm, proto, "reload", 0, reload);
    op(vm, proto, "traverseTo", 1, |vm, c| {
        let w = this(vm, &c)?;
        let key = rstr(vm, &c.arg(0))?;
        let info = dict_get(vm, &c.arg(1), "info")?;
        let known = enabled(&w) && w.navigation.borrow().entries.iter().any(|i| i.entry.key == key);
        traverse(vm, &w, known.then_some(key), info)
    });
    op(vm, proto, "back", 0, |vm, c| {
        let w = this(vm, &c)?;
        let info = dict_get(vm, &c.arg(0), "info")?;
        traverse(vm, &w, beside(&w, -1), info)
    });
    op(vm, proto, "forward", 0, |vm, c| {
        let w = this(vm, &c)?;
        let info = dict_get(vm, &c.arg(0), "info")?;
        traverse(vm, &w, beside(&w, 1), info)
    });
    events::setup_named_handlers(
        vm,
        proto,
        &["onnavigate", "onnavigatesuccess", "onnavigateerror", "oncurrententrychange"],
    );
}

/// The key of the entry before (-1) or after (1) window `w`'s current one, if there is one.
fn beside(w: &Host, delta: isize) -> Option<String> {
    if !enabled(w) {
        return None;
    }
    let s = w.navigation.borrow();
    s.entries.get(s.current?.checked_add_signed(delta)?).map(|i| i.entry.key.clone())
}

/// A NavigationResult.
fn result(vm: &mut Vm, committed: ObjRef, finished: ObjRef) -> R {
    let o = vm.new_object();
    crate::idl::json_field(vm, o, "committed", Value::Object(committed))?;
    crate::idl::json_field(vm, o, "finished", Value::Object(finished))?;
    Ok(Value::Object(o))
}

/// "An early error result for" an exception.
fn early_error(vm: &mut Vm, e: Value) -> R {
    let (committed, finished) = (vm.new_promise(None), vm.new_promise(None));
    vm.reject_promise(committed, e.clone());
    vm.reject_promise(finished, e);
    result(vm, committed, finished)
}

fn early_dom_error(vm: &mut Vm, name: &str, message: &str) -> R {
    let e = make(vm, name, message);
    early_error(vm, e)
}

/// The "navigation API method tracker-derived result".
fn result_of(vm: &mut Vm, call: &Tracker) -> R {
    if call.pending.get() {
        return early_dom_error(vm, "AbortError", "the navigation didn't start");
    }
    result(vm, call.committed, call.finished)
}

/// Why window `w`'s document can't be navigated, if it can't.
fn inactive(w: &Host) -> Option<&'static str> {
    let f = w.frames.borrow();
    if f.destroyed {
        Some("the document isn't fully active")
    } else if f.unloading {
        Some("the document is being unloaded")
    } else {
        None
    }
}

/// `options.history`, a NavigationHistoryBehavior.
fn history_option(vm: &mut Vm, options: &Value) -> JsResult<Option<Kind>> {
    match dict_get(vm, options, "history")? {
        Value::Undefined => Ok(None),
        v => match rstr(vm, &v)?.as_str() {
            "auto" => Ok(None),
            "push" => Ok(Some(Kind::Push)),
            "replace" => Ok(Some(Kind::Replace)),
            _ => vm.type_error("history must be \"auto\", \"push\" or \"replace\""),
        },
    }
}

/// `url` parsed against window `w`'s document.
fn parse(w: &Host, url: &str) -> Option<Url> {
    Url::parse_with_base(url, Some(&base_url(w, w.main()))).ok()
}

/// `navigation.navigate(url, options)`.
fn navigate(vm: &mut Vm, c: NativeCall) -> R {
    let w = this(vm, &c)?;
    let url = rstr(vm, &c.arg(0))?;
    let options = c.arg(1);
    let info = dict_get(vm, &options, "info")?;
    let how = history_option(vm, &options)?;
    let state = dict_get(vm, &options, "state")?;
    let Some(url) = parse(&w, &url) else {
        return early_dom_error(vm, "SyntaxError", &format!("'{url}' is not a valid URL"));
    };
    if crate::script_url::is(&url) {
        return early_dom_error(vm, "NotSupportedError", "navigate() doesn't run javascript: URLs");
    }
    if how == Some(Kind::Push) && w.frames.borrow().initial_blank {
        return early_dom_error(vm, "NotSupportedError", "the initial about:blank document is replaced");
    }
    let state = match vm.structured_serialize_for_storage(&state) {
        Ok(s) => Some(Rc::new(s)),
        Err(e) => return early_error(vm, e),
    };
    if let Some(why) = inactive(&w) {
        return early_dom_error(vm, "InvalidStateError", why);
    }
    let call = new_tracker(vm, &w, None, info, Some(state.clone()));
    let by = Initiation { state: Some(state), call: Some(call.clone()), ..Default::default() };
    crate::frames::navigate_by(vm, &w, &w, url, how, by);
    result_of(vm, &call)
}

/// `navigation.reload(options)`.
fn reload(vm: &mut Vm, c: NativeCall) -> R {
    let w = this(vm, &c)?;
    let options = c.arg(0);
    let info = dict_get(vm, &options, "info")?;
    let state = dict_get(vm, &options, "state")?;
    let state = if state.is_undefined() {
        latest_entry(&w).and_then(|e| e.nav_state.borrow().clone())
    } else {
        match vm.structured_serialize_for_storage(&state) {
            Ok(s) => Some(Rc::new(s)),
            Err(e) => return early_error(vm, e),
        }
    };
    if let Some(why) = inactive(&w) {
        return early_dom_error(vm, "InvalidStateError", why);
    }
    let call = new_tracker(vm, &w, None, info, Some(state.clone()));
    let by = Initiation { state: Some(state), call: Some(call.clone()), ..Default::default() };
    crate::frames::reload(vm, &w, &w, by);
    result_of(vm, &call)
}

/// "Perform a navigation API traversal" to the entry with key `key` (None: there is none).
fn traverse(vm: &mut Vm, w: &Rc<Host>, key: Option<String>, info: Value) -> R {
    let Some(key) = key else {
        return early_dom_error(vm, "InvalidStateError", "there is no such entry");
    };
    if let Some(why) = inactive(w) {
        return early_dom_error(vm, "InvalidStateError", why);
    }
    if latest_entry(w).is_some_and(|e| e.key == key) {
        let entry = current_object(vm, w).map_or(Value::Null, Value::Object);
        let (committed, finished) = (vm.new_promise(None), vm.new_promise(None));
        vm.fulfill_promise(committed, entry.clone());
        vm.fulfill_promise(finished, entry);
        return result(vm, committed, finished);
    }
    let known = w.navigation.borrow().upcoming.iter().find(|c| c.key.as_ref() == Some(&key)).cloned();
    if let Some(call) = known {
        return result_of(vm, &call);
    }
    let call = new_tracker(vm, w, Some(key.clone()), info, None);
    w.navigation.borrow_mut().upcoming.push(call.clone());
    history::queue_traversal(w, history::Jump::To(Rc::downgrade(w), key), Some(w));
    result_of(vm, &call)
}

// ---- NavigationHistoryEntry (HTML §7.2.6.5) ----

/// The session history entry of a NavigationHistoryEntry.
fn entry_of(vm: &Vm, o: ObjRef) -> Option<Rc<Entry>> {
    vm.host_obj(o)?.native.as_ref()?.downcast_ref::<Rc<Entry>>().cloned()
}

fn this_entry(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, Rc<Entry>)> {
    this_of(vm, &c.this, C::NavigationHistoryEntry)?;
    let w = host(vm)?;
    let entry = match &c.this {
        Value::Object(o) => entry_of(vm, *o),
        _ => None,
    };
    match entry {
        Some(e) => Ok((w, e)),
        None => vm.type_error("Illegal invocation: not a NavigationHistoryEntry"),
    }
}

/// An entry's key, ID and index, as window `w`'s script sees them.
fn key_of(w: &Host, e: &Entry) -> Value {
    js(if destroyed(w) { "" } else { &e.key })
}

fn id_of(w: &Host, e: &Entry) -> Value {
    js(if destroyed(w) { "" } else { &e.id })
}

fn index_of(w: &Host, e: &Rc<Entry>) -> Value {
    let i = if destroyed(w) { None } else { w.navigation.borrow().index_of(e) };
    Value::Number(i.map_or(-1.0, |i| i as f64))
}

/// StructuredDeserialize of an entry's state.
fn read_state(vm: &mut Vm, state: Option<Rc<Serialized>>) -> R {
    match state {
        Some(s) => vm.structured_deserialize(history::copy(&s)),
        None => Ok(Value::Undefined),
    }
}

pub fn setup_entry(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "url",
        |vm, c| {
            let (w, e) = this_entry(vm, &c)?;
            if destroyed(&w) {
                return Ok(js(""));
            }
            if e.doc.get() != w.frames.borrow().doc_id && e.hides_url.get() {
                return Ok(Value::Null);
            }
            let url = e.url.borrow().href();
            Ok(js(&url))
        },
        None,
    );
    attr(vm, proto, "key", |vm, c| this_entry(vm, &c).map(|(w, e)| key_of(&w, &e)), None);
    attr(vm, proto, "id", |vm, c| this_entry(vm, &c).map(|(w, e)| id_of(&w, &e)), None);
    attr(vm, proto, "index", |vm, c| this_entry(vm, &c).map(|(w, e)| index_of(&w, &e)), None);
    attr(
        vm,
        proto,
        "sameDocument",
        |vm, c| {
            let (w, e) = this_entry(vm, &c)?;
            let same = !destroyed(&w) && e.doc.get() == w.frames.borrow().doc_id;
            Ok(Value::Bool(same))
        },
        None,
    );
    op(vm, proto, "getState", 0, |vm, c| {
        let (w, e) = this_entry(vm, &c)?;
        if destroyed(&w) {
            return Ok(Value::Undefined);
        }
        let state = e.nav_state.borrow().clone();
        read_state(vm, state)
    });
    events::setup_named_handlers(vm, proto, &["ondispose"]);
}

// ---- NavigationDestination (HTML §7.2.6.10.3) ----

struct Destination {
    url: RefCell<Url>,
    state: RefCell<Option<Rc<Serialized>>>,
    same_document: bool,
}

/// A NavigationDestination; `entry`: a traversal's NavigationHistoryEntry (in its slot 0).
fn new_destination(vm: &mut Vm, w: &Host, d: Destination, entry: Option<ObjRef>) -> ObjRef {
    let o = vm.new_host_object(
        Some(w.proto(C::NavigationDestination)),
        C::NavigationDestination as u32,
        0,
        false,
    );
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![entry.map_or(Value::Null, Value::Object)];
        ho.native = Some(Box::new(d));
    }
    o
}

fn destination_of<T>(vm: &Vm, o: ObjRef, f: impl FnOnce(&Destination) -> T) -> Option<T> {
    vm.host_obj(o)?.native.as_ref()?.downcast_ref::<Destination>().map(f)
}

fn this_destination<T>(vm: &mut Vm, c: &NativeCall, f: impl FnOnce(&Destination) -> T) -> JsResult<T> {
    this_of(vm, &c.this, C::NavigationDestination)?;
    let r = match &c.this {
        Value::Object(o) => destination_of(vm, *o, f),
        _ => None,
    };
    match r {
        Some(r) => Ok(r),
        None => vm.type_error("Illegal invocation: not a NavigationDestination"),
    }
}

/// `f` of a traversal's entry, else `default`.
fn destination_entry(vm: &mut Vm, c: &NativeCall, default: Value, f: fn(&Host, &Rc<Entry>) -> Value) -> R {
    let entry = slot_of(vm, c, C::NavigationDestination, 0)?;
    let w = host(vm)?;
    Ok(match entry {
        Value::Object(o) => entry_of(vm, o).map_or(default, |e| f(&w, &e)),
        _ => default,
    })
}

pub fn setup_destination(vm: &mut Vm, proto: ObjRef) {
    attr(vm, proto, "url", |vm, c| this_destination(vm, &c, |d| d.url.borrow().href()).map(|u| js(&u)), None);
    attr(vm, proto, "key", |vm, c| destination_entry(vm, &c, js(""), |w, e| key_of(w, e)), None);
    attr(vm, proto, "id", |vm, c| destination_entry(vm, &c, js(""), |w, e| id_of(w, e)), None);
    attr(vm, proto, "index", |vm, c| destination_entry(vm, &c, Value::Number(-1.0), index_of), None);
    attr(vm, proto, "sameDocument", |vm, c| this_destination(vm, &c, |d| Value::Bool(d.same_document)), None);
    op(vm, proto, "getState", 0, |vm, c| {
        let state = this_destination(vm, &c, |d| d.state.borrow().clone())?;
        read_state(vm, state)
    });
}

// ---- NavigationTransition and NavigationActivation (HTML §7.2.6.8, §7.2.6.9) ----

const TRANSITION_COMMITTED: usize = 3;
const TRANSITION_FINISHED: usize = 4;

fn new_transition(vm: &mut Vm, w: &Rc<Host>, kind: Kind, destination: ObjRef) -> ObjRef {
    let from = current_object(vm, w).map_or(Value::Null, Value::Object);
    let (committed, finished) = (handled_promise(vm), handled_promise(vm));
    let o =
        vm.new_host_object(Some(w.proto(C::NavigationTransition)), C::NavigationTransition as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![
            js(kind.name()),
            from,
            Value::Object(destination),
            Value::Object(committed),
            Value::Object(finished),
        ];
    }
    o
}

fn transition_promise(vm: &Vm, transition: ObjRef, i: usize) -> Option<ObjRef> {
    match vm.host_obj(transition)?.slots.get(i)? {
        Value::Object(p) => Some(*p),
        _ => None,
    }
}

pub fn setup_transition(vm: &mut Vm, proto: ObjRef) {
    const T: C = C::NavigationTransition;
    attr(vm, proto, "navigationType", |vm, c| slot_of(vm, &c, T, 0), None);
    attr(vm, proto, "from", |vm, c| slot_of(vm, &c, T, 1), None);
    attr(vm, proto, "to", |vm, c| slot_of(vm, &c, T, 2), None);
    attr(
        vm,
        proto,
        "committed",
        |vm, c| {
            if !vm.host_data(&c.this).is_some_and(|(k, _)| k == T as u32) {
                return crate::idl::rejected_this(vm, "NavigationTransition");
            }
            slot_of(vm, &c, T, TRANSITION_COMMITTED)
        },
        None,
    );
    attr(
        vm,
        proto,
        "finished",
        |vm, c| {
            if !vm.host_data(&c.this).is_some_and(|(k, _)| k == T as u32) {
                return crate::idl::rejected_this(vm, "NavigationTransition");
            }
            slot_of(vm, &c, T, TRANSITION_FINISHED)
        },
        None,
    );
}

pub fn setup_activation(vm: &mut Vm, proto: ObjRef) {
    const A: C = C::NavigationActivation;
    attr(vm, proto, "from", |vm, c| slot_of(vm, &c, A, 0), None);
    attr(vm, proto, "entry", |vm, c| slot_of(vm, &c, A, 1), None);
    attr(vm, proto, "navigationType", |vm, c| slot_of(vm, &c, A, 2), None);
}

// ---- NavigateEvent and NavigationPrecommitController (HTML §7.2.6.10) ----

fn event_kind(vm: &Vm, event: ObjRef) -> Kind {
    let name = match events::get_field(vm, event, "navigationType") {
        Some(Value::String(s)) => bb_js::vm::to_rust(&s),
        _ => String::new(),
    };
    match name.as_str() {
        "replace" => Kind::Replace,
        "reload" => Kind::Reload,
        "traverse" => Kind::Traverse,
        _ => Kind::Push,
    }
}

/// "Perform shared checks", then what the window keeps for the event if it is still the
/// ongoing one.
fn shared_checks(vm: &mut Vm, event: ObjRef) -> JsResult<(Rc<Host>, Option<Rc<Ongoing>>)> {
    let w = host(vm)?;
    if destroyed(&w) {
        return throw(vm, "InvalidStateError", "the document isn't fully active");
    }
    if !events::is_trusted(vm, event) {
        return throw(vm, "SecurityError", "the event isn't a real navigation's");
    }
    if events::is_canceled(vm, event) {
        return throw(vm, "InvalidStateError", "the navigation was canceled");
    }
    let ongoing = w.navigation.borrow().ongoing.clone().filter(|o| o.event == event);
    Ok((w, ongoing))
}

fn callback(vm: &mut Vm, options: &Value, name: &'static str) -> JsResult<Option<Value>> {
    let v = dict_get(vm, options, name)?;
    if v.is_undefined() {
        return Ok(None);
    }
    if !vm.is_callable(&v) {
        return vm.type_error(&format!("{name} must be a function"));
    }
    Ok(Some(v))
}

/// Whether `options`' member `name`, "after-transition" or "manual", is there and "manual".
fn manual(vm: &mut Vm, options: &Value, name: &'static str) -> JsResult<Option<bool>> {
    match dict_get(vm, options, name)? {
        Value::Undefined => Ok(None),
        v => match rstr(vm, &v)?.as_str() {
            "manual" => Ok(Some(true)),
            "after-transition" => Ok(Some(false)),
            _ => vm.type_error(&format!("{name} must be \"after-transition\" or \"manual\"")),
        },
    }
}

fn this_event(vm: &mut Vm, c: &NativeCall) -> JsResult<ObjRef> {
    this_of(vm, &c.this, C::NavigateEvent)?;
    match c.this {
        Value::Object(o) => Ok(o),
        _ => vm.type_error("Illegal invocation: not a NavigateEvent"),
    }
}

pub fn setup_navigate_event(vm: &mut Vm, proto: ObjRef) {
    events::setup_simple_event(vm, proto, C::NavigateEvent);
    op(vm, proto, "intercept", 0, |vm, c| {
        let event = this_event(vm, &c)?;
        let options = c.arg(0);
        let focus = manual(vm, &options, "focusReset")?;
        let handler = callback(vm, &options, "handler")?;
        let precommit = callback(vm, &options, "precommitHandler")?;
        let scroll = manual(vm, &options, "scroll")?;
        let (w, ongoing) = shared_checks(vm, event)?;
        if !matches!(events::get_field(vm, event, "canIntercept"), Some(Value::Bool(true))) {
            return throw(vm, "SecurityError", "this navigation can't be intercepted");
        }
        let ongoing = match ongoing {
            Some(o) if events::is_dispatching(vm, event) => o,
            _ => return throw(vm, "InvalidStateError", "intercept() is too late for this event"),
        };
        if let Some(f) = precommit {
            if !events::is_cancelable(vm, event) {
                return throw(vm, "InvalidStateError", "a precommitHandler needs a cancelable event");
            }
            ongoing.precommit_handlers.borrow_mut().push(f);
        }
        ongoing.interception.set(Interception::Intercepted);
        ongoing.handlers.borrow_mut().extend(handler);
        for (option, value, name) in
            [(focus, &ongoing.manual_focus, "focusReset"), (scroll, &ongoing.manual_scroll, "scroll")]
        {
            if let Some(manual) = option {
                if value.replace(manual) && !manual {
                    w.console.borrow_mut().push(format!("intercept(): another call's {name} was overridden"));
                }
            }
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "scroll", 0, |vm, c| {
        let event = this_event(vm, &c)?;
        let (w, ongoing) = shared_checks(vm, event)?;
        match ongoing.filter(|o| o.interception.get() == Interception::Committed) {
            Some(o) => process_scroll(vm, &w, &o),
            None => return throw(vm, "InvalidStateError", "scroll() can't be called now"),
        }
        Ok(Value::Undefined)
    });
}

/// A NavigationPrecommitController for `event` (its slot 0).
fn new_controller(vm: &mut Vm, w: &Host, event: ObjRef) -> ObjRef {
    let class = C::NavigationPrecommitController;
    let o = vm.new_host_object(Some(w.proto(class)), class as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![Value::Object(event)];
    }
    o
}

/// The checks of both of the controller's methods: its event, still before its commit.
fn precommit_event(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, Rc<Ongoing>)> {
    let Value::Object(event) = slot_of(vm, c, C::NavigationPrecommitController, 0)? else {
        return vm.type_error("Illegal invocation: not a NavigationPrecommitController");
    };
    let (w, ongoing) = shared_checks(vm, event)?;
    match ongoing.filter(|o| o.interception.get() == Interception::Intercepted) {
        Some(o) => Ok((w, o)),
        None => throw(vm, "InvalidStateError", "the navigation is committed already"),
    }
}

pub fn setup_controller(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "redirect", 1, |vm, c| {
        this_of(vm, &c.this, C::NavigationPrecommitController)?;
        let to = rstr(vm, &c.arg(0))?;
        let options = c.arg(1);
        let info = dict_get(vm, &options, "info")?;
        let how = history_option(vm, &options)?;
        let state = dict_get(vm, &options, "state")?;
        let (w, ongoing) = precommit_event(vm, &c)?;
        if !matches!(event_kind(vm, ongoing.event), Kind::Push | Kind::Replace) {
            return throw(vm, "InvalidStateError", "only a push or replace navigation can be redirected");
        }
        let Some(url) = parse(&w, &to) else {
            return throw(vm, "SyntaxError", &format!("'{to}' is not a valid URL"));
        };
        if !history::can_rewrite(&w.url.borrow(), &url) {
            return throw(vm, "SecurityError", &format!("the document's URL can't become {}", url.href()));
        }
        if let Some(kind) = how {
            events::set_field(vm, ongoing.event, "navigationType", js(kind.name()));
        }
        if !state.is_undefined() {
            let state = Some(Rc::new(vm.structured_serialize_for_storage(&state)?));
            destination_of(vm, ongoing.destination, |d| *d.state.borrow_mut() = state.clone());
            if let Some(call) = &w.navigation.borrow().call {
                *call.state.borrow_mut() = Some(state);
            }
        }
        destination_of(vm, ongoing.destination, |d| *d.url.borrow_mut() = url);
        if !info.is_undefined() {
            events::set_field(vm, ongoing.event, "info", info);
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "addHandler", 1, |vm, c| {
        this_of(vm, &c.this, C::NavigationPrecommitController)?;
        let handler = c.arg(0);
        if !vm.is_callable(&handler) {
            return vm.type_error("the handler must be a function");
        }
        let (_, ongoing) = precommit_event(vm, &c)?;
        ongoing.handlers.borrow_mut().push(handler);
        Ok(Value::Undefined)
    });
}
