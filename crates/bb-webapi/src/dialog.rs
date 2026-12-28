//! The dialog element (HTML §4.11.4): `show()`, `showModal()`, `close()` and
//! `requestClose()`, `returnValue`, `closedBy`, the `beforetoggle`, `toggle`, `cancel` and
//! `close` events, modal dialogs (`:modal`, blocking the rest of the document so it is
//! inert), the dialog focusing steps, close requests (Escape) and light dismiss for
//! `closedby=any`.
//!
//! Each window keeps its document's open dialogs (in the order they opened, each with its
//! close watcher in the window's close watcher manager, `close_watcher.rs`), each dialog's "is modal" flag (also the node's
//! `MODAL` flag, which `:modal` matches), previously focused element, request close return
//! value and coalesced toggle task, and its return values.

use std::collections::HashMap;
use std::rc::Rc;

use bb_dom::{Document, NodeFlags, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, op};

/// A window's dialogs.
#[derive(Default)]
pub struct State {
    /// The document's open dialogs list, oldest first: (dialog, close watcher).
    open: Vec<(NodeId, u64)>,
    /// Modal dialogs, bottom first (the top layer's dialogs).
    modal: Vec<NodeId>,
    previously_focused: HashMap<NodeId, NodeId>,
    /// Each dialog's returnValue (absent: "").
    return_value: HashMap<NodeId, String>,
    /// Each dialog's request close return value (absent: null).
    request_close_value: HashMap<NodeId, String>,
    /// Each dialog's toggle task tracker: (old state open, new state open, task).
    toggles: HashMap<NodeId, (bool, bool, u64)>,
    next_task: u64,
    /// The dialog under the last pointerdown (light dismiss), and whether one happened.
    pointerdown: Option<Option<NodeId>>,
    /// Dialogs that `close` is closing (their open attribute's removal isn't a separate close).
    closing: Vec<NodeId>,
}

fn doc<T>(w: &Host, f: impl FnOnce(&Document) -> T) -> T {
    f(&w.docs.borrow()[w.main() as usize])
}

/// The window whose document `n` is in, if that document is fully active.
fn window_of(h: &Host, n: NodeRef) -> Option<Rc<Host>> {
    crate::frames::doc_window(h, n.doc).filter(|w| w.main() == n.doc)
}

/// Whether `n` is a dialog in the modal state.
pub fn is_modal(d: &Document, n: NodeId) -> bool {
    d.node(n).flags.contains(NodeFlags::MODAL)
}

fn fire_beforetoggle(vm: &mut Vm, w: &Host, n: NodeRef, open: bool) -> JsResult<bool> {
    fire_beforetoggle_from(vm, w, n, open, None)
}

fn fire_beforetoggle_from(
    vm: &mut Vm,
    w: &Host,
    n: NodeRef,
    open: bool,
    source: Option<NodeRef>,
) -> JsResult<bool> {
    let e = crate::events::trusted_event(vm, w, C::ToggleEvent, "beforetoggle", false, open);
    let state = |open: bool| js(if open { "open" } else { "closed" });
    crate::events::set_field(vm, e, "oldState", state(!open));
    crate::events::set_field(vm, e, "newState", state(open));
    if let Some(s) = source {
        let v = wrap(vm, w, s)?;
        crate::events::set_field(vm, e, "source", v);
    }
    let t = wrap(vm, w, n)?;
    crate::events::dispatch(vm, w, e, t)
}

/// "Queue a dialog toggle event task": a task still queued is canceled, keeping its old state.
fn queue_toggle(w: &Host, n: NodeRef, old_open: bool, new_open: bool) {
    let mut s = w.dialogs.borrow_mut();
    s.next_task += 1;
    let seq = s.next_task;
    let old_open = s.toggles.get(&n.id).map_or(old_open, |t| t.0);
    s.toggles.insert(n.id, (old_open, new_open, seq));
    drop(s);
    w.tasks.borrow_mut().push_back(Task::DialogToggle(n, seq));
}

