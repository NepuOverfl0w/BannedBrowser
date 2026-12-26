//! The popover attribute (HTML §6.12): `showPopover()`, `hidePopover()` and
//! `togglePopover()`, the `beforetoggle` and `toggle` events, the auto and hint popover
//! stacks, light dismiss (pointer presses outside, Escape) and `popovertarget` invokers.
//!
//! The state lives on the window whose document holds the popover (a popover must be in a
//! fully active document): its showing auto and hint popover lists, each popover's
//! visibility (also the node's `POPOVER_OPEN` flag, which `:popover-open` matches), the mode
//! it was opened in, its invoker, whether it is showing or hiding, the element focused before
//! it showed, and its queued toggle event task.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use bb_dom::{Document, Namespace, NodeFlags, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, op};

/// The popover attribute's state (HTML §6.12).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    None,
    Auto,
    Manual,
    Hint,
}

/// A window's popovers.
#[derive(Default)]
pub struct State {
    /// The document's showing auto popover list, bottom first.
    auto: Vec<NodeId>,
    /// The document's showing hint popover list, bottom first.
    hint: Vec<NodeId>,
    /// Each showing popover's "opened in popover mode".
    mode: HashMap<NodeId, Kind>,
    /// Each showing popover's invoker.
    invoker: HashMap<NodeId, NodeId>,
    /// Popovers whose "popover showing or hiding" is true.
    busy: HashSet<NodeId>,
    /// Each popover's "previously focused element".
    previously_focused: HashMap<NodeId, NodeId>,
    /// Each popover's toggle task tracker: (old state open, new state open, source, task).
    toggles: HashMap<NodeId, (bool, bool, Option<NodeId>, u64)>,
    next_task: u64,
    /// Each showing auto or hint popover's close watcher (`close_watcher.rs`).
    watcher: HashMap<NodeId, u64>,
    /// The document's "popover pointerdown target".
    pointerdown_target: Option<NodeId>,
    /// Showing popovers whose popover attribute was just removed: they still count as popovers
    /// while they hide.
    departing: HashSet<NodeId>,
}

/// An element's popover attribute state: only HTML elements have one.
pub fn kind(d: &Document, n: NodeId) -> Kind {
    if !d.element(n).is_some_and(|e| e.ns == Namespace::Html) {
        return Kind::None;
    }
    match d.attr(n, "popover").map(str::to_ascii_lowercase).as_deref() {
        None => Kind::None,
        Some("" | "auto") => Kind::Auto,
        Some("hint") => Kind::Hint,
        // The invalid value default is the manual state.
        Some(_) => Kind::Manual,
    }
}

fn showing(d: &Document, n: NodeId) -> bool {
    d.node(n).flags.contains(NodeFlags::POPOVER_OPEN)
}

/// The window of `n`'s document if that document is fully active (its window's document).
pub(crate) fn window_of(h: &Host, n: NodeRef) -> Option<Rc<Host>> {
    crate::frames::doc_window(h, n.doc).filter(|w| w.main() == n.doc)
}

fn doc<T>(w: &Host, f: impl FnOnce(&Document) -> T) -> T {
    f(&w.docs.borrow()[w.main() as usize])
}

fn is_dialog_modal(d: &Document, n: NodeId) -> bool {
    d.is_html(n, "dialog") && crate::dialog::is_modal(d, n)
}

/// "Check popover validity" for `n`. Err(name) is the exception to throw (when
/// `throw_exceptions`); Ok(false) means "return false".
fn validity(
    h: &Host,
    n: NodeRef,
    expect_showing: bool,
    expected_doc: Option<u32>,
) -> Result<bool, &'static str> {
    // Steps 1–2 look at the element itself (in whichever document it is).
    let (k, open) = match h.docs.borrow().get(n.doc as usize) {
        Some(d) => (kind(d, n.id), showing(d, n.id)),
        None => (Kind::None, false),
    };
    let departing = || window_of(h, n).is_some_and(|w| w.popovers.borrow().departing.contains(&n.id));
    if k == Kind::None && !departing() {
        return Err("NotSupportedError");
    }
    if open != expect_showing {
        return Ok(false);
    }
    // Step 3: a fully active document, connected, not a modal dialog or fullscreen.
    let Some(w) = window_of(h, n) else { return Err("InvalidStateError") };
    doc(&w, |d| {
        if !d.is_connected(n.id)
            || expected_doc.is_some_and(|e| e != n.doc)
            || is_dialog_modal(d, n.id)
            || d.node(n.id).flags.contains(NodeFlags::FULLSCREEN)
        {
            return Err("InvalidStateError");
        }
        Ok(true)
    })
}