/// Run a queued dialog toggle task (if it is still the dialog's).
pub fn run_toggle(vm: &mut Vm, h: &Host, n: NodeRef, seq: u64) -> JsResult<()> {
    let entry = {
        let mut s = h.dialogs.borrow_mut();
        match s.toggles.get(&n.id) {
            Some(&(o, nw, t)) if t == seq => {
                s.toggles.remove(&n.id);
                Some((o, nw))
            }
            _ => None,
        }
    };
    let Some((old_open, new_open)) = entry else { return Ok(()) };
    let state = |open: bool| js(if open { "open" } else { "closed" });
    let e = crate::events::trusted_event(vm, h, C::ToggleEvent, "toggle", false, false);
    crate::events::set_field(vm, e, "oldState", state(old_open));
    crate::events::set_field(vm, e, "newState", state(new_open));
    let t = wrap(vm, h, n)?;
    crate::events::dispatch(vm, h, e, t)?;
    Ok(())
}

/// The document's blocking modal dialog is its topmost modal dialog.
fn update_blocking(w: &Host) {
    let top = w.dialogs.borrow().modal.last().copied();
    w.docs.borrow_mut()[w.main() as usize].set_blocking_modal(top);
    w.mark_dirty();
}

fn set_modal(w: &Host, n: NodeId, modal: bool) {
    w.docs.borrow_mut()[w.main() as usize].set_flag(n, NodeFlags::MODAL, modal);
    {
        let mut s = w.dialogs.borrow_mut();
        s.modal.retain(|&x| x != n);
        if modal {
            s.modal.push(n);
        }
    }
    update_blocking(w);
}

/// The "dialog focusing steps": the dialog's autofocus control, else its focus delegate,
/// else the dialog itself.
pub(crate) fn focusing_steps(vm: &mut Vm, w: &Host, n: NodeRef) -> JsResult<()> {
    let control = doc(w, |d| {
        if d.attr(n.id, "autofocus").is_some() {
            return n.id;
        }
        let desc: Vec<NodeId> = d.descendants(n.id).skip(1).filter(|&x| d.element(x).is_some()).collect();
        desc.iter()
            .copied()
            .find(|&x| d.attr(x, "autofocus").is_some() && d.focus_target(x).is_some())
            .and_then(|x| d.focus_target(x))
            .or_else(|| desc.iter().find_map(|&x| d.focus_target(x)))
            .unwrap_or(n.id)
    });
    let focused = doc(w, |d| d.focus_target(control).is_some());
    if focused {
        crate::focus::focusing_steps(vm, w, n.with(control))?;
    } else {
        // With nothing to focus, the dialog itself is focused.
        let old = doc(w, |d| d.focused());
        crate::focus::update(vm, w, n.doc, old, Some(n.id))?;
    }
    w.autofocus_processed.set(true);
    Ok(())
}

/// Hide the popovers that aren't ancestors of a dialog that is opening.
fn hide_popovers(vm: &mut Vm, w: &Host, n: NodeRef) -> JsResult<()> {
    crate::popover::hide_popovers_for(vm, w, n.id)
}

/// `show()`.
fn show(vm: &mut Vm, w: &Rc<Host>, n: NodeRef) -> JsResult<()> {
    let (open, modal) = doc(w, |d| (d.attr(n.id, "open").is_some(), is_modal(d, n.id)));
    if open && !modal {
        return Ok(());
    }
    if open {
        return throw(vm, "InvalidStateError", "the dialog is open as a modal dialog");
    }
    if !fire_beforetoggle(vm, w, n, true)? || doc(w, |d| d.attr(n.id, "open").is_some()) {
        return Ok(());
    }
    queue_toggle(w, n, false, true);
    crate::mutation::set_or_remove(vm, w, n, "open", Some(""))?;
    set_modal(w, n.id, false);
    let focused = doc(w, |d| d.focused());
    if let Some(f) = focused {
        w.dialogs.borrow_mut().previously_focused.insert(n.id, f);
    }
    hide_popovers(vm, w, n)?;
    focusing_steps(vm, w, n)
}

/// `showModal()`.
fn show_modal(vm: &mut Vm, w: &Rc<Host>, n: NodeRef) -> JsResult<()> {
    show_modal_from(vm, w, n, None)
}

/// `showModal()` with the element that invoked it (a command button) as the events' source.
fn show_modal_from(vm: &mut Vm, w: &Rc<Host>, n: NodeRef, source: Option<NodeRef>) -> JsResult<()> {
    let (open, modal, connected, popover) = doc(w, |d| {
        (
            d.attr(n.id, "open").is_some(),
            is_modal(d, n.id),
            d.is_connected(n.id),
            d.node(n.id).flags.contains(NodeFlags::POPOVER_OPEN),
        )
    });
    if open && modal {
        return Ok(());
    }
    if open {
        return throw(vm, "InvalidStateError", "the dialog is already open");
    }
    if !connected {
        return throw(vm, "InvalidStateError", "the dialog isn't connected");
    }
    if popover {
        return throw(vm, "InvalidStateError", "the dialog is a showing popover");
    }
    if !fire_beforetoggle_from(vm, w, n, true, source)? {
        return Ok(());
    }
    let ok = doc(w, |d| {
        d.attr(n.id, "open").is_none()
            && d.is_connected(n.id)
            && !d.node(n.id).flags.contains(NodeFlags::POPOVER_OPEN)
    });
    if !ok {
        return Ok(());
    }
    queue_toggle(w, n, false, true);
    crate::mutation::set_or_remove(vm, w, n, "open", Some(""))?;
    set_modal(w, n.id, true);
    let focused = doc(w, |d| d.focused());
    if let Some(f) = focused {
        w.dialogs.borrow_mut().previously_focused.insert(n.id, f);
    }
    hide_popovers(vm, w, n)?;
    focusing_steps(vm, w, n)
}

/// "Close the dialog" `n` with `result`.
pub fn close(vm: &mut Vm, h: &Host, n: NodeRef, result: Option<String>) -> JsResult<()> {
    let Some(w) = window_of(h, n) else {
        // A dialog in a document without a window: only its attribute and return value.
        if with_doc(vm, h, n.doc, |d| d.attr(n.id, "open").is_some())? {
            crate::mutation::set_or_remove(vm, h, n, "open", None)?;
        }
        return Ok(());
    };
    if doc(&w, |d| d.attr(n.id, "open").is_none()) {
        return Ok(());
    }
    fire_beforetoggle(vm, &w, n, false)?;
    if doc(&w, |d| d.attr(n.id, "open").is_none()) {
        return Ok(());
    }
    queue_toggle(&w, n, true, false);
    let was_modal = doc(&w, |d| is_modal(d, n.id));
    w.dialogs.borrow_mut().closing.push(n.id);
    let r = crate::mutation::set_or_remove(vm, &w, n, "open", None);
    w.dialogs.borrow_mut().closing.retain(|&x| x != n.id);
    r?;
    // (The attribute change steps leave the open dialogs list and the modal state.)
    cleanup(&w, n.id);
    {
        let mut s = w.dialogs.borrow_mut();
        if let Some(r) = result {
            s.return_value.insert(n.id, r);
        }
        s.request_close_value.remove(&n.id);
    }
    let previous = w.dialogs.borrow_mut().previously_focused.remove(&n.id);
    if let Some(p) = previous {
        let inside =
            doc(&w, |d| d.focused().is_some_and(|f| d.is_shadow_including_inclusive_ancestor(n.id, f)));
        if inside || was_modal {
            crate::focus::focusing_steps(vm, &w, n.with(p))?;
        }
    }
    // Queue an element task to fire `close`.
    w.tasks.borrow_mut().push_back(Task::DialogClose(n));
    Ok(())
}

/// Fire the queued `close` event at `n`.
pub fn run_close(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let e = crate::events::trusted_event(vm, h, C::Event, "close", false, false);
    let t = wrap(vm, h, n)?;
    crate::events::dispatch(vm, h, e, t)?;
    Ok(())
}

/// The dialog leaves the open dialogs list and the modal state (its open attribute went away
/// or it left the document).
fn cleanup(w: &Host, n: NodeId) {
    if let Some(id) = watcher_of(w, n) {
        crate::close_watcher::destroy(w, id);
    }
    w.dialogs.borrow_mut().open.retain(|&(x, _)| x != n);
    if doc(w, |d| is_modal(d, n)) {
        set_modal(w, n, false);
    }
}

/// The dialog's computed closed-by state: `any`, `closerequest` or `none`.
fn closed_by(d: &Document, n: NodeId) -> &'static str {
    match d.attr(n, "closedby").map(str::to_ascii_lowercase).as_deref() {
        Some("any") => "any",
        Some("closerequest") => "closerequest",
        Some("none") => "none",
        // The Auto state: modal dialogs close on requests, others don't.
        _ if is_modal(d, n) => "closerequest",
        _ => "none",
    }
}

/// Dialog `n`'s close watcher, while it's in the open dialogs list.
fn watcher_of(w: &Host, n: NodeId) -> Option<u64> {
    w.dialogs.borrow().open.iter().find(|&&(x, _)| x == n).map(|&(_, id)| id)
}