/// "Check popover validity" as the algorithms use it: throws if `throw_exceptions`.
pub(crate) fn check(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    expect_showing: bool,
    throw_exceptions: bool,
    expected_doc: Option<u32>,
) -> JsResult<bool> {
    match validity(h, n, expect_showing, expected_doc) {
        Ok(ok) => Ok(ok),
        Err(name) if throw_exceptions => {
            let msg = if name == "NotSupportedError" {
                "the element isn't a popover"
            } else {
                "the popover isn't connected, is in a document that isn't fully active, or is a modal dialog or fullscreen"
            };
            throw(vm, name, msg)
        }
        Err(_) => Ok(false),
    }
}

/// Fire `beforetoggle` at `n`; returns false if it was canceled.
fn fire_beforetoggle(
    vm: &mut Vm,
    w: &Host,
    n: NodeRef,
    open: bool,
    source: Option<NodeId>,
) -> JsResult<bool> {
    let e = crate::events::trusted_event(vm, w, C::ToggleEvent, "beforetoggle", false, open);
    let state = |open: bool| js(if open { "open" } else { "closed" });
    crate::events::set_field(vm, e, "oldState", state(!open));
    crate::events::set_field(vm, e, "newState", state(open));
    let src = match source {
        Some(s) => wrap(vm, w, n.with(s))?,
        None => Value::Null,
    };
    crate::events::set_field(vm, e, "source", src);
    let t = wrap(vm, w, n)?;
    crate::events::dispatch(vm, w, e, t)
}

/// "Queue a popover toggle event task": a task still queued is canceled, keeping its old state.
fn queue_toggle(w: &Host, n: NodeRef, old_open: bool, new_open: bool, source: Option<NodeId>) {
    let mut s = w.popovers.borrow_mut();
    s.next_task += 1;
    let seq = s.next_task;
    let old_open = s.toggles.get(&n.id).map_or(old_open, |t| t.0);
    s.toggles.insert(n.id, (old_open, new_open, source, seq));
    drop(s);
    w.tasks.borrow_mut().push_back(Task::PopoverToggle(n, seq));
}

/// Run a queued popover toggle task (if it is still the element's).
pub fn run_toggle(vm: &mut Vm, h: &Host, n: NodeRef, seq: u64) -> JsResult<()> {
    let entry = {
        let mut s = h.popovers.borrow_mut();
        match s.toggles.get(&n.id) {
            Some(&(o, nw, src, t)) if t == seq => {
                s.toggles.remove(&n.id);
                Some((o, nw, src))
            }
            _ => None,
        }
    };
    let Some((old_open, new_open, source)) = entry else { return Ok(()) };
    let state = |open: bool| js(if open { "open" } else { "closed" });
    let e = crate::events::trusted_event(vm, h, C::ToggleEvent, "toggle", false, false);
    crate::events::set_field(vm, e, "oldState", state(old_open));
    crate::events::set_field(vm, e, "newState", state(new_open));
    let src = match source {
        Some(s) => wrap(vm, h, n.with(s))?,
        None => Value::Null,
    };
    crate::events::set_field(vm, e, "source", src);
    let t = wrap(vm, h, n)?;
    crate::events::dispatch(vm, h, e, t)?;
    Ok(())
}

fn list(s: &State, k: Kind) -> &Vec<NodeId> {
    if k == Kind::Hint {
        &s.hint
    } else {
        &s.auto
    }
}

/// "Nearest inclusive open popover": the nearest flat tree inclusive ancestor that is a
/// showing auto or hint popover.
fn nearest_open(d: &Document, n: NodeId) -> Option<NodeId> {
    let mut cur = Some(n);
    while let Some(x) = cur {
        if matches!(kind(d, x), Kind::Auto | Kind::Hint) && showing(d, x) {
            return Some(x);
        }
        cur = d.flat_parent(x);
    }
    None
}

/// "Topmost popover ancestor" of `new` (a popover about to show when `is_popover`) in
/// `popovers`, considering its flat tree parent and its invoker.
fn topmost_ancestor(
    d: &Document,
    new: NodeId,
    popovers: &[NodeId],
    invoker: Option<NodeId>,
    is_popover: bool,
    as_hint: bool,
) -> Option<NodeId> {
    let mut positions: HashMap<NodeId, usize> = popovers.iter().enumerate().map(|(i, &p)| (p, i)).collect();
    if is_popover {
        positions.insert(new, popovers.len());
    }
    let new_is_hint = as_hint || kind(d, new) == Kind::Hint;
    let mut topmost: Option<NodeId> = None;
    let mut check = |candidate: Option<NodeId>| {
        let mut candidate = candidate;
        let ancestor = loop {
            let Some(c) = candidate else { return };
            let Some(a) = nearest_open(d, c) else { return };
            if !positions.contains_key(&a) {
                return;
            }
            let ok = !is_popover || new_is_hint || kind(d, a) == Kind::Auto;
            if ok {
                break a;
            }
            candidate = d.flat_parent(a);
        };
        let pos = positions[&ancestor];
        if topmost.is_none_or(|t| positions[&t] < pos) {
            topmost = Some(ancestor);
        }
    };
    check(d.flat_parent(new));
    check(invoker);
    topmost
}