/// "Request to close" dialog `n`: its close watcher's request close (`by_script` for
/// `requestClose()` and the request-close command, whose cancel event is always cancelable
/// and which work whatever the closed-by state).
fn request_close(vm: &mut Vm, w: &Rc<Host>, n: NodeRef, by_script: bool) -> JsResult<()> {
    if doc(w, |d| d.attr(n.id, "open").is_none() || !d.is_connected(n.id)) {
        return Ok(());
    }
    let Some(id) = watcher_of(w, n.id) else { return Ok(()) };
    crate::close_watcher::request_close(vm, w, id, !by_script, by_script)?;
    Ok(())
}

/// A dialog close watcher's get enabled state: its closed-by state isn't none.
pub fn close_watcher_enabled(w: &Host, n: NodeId) -> bool {
    doc(w, |d| closed_by(d, n) != "none")
}

/// A dialog close watcher's cancel action: fire `cancel` (cancelable if the close may be
/// prevented); whether the close goes on.
pub fn cancel_action(vm: &mut Vm, w: &Rc<Host>, n: NodeId, can_prevent: bool) -> JsResult<bool> {
    let e = crate::events::trusted_event(vm, w, C::Event, "cancel", false, can_prevent);
    let t = wrap(vm, w, NodeRef { doc: w.main(), id: n })?;
    crate::events::dispatch(vm, w, e, t)
}

/// A dialog close watcher's close action: close the dialog with its request close return
/// value.
pub fn close_action(vm: &mut Vm, w: &Rc<Host>, n: NodeId) -> JsResult<()> {
    let result = w.dialogs.borrow().request_close_value.get(&n).cloned();
    close(vm, w, NodeRef { doc: w.main(), id: n }, result)
}

/// HTML "light dismiss open dialogs" for `e`, a trusted pointerdown or pointerup at `target`:
/// a press that starts and ends outside the newest open dialog whose closed-by state is
/// `any` closes it.
pub fn pointer_event(vm: &mut Vm, w: &Rc<Host>, ty: &str, target: Option<NodeId>, e: ObjRef) -> JsResult<()> {
    let open = w.dialogs.borrow().open.clone();
    let Some(&(top, _)) = open.last() else { return Ok(()) };
    let Some(t) = target else { return Ok(()) };
    // "Nearest clicked dialog": the innermost open dialog the press is in. One at a modal dialog
    // but outside of its box is at its backdrop.
    let mut backdrop = false;
    if doc(w, |d| d.blocking_modal() == Some(t)) {
        if let Some(b) = crate::css::box_info_of(vm, w, NodeRef { doc: w.main(), id: t })? {
            let at = |name: &str| match crate::events::get_field(vm, e, name) {
                Some(Value::Number(n)) => n,
                _ => 0.0,
            };
            let (x, y) = (at("clientX"), at("clientY"));
            let (sx, sy) = crate::scroll::position(w);
            backdrop = b.in_padding(x + sx, y + sy).is_none_or(|(x, y)| {
                let (x, y) = (x + b.client[0], y + b.client[1]);
                x < 0.0 || y < 0.0 || x > b.plain[2] || y > b.plain[3]
            });
        }
    }
    let clicked = doc(w, |d| {
        let mut cur = (!backdrop).then_some(t);
        while let Some(x) = cur {
            if open.iter().any(|&(o, _)| o == x) {
                return Some(x);
            }
            cur = d.flat_parent(x);
        }
        None
    });
    if ty == "pointerdown" {
        w.dialogs.borrow_mut().pointerdown = Some(clicked);
        return Ok(());
    }
    if ty != "pointerup" {
        return Ok(());
    }
    let down = w.dialogs.borrow_mut().pointerdown.take();
    if down != Some(clicked) || clicked == Some(top) {
        return Ok(());
    }
    // Close the open dialogs above the clicked one, newest first, while their closed-by
    // state is any.
    let mut i = open.len();
    while i > 0 {
        i -= 1;
        let (x, _) = open[i];
        if Some(x) == clicked || doc(w, |d| closed_by(d, x)) != "any" {
            break;
        }
        request_close(vm, w, NodeRef { doc: w.main(), id: x }, false)?;
    }
    Ok(())
}

/// The open attribute changed (HTML §4.11.4 attribute change steps): a dialog that gains it
/// joins the open dialogs list; one that loses it leaves the list and the modal state.
pub fn attribute_changed(h: &Host, n: NodeRef, local: &str) {
    if local != "open" {
        return;
    }
    let Some(w) = window_of(h, n) else { return };
    let (is_dialog, open, connected) =
        doc(&w, |d| (d.is_html(n.id, "dialog"), d.attr(n.id, "open").is_some(), d.is_connected(n.id)));
    if !is_dialog {
        return;
    }
    if open && connected {
        if !w.dialogs.borrow().open.iter().any(|&(x, _)| x == n.id) {
            // The dialog setup steps: it joins the open dialogs list with a close watcher.
            let id = crate::close_watcher::establish(&w, crate::close_watcher::Owner::Dialog(n.id));
            w.dialogs.borrow_mut().open.push((n.id, id));
        }
    } else if !open {
        // Removing the attribute directly (not through close()) still fires `close` for an
        // open dialog.
        let listed = w.dialogs.borrow().open.iter().any(|&(x, _)| x == n.id);
        let closing = w.dialogs.borrow().closing.contains(&n.id);
        cleanup(&w, n.id);
        if listed && !closing {
            w.tasks.borrow_mut().push_back(Task::DialogClose(n));
        }
    }
}

/// The dialog insertion steps for the dialogs in the inserted subtrees `roots`: an open one is set
/// up.
pub fn inserted(vm: &mut Vm, h: &Host, roots: &[NodeRef]) -> JsResult<()> {
    let Some(first) = roots.first() else { return Ok(()) };
    let found = with_doc(vm, h, first.doc, |d| {
        let all = roots.iter().flat_map(|r| d.shadow_including_descendants(r.id));
        all.filter(|&x| d.is_html(x, "dialog")).collect::<Vec<_>>()
    })?;
    for x in found {
        attribute_changed(h, first.with(x), "open");
    }
    Ok(())
}

/// `inserted` for what the parser made: the nodes of document `doc` from index `before` on.
pub fn parsed(h: &Host, doc: u32, before: usize) {
    let found: Vec<NodeId> = {
        let Ok(docs) = h.docs.try_borrow() else { return };
        let Some(d) = docs.get(doc as usize) else { return };
        (before..d.len()).map(|i| NodeId(i as u32)).filter(|&x| d.is_html(x, "dialog")).collect()
    };
    for id in found {
        attribute_changed(h, NodeRef { doc, id }, "open");
    }
}

/// HTML element removing steps: a removed dialog (or one in the removed subtree) leaves the
/// open dialogs list and the modal state.
pub fn removed(h: &Host, node: NodeRef) {
    let Some(w) = window_of(h, node) else { return };
    let dialogs: Vec<NodeId> = {
        let s = w.dialogs.borrow();
        let ids: Vec<NodeId> = s.open.iter().map(|&(x, _)| x).chain(s.modal.iter().copied()).collect();
        drop(s);
        doc(&w, |d| {
            ids.into_iter().filter(|&x| d.is_shadow_including_inclusive_ancestor(node.id, x)).collect()
        })
    };
    for x in dialogs {
        cleanup(&w, x);
    }
}

/// HTML §4.10.21.3 form submission with the dialog method: the form's nearest ancestor
/// dialog closes with the submitter's value.
pub fn submit_form(vm: &mut Vm, h: &Host, form: NodeRef, submitter: Option<NodeRef>) -> JsResult<()> {
    let found = with_doc(vm, h, form.doc, |d| {
        let dialog = d.ancestors(form.id).find(|&a| d.is_html(a, "dialog"))?;
        let result = submitter.and_then(|s| {
            if d.is_html(s.id, "input") && d.input_type(s.id) == bb_dom::InputType::Image {
                // The selected coordinate (none without a pointer).
                let at = h.selected_coordinate.get().filter(|(n, _)| *n == s).map_or((0, 0), |(_, at)| at);
                return Some(format!("{},{}", at.0, at.1));
            }
            d.attr(s.id, "value").map(str::to_string)
        });
        Some((dialog, result))
    })?;
    let Some((dialog, result)) = found else { return Ok(()) };
    close(vm, h, form.with(dialog), result)
}

fn this_dialog(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, NodeRef)> {
    this_node(vm, &c.this, C::HTMLDialogElement)
}