/// "Topmost auto or hint popover" of the window's document.
fn topmost_auto_or_hint(w: &Host) -> Option<NodeId> {
    let s = w.popovers.borrow();
    s.hint.last().or(s.auto.last()).copied()
}

/// "Close entire popover list".
fn close_list(vm: &mut Vm, w: &Host, k: Kind, focus_previous: bool, fire_events: bool) -> JsResult<()> {
    loop {
        let last = list(&w.popovers.borrow(), k).last().copied();
        let Some(p) = last else { return Ok(()) };
        let before = list(&w.popovers.borrow(), k).len();
        hide(vm, w, NodeRef { doc: w.main(), id: p }, focus_previous, fire_events, false, None)?;
        // A popover that couldn't hide (the algorithm returned early) leaves the list anyway.
        let mut s = w.popovers.borrow_mut();
        if list(&s, k).len() == before && list(&s, k).last() == Some(&p) {
            remove_from_lists(w, &mut s, p);
        }
    }
}

/// The popover leaves the auto and hint lists, and its close watcher is destroyed.
fn remove_from_lists(w: &Host, s: &mut State, p: NodeId) {
    s.auto.retain(|&x| x != p);
    s.hint.retain(|&x| x != p);
    if let Some(id) = s.watcher.remove(&p) {
        crate::close_watcher::destroy(w, id);
    }
}

/// A popover close watcher's close action: hide the popover, focusing the previous element
/// and firing events.
pub fn close_action(vm: &mut Vm, w: &Rc<Host>, n: NodeId) -> JsResult<()> {
    hide(vm, w, NodeRef { doc: w.main(), id: n }, true, true, false, None)
}

/// "Hide popover stack until": hide the popovers of `k`'s list above `endpoint`.
fn hide_stack_until(
    vm: &mut Vm,
    w: &Host,
    endpoint: NodeId,
    k: Kind,
    focus_previous: bool,
    mut fire_events: bool,
) -> JsResult<()> {
    let mut repeating = true;
    while repeating {
        let last_to_hide = {
            let s = w.popovers.borrow();
            let l = list(&s, k);
            l.iter().position(|&p| p == endpoint).and_then(|i| l.get(i + 1).copied())
        };
        let Some(last_to_hide) = last_to_hide else { return Ok(()) };
        let mut guard = 0;
        while doc(w, |d| showing(d, last_to_hide)) && guard < 10_000 {
            guard += 1;
            let top = list(&w.popovers.borrow(), k).last().copied();
            let Some(top) = top else { break };
            let before = list(&w.popovers.borrow(), k).len();
            hide(vm, w, NodeRef { doc: w.main(), id: top }, focus_previous, fire_events, false, None)?;
            let mut s = w.popovers.borrow_mut();
            if list(&s, k).len() == before && list(&s, k).last() == Some(&top) {
                remove_from_lists(w, &mut s, top);
            }
        }
        let s = w.popovers.borrow();
        let l = list(&s, k);
        repeating = l.contains(&endpoint) && l.last() != Some(&endpoint);
        if repeating {
            fire_events = false;
        }
    }
    Ok(())
}

/// "Hide all popovers until" `endpoint` (None: the document).
fn hide_all_until(
    vm: &mut Vm,
    w: &Host,
    endpoint: Option<NodeId>,
    focus_previous: bool,
    fire_events: bool,
) -> JsResult<()> {
    let Some(e) = endpoint else {
        close_list(vm, w, Kind::Hint, focus_previous, fire_events)?;
        return close_list(vm, w, Kind::Auto, focus_previous, fire_events);
    };
    if doc(w, |d| kind(d, e)) == Kind::None {
        return Ok(());
    }
    if w.popovers.borrow().hint.contains(&e) {
        return hide_stack_until(vm, w, e, Kind::Hint, focus_previous, fire_events);
    }
    close_list(vm, w, Kind::Hint, focus_previous, fire_events)?;
    if !w.popovers.borrow().auto.contains(&e) {
        return Ok(());
    }
    hide_stack_until(vm, w, e, Kind::Auto, focus_previous, fire_events)
}

/// The "popover focusing steps" (a dialog's own steps aren't implemented: dialogs focus
/// like other popovers).
fn focusing_steps(vm: &mut Vm, w: &Host, n: NodeRef) -> JsResult<()> {
    // A dialog popover uses the dialog focusing steps.
    if doc(w, |d| d.is_html(n.id, "dialog")) {
        return crate::dialog::focusing_steps(vm, w, n);
    }
    let control = doc(w, |d| {
        if d.attr(n.id, "autofocus").is_some() {
            return Some(n.id);
        }
        // The autofocus delegate: the first flat tree descendant with `autofocus` that is a
        // focusable area or has a focus delegate.
        d.descendants(n.id).skip(1).find(|&x| d.attr(x, "autofocus").is_some() && d.focus_target(x).is_some())
    });
    let Some(control) = control else { return Ok(()) };
    crate::focus::focusing_steps(vm, w, n.with(control))?;
    // The top-level document's autofocus candidates are emptied (same origin).
    w.autofocus_processed.set(true);
    Ok(())
}

/// "Show popover".
pub fn show(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    throw_exceptions: bool,
    invoker: Option<NodeId>,
) -> JsResult<()> {
    if !check(vm, h, n, false, throw_exceptions, None)? {
        return Ok(());
    }
    let Some(w) = window_of(h, n) else { return Ok(()) };
    let document = n.doc;
    let nested = w.popovers.borrow().busy.contains(&n.id);
    let fire_events = !nested;
    w.popovers.borrow_mut().busy.insert(n.id);
    let cleanup = |w: &Host| {
        if !nested {
            w.popovers.borrow_mut().busy.remove(&n.id);
        }
    };
    if !fire_beforetoggle(vm, &w, n, true, invoker)? {
        cleanup(&w);
        return Ok(());
    }
    if !check(vm, &w, n, false, throw_exceptions, Some(document))? {
        cleanup(&w);
        return Ok(());
    }
    let mut should_restore_focus = false;
    let original = doc(&w, |d| kind(d, n.id));
    let mut stack = None;
    if original == Kind::Auto {
        // An auto popover nested in a showing hint popover joins the hint stack (it
        // "downgrades to hint").
        let hints = w.popovers.borrow().hint.clone();
        let hint_ancestor = doc(&w, |d| topmost_ancestor(d, n.id, &hints, invoker, true, true));
        if hint_ancestor.is_some() {
            hide_all_until(vm, &w, hint_ancestor, should_restore_focus, fire_events)?;
            stack = Some(Kind::Hint);
        } else {
            close_list(vm, &w, Kind::Hint, should_restore_focus, fire_events)?;
            let auto = w.popovers.borrow().auto.clone();
            let ancestor = doc(&w, |d| topmost_ancestor(d, n.id, &auto, invoker, true, false));
            hide_all_until(vm, &w, ancestor, should_restore_focus, fire_events)?;
            stack = Some(Kind::Auto);
        }
    }
    if original == Kind::Hint {
        let hints = w.popovers.borrow().hint.clone();
        let ancestor = doc(&w, |d| topmost_ancestor(d, n.id, &hints, invoker, true, false));
        if ancestor.is_some() {
            hide_all_until(vm, &w, ancestor, should_restore_focus, fire_events)?;
        } else {
            close_list(vm, &w, Kind::Hint, should_restore_focus, fire_events)?;
            let auto = w.popovers.borrow().auto.clone();
            let ancestor = doc(&w, |d| topmost_ancestor(d, n.id, &auto, invoker, false, false));
            hide_all_until(vm, &w, ancestor, should_restore_focus, fire_events)?;
        }
        stack = Some(Kind::Hint);
    }
    if let Some(k) = stack {
        if doc(&w, |d| kind(d, n.id)) != original {
            cleanup(&w);
            if throw_exceptions {
                return throw(
                    vm,
                    "InvalidStateError",
                    "the popover attribute changed while the popover was showing",
                );
            }
            return Ok(());
        }
        if !check(vm, &w, n, false, throw_exceptions, None)? {
            cleanup(&w);
            return Ok(());
        }
        if topmost_auto_or_hint(&w).is_none() {
            should_restore_focus = true;
        }
        let mut s = w.popovers.borrow_mut();
        s.mode.insert(n.id, k);
        remove_from_lists(&w, &mut s, n.id);
        if k == Kind::Hint {
            s.hint.push(n.id);
        } else {
            s.auto.push(n.id);
        }
        let id = crate::close_watcher::establish(&w, crate::close_watcher::Owner::Popover(n.id));
        s.watcher.insert(n.id, id);
    } else {
        w.popovers.borrow_mut().mode.insert(n.id, Kind::Manual);
    }
    w.popovers.borrow_mut().previously_focused.remove(&n.id);
    let originally_focused = doc(&w, |d| d.focused());
    // Added to the top layer, and showing.
    w.docs.borrow_mut()[w.main() as usize].set_flag(n.id, NodeFlags::POPOVER_OPEN, true);
    w.mark_dirty();
    {
        let mut s = w.popovers.borrow_mut();
        match invoker {
            Some(i) => s.invoker.insert(n.id, i),
            None => s.invoker.remove(&n.id),
        };
    }
    focusing_steps(vm, &w, n)?;
    if should_restore_focus && doc(&w, |d| kind(d, n.id)) != Kind::None {
        if let Some(f) = originally_focused {
            w.popovers.borrow_mut().previously_focused.insert(n.id, f);
        }
    }
    queue_toggle(&w, n, false, true, invoker);
    cleanup(&w);
    Ok(())
}