/// An optional DOMString argument (undefined: None).
fn opt_string(vm: &mut Vm, v: &Value) -> JsResult<Option<String>> {
    if v.is_undefined() {
        Ok(None)
    } else {
        Ok(Some(rstr(vm, v)?))
    }
}

/// HTMLDialogElement's members.
pub fn setup(vm: &mut Vm, proto: ObjRef) {
    crate::html::reflect(vm, proto, "open", "open", crate::html::Reflect::Bool);
    attr(
        vm,
        proto,
        "returnValue",
        |vm, c| {
            let (h, n) = this_dialog(vm, &c)?;
            let w = window_of(&h, n).unwrap_or(h);
            let v = w.dialogs.borrow().return_value.get(&n.id).cloned().unwrap_or_default();
            Ok(js(&v))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = this_dialog(vm, &c)?;
            let w = window_of(&h, n).unwrap_or(h);
            w.dialogs.borrow_mut().return_value.insert(n.id, v);
            Ok(Value::Undefined)
        }),
    );
    // closedBy reflects, limited to known values; its default is the computed state.
    attr(
        vm,
        proto,
        "closedBy",
        |vm, c| {
            let (h, n) = this_dialog(vm, &c)?;
            Ok(js(with_doc(vm, &h, n.doc, |d| closed_by(d, n.id))?))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = this_dialog(vm, &c)?;
            crate::mutation::set_or_remove(vm, &h, n, "closedby", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "show", 0, |vm, c| {
        let (h, n) = this_dialog(vm, &c)?;
        let Some(w) = window_of(&h, n) else {
            // A dialog in a document without a window just gets the attribute.
            if with_doc(vm, &h, n.doc, |d| d.attr(n.id, "open").is_none())? {
                crate::mutation::set_or_remove(vm, &h, n, "open", Some(""))?;
            }
            return Ok(Value::Undefined);
        };
        show(vm, &w, n)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "showModal", 0, |vm, c| {
        let (h, n) = this_dialog(vm, &c)?;
        let Some(w) = window_of(&h, n) else {
            return throw(vm, "InvalidStateError", "the dialog's document isn't fully active");
        };
        show_modal(vm, &w, n)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "close", 0, |vm, c| {
        let result = opt_string(vm, &c.arg(0))?;
        let (h, n) = this_dialog(vm, &c)?;
        close(vm, &h, n, result)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "requestClose", 0, |vm, c| {
        let result = opt_string(vm, &c.arg(0))?;
        let (h, n) = this_dialog(vm, &c)?;
        let Some(w) = window_of(&h, n) else { return Ok(Value::Undefined) };
        if with_doc(vm, &h, n.doc, |d| d.attr(n.id, "open").is_none())? {
            return Ok(Value::Undefined);
        }
        {
            let mut s = w.dialogs.borrow_mut();
            match result {
                Some(r) => s.request_close_value.insert(n.id, r),
                None => s.request_close_value.remove(&n.id),
            };
        }
        request_close(vm, &w, n, true)?;
        Ok(Value::Undefined)
    });
}

/// A dialog command (HTML §4.10.6 command steps for dialogs) from button `invoker`.
pub fn command(vm: &mut Vm, h: &Host, n: NodeRef, cmd: &str, invoker: NodeRef) -> JsResult<()> {
    let Some(w) = window_of(h, n) else { return Ok(()) };
    let (open, connected) = doc(&w, |d| (d.attr(n.id, "open").is_some(), d.is_connected(n.id)));
    match cmd {
        "show-modal" if !open && connected => {
            // showModal() without its exceptions.
            let popover = doc(&w, |d| d.node(n.id).flags.contains(NodeFlags::POPOVER_OPEN));
            if !popover {
                show_modal_from(vm, &w, n, Some(invoker))?;
            }
        }
        "close" if open => {
            let value = with_doc(vm, h, invoker.doc, |d| d.attr(invoker.id, "value").map(str::to_string))?;
            close(vm, &w, n, value)?;
        }
        "request-close" if open => {
            let value = with_doc(vm, h, invoker.doc, |d| d.attr(invoker.id, "value").map(str::to_string))?;
            {
                let mut s = w.dialogs.borrow_mut();
                match value {
                    Some(r) => s.request_close_value.insert(n.id, r),
                    None => s.request_close_value.remove(&n.id),
                };
            }
            request_close(vm, &w, n, true)?;
        }
        _ => {}
    }
    Ok(())
}