/// "Hide popover".
pub fn hide(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    focus_previous: bool,
    mut fire_events: bool,
    throw_exceptions: bool,
    expected_doc: Option<u32>,
) -> JsResult<()> {
    if !check(vm, h, n, true, throw_exceptions, None)? {
        return Ok(());
    }
    let Some(w) = window_of(h, n) else { return Ok(()) };
    let nested = w.popovers.borrow().busy.contains(&n.id);
    w.popovers.borrow_mut().busy.insert(n.id);
    if nested {
        fire_events = false;
    }
    let cleanup = |w: &Host| {
        if !nested {
            w.popovers.borrow_mut().busy.remove(&n.id);
        }
    };
    let mode = w.popovers.borrow().mode.get(&n.id).copied();
    if matches!(mode, Some(Kind::Auto | Kind::Hint)) {
        hide_all_until(vm, &w, Some(n.id), focus_previous, fire_events)?;
        if !check(vm, &w, n, true, throw_exceptions, expected_doc)? {
            cleanup(&w);
            return Ok(());
        }
    }
    let auto_last_was = w.popovers.borrow().auto.last() == Some(&n.id);
    w.popovers.borrow_mut().invoker.remove(&n.id);
    if fire_events {
        fire_beforetoggle(vm, &w, n, false, None)?;
        if auto_last_was && w.popovers.borrow().auto.last() != Some(&n.id) {
            hide_all_until(vm, &w, Some(n.id), focus_previous, false)?;
        }
        if !check(vm, &w, n, true, throw_exceptions, None)? {
            cleanup(&w);
            return Ok(());
        }
    }
    // Removed from the top layer, and hidden.
    {
        let mut s = w.popovers.borrow_mut();
        s.mode.remove(&n.id);
        remove_from_lists(&w, &mut s, n.id);
    }
    w.docs.borrow_mut()[w.main() as usize].set_flag(n.id, NodeFlags::POPOVER_OPEN, false);
    w.mark_dirty();
    if fire_events {
        queue_toggle(&w, n, true, false, None);
    }
    let previous = w.popovers.borrow_mut().previously_focused.remove(&n.id);
    if let Some(p) = previous {
        let inside =
            doc(&w, |d| d.focused().is_some_and(|f| d.is_shadow_including_inclusive_ancestor(n.id, f)));
        if focus_previous && inside {
            crate::focus::focusing_steps(vm, &w, n.with(p))?;
        }
    }
    cleanup(&w);
    Ok(())
}

/// The popover's attribute changed from `old` (HTML §6.12 attribute change steps): a
/// showing popover whose state changed hides.
pub fn attribute_changed(vm: &mut Vm, h: &Host, n: NodeRef, local: &str, old: Option<&str>) -> JsResult<()> {
    // Setting the content attribute clears the explicitly set element.
    if local == "popovertarget" {
        h.popover_targets.borrow_mut().remove(&n.pack());
        return Ok(());
    }
    if local != "popover" {
        return Ok(());
    }
    let Some(w) = window_of(h, n) else { return Ok(()) };
    let (open, new_kind) = doc(&w, |d| (showing(d, n.id), kind(d, n.id)));
    if !open {
        return Ok(());
    }
    let old_kind = match old.map(str::to_ascii_lowercase).as_deref() {
        None => Kind::None,
        Some("" | "auto") => Kind::Auto,
        Some("hint") => Kind::Hint,
        Some(_) => Kind::Manual,
    };
    if old_kind != new_kind {
        // A popover attribute that went away still lets the popover hide (with its events).
        if new_kind == Kind::None {
            w.popovers.borrow_mut().departing.insert(n.id);
        }
        let r = hide(vm, &w, n, true, true, false, None);
        w.popovers.borrow_mut().departing.remove(&n.id);
        r?;
        if doc(&w, |d| kind(d, n.id) == Kind::None && showing(d, n.id)) {
            force_hide(&w, n.id);
        }
    }
    Ok(())
}

/// Hide `p` at once, without events or focus changes (a removed popover, or one whose popover
/// attribute went away): the popovers above it in its stack go too.
fn force_hide(w: &Host, p: NodeId) {
    let mut s = w.popovers.borrow_mut();
    for k in [Kind::Hint, Kind::Auto] {
        let l = if k == Kind::Hint { &mut s.hint } else { &mut s.auto };
        if let Some(i) = l.iter().position(|&x| x == p) {
            let above: Vec<NodeId> = l.drain(i..).collect();
            drop(s);
            let mut docs = w.docs.borrow_mut();
            for x in &above {
                docs[w.main() as usize].set_flag(*x, NodeFlags::POPOVER_OPEN, false);
            }
            drop(docs);
            s = w.popovers.borrow_mut();
            for x in above {
                s.mode.remove(&x);
                s.invoker.remove(&x);
                s.previously_focused.remove(&x);
                if let Some(id) = s.watcher.remove(&x) {
                    crate::close_watcher::destroy(w, id);
                }
            }
        }
    }
    s.mode.remove(&p);
    s.invoker.remove(&p);
    s.previously_focused.remove(&p);
    if let Some(id) = s.watcher.remove(&p) {
        crate::close_watcher::destroy(w, id);
    }
    drop(s);
    w.docs.borrow_mut()[w.main() as usize].set_flag(p, NodeFlags::POPOVER_OPEN, false);
    w.mark_dirty();
}

/// HTML element removing steps: a removed showing popover (or one in the removed subtree)
/// hides, without events.
pub fn removed(h: &Host, node: NodeRef) {
    let Some(w) = crate::frames::doc_window(h, node.doc).filter(|w| w.main() == node.doc) else { return };
    let open: Vec<NodeId> =
        doc(&w, |d| d.shadow_including_descendants(node.id).into_iter().filter(|&x| showing(d, x)).collect());
    for p in open {
        force_hide(&w, p);
    }
}

/// "Topmost clicked popover": the higher of the nearest inclusive open popover and the
/// nearest inclusive target popover of `n`.
fn topmost_clicked(w: &Host, n: NodeId) -> Option<NodeId> {
    let s = w.popovers.borrow();
    doc(w, |d| {
        let clicked = nearest_open(d, n);
        // The nearest inclusive invoker's showing auto or hint target.
        let mut cur = Some(n);
        let mut target = None;
        while let Some(x) = cur {
            let at = NodeRef { doc: w.main(), id: x };
            if let Some(t) = target_element(w, d, at).or_else(|| crate::command::popover_target(w, d, at)) {
                if matches!(kind(d, t), Kind::Auto | Kind::Hint) && showing(d, t) {
                    target = Some(t);
                    break;
                }
            }
            cur = d.flat_parent(x);
        }
        let pos = |p: NodeId| -> usize {
            if let Some(i) = s.hint.iter().position(|&x| x == p) {
                return s.auto.len() + i + 1;
            }
            s.auto.iter().position(|&x| x == p).map_or(0, |i| i + 1)
        };
        match (clicked, target) {
            (Some(c), Some(t)) => Some(if pos(c) >= pos(t) { c } else { t }),
            (c, t) => c.or(t),
        }
    })
}

/// HTML §6.12 "light dismiss open popovers", run for a trusted pointerdown or pointerup in
/// window `h` before the event `e` is dispatched.
pub fn pointer_event(vm: &mut Vm, h: &Rc<Host>, ty: &str, target: Option<NodeId>, e: ObjRef) -> JsResult<()> {
    if !matches!(ty, "pointerdown" | "pointerup") {
        return Ok(());
    }
    crate::dialog::pointer_event(vm, h, ty, target, e)?;
    let Some(t) = target else { return Ok(()) };
    if topmost_auto_or_hint(h).is_none() {
        return Ok(());
    }
    let clicked = topmost_clicked(h, t);
    if ty == "pointerdown" {
        h.popovers.borrow_mut().pointerdown_target = clicked;
    } else {
        let same = h.popovers.borrow_mut().pointerdown_target.take() == clicked;
        if same {
            hide_all_until(vm, h, clicked, false, true)?;
        }
    }
    Ok(())
}

/// A trusted key event in window `h` after its dispatch: a press of Escape that the page
/// didn't cancel is a close request, which hides the topmost popover (HTML §6.12, §6.9 close
/// requests). Fullscreen takes a close request first (Fullscreen §4).
pub fn input_event(
    vm: &mut Vm,
    h: &Rc<Host>,
    ty: &str,
    key: Option<&str>,
    _target: Option<NodeId>,
    proceed: bool,
) -> JsResult<()> {
    if ty != "keydown" || key != Some("Escape") || !proceed {
        return Ok(());
    }
    if crate::fullscreen::fullscreen_element(&crate::frames::top_of(h)).is_some() {
        return Ok(());
    }
    // The close watchers (popovers', dialogs' and CloseWatchers') take the request.
    crate::close_watcher::process(vm, h)?;
    Ok(())
}

/// Opening dialog `n` hides the popovers that aren't its ancestors (HTML §4.11.4 show steps:
/// hide all popovers until its topmost popover ancestor, or the document).
pub fn hide_popovers_for(vm: &mut Vm, w: &Host, n: NodeId) -> JsResult<()> {
    let auto = w.popovers.borrow().auto.clone();
    let ancestor = doc(w, |d| topmost_ancestor(d, n, &auto, None, false, false));
    hide_all_until(vm, w, ancestor, false, true)
}

/// The window's showing popovers that have an invoker: (invoker, popover) — sequential
/// focus navigation puts each popover right after its invoker (HTML §6.6.3).
pub fn invoked(w: &Host) -> Vec<(NodeId, NodeId)> {
    let s = w.popovers.borrow();
    s.invoker.iter().map(|(&p, &i)| (i, p)).collect()
}

// ---- invokers (HTML §6.12.3 popover target attributes) ----

/// Whether `n` is a button for the popover target attributes: a button element or an input
/// in the Submit, Image, Reset or Button state.
fn is_button(d: &Document, n: NodeId) -> bool {
    d.is_html(n, "button")
        || (d.is_html(n, "input")
            && matches!(
                d.input_type(n),
                bb_dom::InputType::Submit
                    | bb_dom::InputType::Image
                    | bb_dom::InputType::Reset
                    | bb_dom::InputType::Button
            ))
}

/// The "popovertarget-associated element" of `n` (HTML §2.6.2 "get the attr-associated
/// element"): its explicitly set element if that is in its tree or a shadow-including
/// ancestor's tree, else the element in its tree with the `popovertarget` attribute's ID.
fn associated(h: &Host, d: &Document, n: NodeRef) -> Option<NodeId> {
    attr_element(&h.popover_targets.borrow(), d, n, "popovertarget")
}

/// HTML §2.6.2 "get the attr-associated element" for content attribute `attr` of `n`: its
/// explicitly set element (in `explicit`) if that is in its tree or a shadow-including
/// ancestor's tree, else the element in its tree with the attribute's value as its ID.
pub(crate) fn attr_element(
    explicit: &HashMap<u64, u64>,
    d: &Document,
    n: NodeRef,
    attr: &str,
) -> Option<NodeId> {
    if let Some(t) = explicit.get(&n.pack()).map(|&t| NodeRef::unpack(t)) {
        let root = d.tree_root(t.id);
        let ok = t.doc == n.doc
            && d.element(t.id).is_some()
            && d.is_shadow_including_inclusive_ancestor(root, n.id);
        return ok.then_some(t.id);
    }
    let id = d.attr(n.id, attr).filter(|v| !v.is_empty())?;
    let root = d.tree_root(n.id);
    d.descendants(root).find(|&x| d.element(x).and_then(|e| e.id()) == Some(id))
}

/// "Popover target element" of `n`.
fn target_element(h: &Host, d: &Document, n: NodeRef) -> Option<NodeId> {
    if !is_button(d, n.id) || d.is_disabled(n.id) {
        return None;
    }
    // A submit or reset button with a form owner submits or resets instead.
    let reset = (d.is_html(n.id, "input") && d.input_type(n.id) == bb_dom::InputType::Reset)
        || (d.is_html(n.id, "button") && d.button_type(n.id) == "reset");
    if d.form_owner(n.id).is_some() && (crate::forms::submit_button(d, n.id) || reset) {
        return None;
    }
    let p = associated(h, d, n)?;
    (kind(d, p) != Kind::None).then_some(p)
}

/// The popover target attribute activation behavior of button `n` for an event whose target
/// was `event_target`.
pub fn activate(vm: &mut Vm, h: &Host, n: NodeRef, event_target: Option<NodeRef>) -> JsResult<()> {
    let Some(w) = window_of(h, n) else { return Ok(()) };
    let info = doc(&w, |d| {
        let p = target_element(&w, d, n)?;
        let action = d.attr(n.id, "popovertargetaction").map(str::to_ascii_lowercase).unwrap_or_default();
        let inside = event_target.filter(|t| t.doc == n.doc).is_some_and(|t| {
            d.is_shadow_including_inclusive_ancestor(p, t.id)
                && d.is_shadow_including_inclusive_ancestor(n.id, p)
                && p != n.id
        });
        Some((p, action, showing(d, p), inside))
    });
    let Some((p, action, open, inside)) = info else { return Ok(()) };
    if inside {
        return Ok(());
    }
    if (action == "show" && open) || (action == "hide" && !open) {
        return Ok(());
    }
    let p = n.with(p);
    if open {
        hide(vm, &w, p, true, true, false, None)
    } else if check(vm, &w, p, false, false, None)? {
        show(vm, &w, p, false, Some(n.id))
    } else {
        Ok(())
    }
}

// ---- IDL ----

/// The `source` member of ShowPopoverOptions / TogglePopoverOptions, if it is an element.
fn source_of(vm: &mut Vm, options: &Value) -> JsResult<Option<NodeRef>> {
    if options.is_nullish() {
        return Ok(None);
    }
    let Value::Object(o) = options else {
        return vm.type_error("the options must be a dictionary");
    };
    let v = vm.get(*o, &PropKey::lit("source"))?;
    if v.is_undefined() {
        return Ok(None);
    }
    match node_of(vm, &v) {
        Some(n) if matches!(vm.host_data(&v), Some((c, _)) if crate::class::implements(c, C::HTMLElement)) => {
            Ok(Some(n))
        }
        _ => vm.type_error("source must be an HTMLElement"),
    }
}

fn this_el(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, NodeRef)> {
    this_node(vm, &c.this, C::HTMLElement)
}

/// HTMLElement's popover members.
pub fn setup_html_element(vm: &mut Vm, proto: ObjRef) {
    // [CEReactions] attribute DOMString? popover: reflects, limited to known values.
    attr(
        vm,
        proto,
        "popover",
        |vm, c| {
            let (h, n) = this_el(vm, &c)?;
            let v = with_doc(vm, &h, n.doc, |d| d.attr(n.id, "popover").map(str::to_ascii_lowercase))?;
            Ok(match v.as_deref() {
                None => Value::Null,
                Some("" | "auto") => js("auto"),
                Some("hint") => js("hint"),
                Some(_) => js("manual"),
            })
        },
        Some(|vm, c| {
            let v = c.arg(0);
            let v = if v.is_nullish() { None } else { Some(rstr(vm, &v)?) };
            let (h, n) = this_el(vm, &c)?;
            crate::mutation::set_or_remove(vm, &h, n, "popover", v.as_deref())?;
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "showPopover", 0, |vm, c| {
        let source = source_of(vm, &c.arg(0))?;
        let (h, n) = this_el(vm, &c)?;
        show(vm, &h, n, true, source.filter(|s| s.doc == n.doc).map(|s| s.id))?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "hidePopover", 0, |vm, c| {
        let (h, n) = this_el(vm, &c)?;
        hide(vm, &h, n, true, true, true, None)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "togglePopover", 0, |vm, c| {
        // (optional (TogglePopoverOptions or boolean) options = {})
        let opt = c.arg(0);
        let (force, source) = match &opt {
            Value::Bool(b) => (Some(*b), None),
            Value::Object(o) => {
                let f = vm.get(*o, &PropKey::lit("force"))?;
                let force = if f.is_undefined() { None } else { Some(vm.to_boolean(&f)) };
                (force, source_of(vm, &opt)?)
            }
            Value::Undefined | Value::Null => (None, None),
            other => (Some(vm.to_boolean(other)), None),
        };
        let (h, n) = this_el(vm, &c)?;
        let open = with_doc(vm, &h, n.doc, |d| showing(d, n.id))?;
        if open && force != Some(true) {
            hide(vm, &h, n, true, true, true, None)?;
        } else if force != Some(false) {
            show(vm, &h, n, true, source.filter(|s| s.doc == n.doc).map(|s| s.id))?;
        } else {
            check(vm, &h, n, false, true, None)?;
        }
        Ok(Value::Bool(with_doc(vm, &h, n.doc, |d| showing(d, n.id))?))
    });
}

/// The popover target attributes of button and input elements (HTML §6.12.3).
pub fn setup_invoker(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "popoverTargetElement",
        |vm, c| {
            let (h, n) = this_el(vm, &c)?;
            let t = with_doc(vm, &h, n.doc, |d| associated(&h, d, n))?;
            wrap_opt(vm, &h, t.map(|t| n.with(t)))
        },
        Some(|vm, c| {
            // HTML §2.6.2 reflected Element: null removes the attribute; an element sets it
            // to the empty string and becomes the explicitly set attr-element.
            let v = c.arg(0);
            let (h, n) = this_el(vm, &c)?;
            if matches!(v, Value::Null) {
                crate::mutation::set_or_remove(vm, &h, n, "popovertarget", None)?;
                h.popover_targets.borrow_mut().remove(&n.pack());
                return Ok(Value::Undefined);
            }
            let is_element =
                matches!(vm.host_data(&v), Some((c, _)) if crate::class::implements(c, C::Element));
            let Some(t) = node_of(vm, &v).filter(|_| is_element) else {
                return vm.type_error("popoverTargetElement must be an Element or null");
            };
            crate::mutation::set_or_remove(vm, &h, n, "popovertarget", Some(""))?;
            h.popover_targets.borrow_mut().insert(n.pack(), t.pack());
            Ok(Value::Undefined)
        }),
    );
    // popoverTargetAction reflects, limited to toggle (default), show and hide.
    attr(
        vm,
        proto,
        "popoverTargetAction",
        |vm, c| {
            let (h, n) = this_el(vm, &c)?;
            let v = with_doc(vm, &h, n.doc, |d| {
                d.attr(n.id, "popovertargetaction").map(str::to_ascii_lowercase)
            })?;
            Ok(js(match v.as_deref() {
                Some("show") => "show",
                Some("hide") => "hide",
                _ => "toggle",
            }))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = this_el(vm, &c)?;
            crate::mutation::set_or_remove(vm, &h, n, "popovertargetaction", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
}
