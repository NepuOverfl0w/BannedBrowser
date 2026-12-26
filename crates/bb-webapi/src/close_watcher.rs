//! Close requests and close watchers (HTML §6.9).
//!
//! Each window has a close watcher manager: its close watchers in groups (a list of lists,
//! oldest first), the allowed number of groups, and whether the next user activation allows
//! a new group. A close watcher belongs to an open dialog, a showing auto or hint popover, or
//! a CloseWatcher object; its cancel and close actions depend on which. A close request
//! (Escape) processes the newest group's watchers, newest first; without a user activation
//! between them, watchers share a group, so one request closes them all.

use std::collections::HashMap;
use std::rc::Rc;

use bb_dom::NodeId;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::op;

/// What a close watcher closes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Owner {
    /// An open dialog in the window's document.
    Dialog(NodeId),
    /// A showing auto or hint popover in the window's document.
    Popover(NodeId),
    /// A CloseWatcher object.
    Api(ObjRef),
}

struct Watcher {
    owner: Owner,
    /// "Is running cancel action".
    running_cancel: bool,
    /// The CloseWatcher's AbortSignal, which destroys it when aborted.
    signal: Option<ObjRef>,
}

/// A window's close watcher manager.
pub struct Manager {
    groups: Vec<Vec<u64>>,
    allowed_groups: usize,
    next_activation_allows_group: bool,
    watchers: HashMap<u64, Watcher>,
    next_id: u64,
    /// The last history-action activation timestamp (HTML §6.4.3): the activation a close
    /// request last consumed.
    history_action_activation: f64,
}

impl Default for Manager {
    fn default() -> Self {
        Manager {
            groups: Vec::new(),
            allowed_groups: 1,
            // "Next user interaction allows a new group" starts true.
            next_activation_allows_group: true,
            watchers: HashMap::new(),
            next_id: 1,
            history_action_activation: f64::NEG_INFINITY,
        }
    }
}

impl Manager {
    /// The CloseWatcher objects and signals the manager keeps alive.
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        for w in self.watchers.values() {
            if let Owner::Api(o) = w.owner {
                out.push(o);
            }
            out.extend(w.signal);
        }
    }
}

/// "Establish a close watcher" for window `w`.
pub fn establish(w: &Host, owner: Owner) -> u64 {
    let mut m = w.close_watchers.borrow_mut();
    let id = m.next_id;
    m.next_id += 1;
    m.watchers.insert(id, Watcher { owner, running_cancel: false, signal: None });
    if m.groups.len() < m.allowed_groups {
        m.groups.push(vec![id]);
    } else if let Some(last) = m.groups.last_mut() {
        last.push(id);
    } else {
        m.groups.push(vec![id]);
    }
    m.next_activation_allows_group = true;
    id
}

/// Whether close watcher `id` is active: in one of the manager's groups.
pub fn is_active(w: &Host, id: u64) -> bool {
    w.close_watchers.borrow().groups.iter().any(|g| g.contains(&id))
}

/// "Destroy" close watcher `id`: it leaves its group, and an emptied group goes away.
pub fn destroy(w: &Host, id: u64) {
    let mut m = w.close_watchers.borrow_mut();
    for g in m.groups.iter_mut() {
        g.retain(|&x| x != id);
    }
    m.groups.retain(|g| !g.is_empty());
    m.watchers.remove(&id);
}

/// "Notify the close watcher manager about user activation" (from activation notification).
pub fn notify_activation(w: &Host) {
    let mut m = w.close_watchers.borrow_mut();
    if m.next_activation_allows_group {
        m.allowed_groups += 1;
        m.next_activation_allows_group = false;
    }
}

/// Whether the window's document is fully active (its frame wasn't removed or navigated
/// away, and its window isn't closed).
fn fully_active(w: &Host) -> bool {
    !w.frames.borrow().destroyed
}

/// Whether the window has history-action activation: its last activation timestamp differs
/// from its last history-action activation timestamp.
pub(crate) fn has_history_action_activation(w: &Host) -> bool {
    let last = w.frames.borrow().last_activation;
    last != f64::INFINITY && last != w.close_watchers.borrow().history_action_activation
}

/// "Consume history-action user activation" (HTML §6.4.3): every window of `w`'s top-level
/// traversable's tree gets its last activation timestamp as its last history-action
/// activation timestamp.
pub(crate) fn consume_history_action_activation(w: &Rc<Host>) {
    let mut stack = vec![crate::frames::top_of(w)];
    while let Some(x) = stack.pop() {
        let last = x.frames.borrow().last_activation;
        x.close_watchers.borrow_mut().history_action_activation = last;
        stack.extend(crate::frames::children(&x).into_iter().map(|(_, c)| c));
    }
}

fn owner(w: &Host, id: u64) -> Option<Owner> {
    w.close_watchers.borrow().watchers.get(&id).map(|x| x.owner)
}

/// A close watcher's "get enabled state": a dialog's is off while its closed-by state is
/// none (unless its `requestClose()` is asking); the others are always on.
fn enabled(w: &Host, id: u64, for_request_close: bool) -> bool {
    match owner(w, id) {
        Some(Owner::Dialog(n)) => for_request_close || crate::dialog::close_watcher_enabled(w, n),
        Some(_) => true,
        None => false,
    }
}

/// The cancel action: whether the close may go on.
fn cancel_action(vm: &mut Vm, w: &Rc<Host>, o: Owner, can_prevent: bool) -> JsResult<bool> {
    match o {
        Owner::Dialog(n) => crate::dialog::cancel_action(vm, w, n, can_prevent),
        Owner::Popover(_) => Ok(true),
        Owner::Api(obj) => {
            let e = crate::events::trusted_event(vm, w, C::Event, "cancel", false, can_prevent);
            crate::events::dispatch(vm, w, e, Value::Object(obj))
        }
    }
}

/// The close action.
fn close_action(vm: &mut Vm, w: &Rc<Host>, o: Owner) -> JsResult<()> {
    match o {
        Owner::Dialog(n) => crate::dialog::close_action(vm, w, n),
        Owner::Popover(n) => crate::popover::close_action(vm, w, n),
        Owner::Api(obj) => {
            let e = crate::events::trusted_event(vm, w, C::Event, "close", false, false);
            crate::events::dispatch(vm, w, e, Value::Object(obj))?;
            Ok(())
        }
    }
}

/// "Request to close" close watcher `id`: run its cancel action (which may prevent the close
/// when `require_history_action` is false, or when the window has history-action activation
/// and a group to spare), then close it. Returns false when the close was prevented.
pub fn request_close(
    vm: &mut Vm,
    w: &Rc<Host>,
    id: u64,
    require_history_action: bool,
    for_request_close: bool,
) -> JsResult<bool> {
    if !is_active(w, id) || !enabled(w, id, for_request_close) {
        return Ok(true);
    }
    let Some(o) = owner(w, id) else { return Ok(true) };
    if w.close_watchers.borrow().watchers.get(&id).is_some_and(|x| x.running_cancel) || !fully_active(w) {
        return Ok(true);
    }
    let can_prevent = !require_history_action || {
        let m = w.close_watchers.borrow();
        m.groups.len() < m.allowed_groups
    } && has_history_action_activation(w);
    set_running(w, id, true);
    let proceed = cancel_action(vm, w, o, can_prevent);
    set_running(w, id, false);
    if !proceed? {
        // Only a cancel action that could prevent the close does.
        if can_prevent {
            consume_history_action_activation(w);
            return Ok(false);
        }
    }
    if !is_active(w, id) || !fully_active(w) {
        return Ok(true);
    }
    close(vm, w, id)?;
    Ok(true)
}

fn set_running(w: &Host, id: u64, on: bool) {
    if let Some(x) = w.close_watchers.borrow_mut().watchers.get_mut(&id) {
        x.running_cancel = on;
    }
}

/// "Close" close watcher `id`: destroy it and run its close action.
pub fn close(vm: &mut Vm, w: &Rc<Host>, id: u64) -> JsResult<()> {
    if !is_active(w, id) || !fully_active(w) {
        return Ok(());
    }
    let Some(o) = owner(w, id) else { return Ok(()) };
    destroy(w, id);
    close_action(vm, w, o)
}

/// "Process close watchers" for a close request: request to close the newest group's
/// watchers, newest first, until one prevents it. Returns whether an enabled watcher was
/// processed.
pub fn process(vm: &mut Vm, w: &Rc<Host>) -> JsResult<bool> {
    let mut processed = false;
    let group = w.close_watchers.borrow().groups.last().cloned();
    if let Some(group) = group {
        for &id in group.iter().rev() {
            if enabled(w, id, false) {
                processed = true;
            }
            if !request_close(vm, w, id, true, false)? {
                break;
            }
        }
    }
    let mut m = w.close_watchers.borrow_mut();
    if m.allowed_groups > 1 {
        m.allowed_groups -= 1;
    }
    Ok(processed)
}

/// An AbortSignal was aborted: the CloseWatchers it was given are destroyed.
pub fn signal_aborted(w: &Host, signal: ObjRef) {
    let ids: Vec<u64> = w
        .close_watchers
        .borrow()
        .watchers
        .iter()
        .filter(|(_, x)| x.signal == Some(signal))
        .map(|(&id, _)| id)
        .collect();
    for id in ids {
        destroy(w, id);
    }
}

// ---- the CloseWatcher interface ----

/// `this` as a CloseWatcher: its window and close watcher.
fn this_watcher(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, u64)> {
    this_of(vm, &c.this, C::CloseWatcher)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    let id = match vm.host_obj(o).and_then(|h| h.slots.first().cloned()) {
        Some(Value::Number(n)) => n as u64,
        _ => 0,
    };
    Ok((host(vm)?, id))
}

/// `new CloseWatcher(options)`.
pub fn ctor(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let Some(nt) = c.new_target else { return vm.type_error("CloseWatcher requires 'new'") };
    let h = host(vm)?;
    // The options' signal (CloseWatcherOptions).
    let signal = match c.arg(0) {
        Value::Undefined | Value::Null => None,
        Value::Object(o) => match vm.get(o, &bb_js::vm::PropKey::lit("signal"))? {
            Value::Undefined => None,
            Value::Object(s)
                if vm.host_data(&Value::Object(s)).is_some_and(|(k, _)| k == C::AbortSignal as u32) =>
            {
                Some(s)
            }
            _ => return vm.type_error("signal must be an AbortSignal"),
        },
        _ => return vm.type_error("the options must be an object"),
    };
    if !h.frames.borrow().window_scope || !fully_active(&h) {
        return throw(vm, "InvalidStateError", "the document isn't fully active");
    }
    let proto = match vm.get(nt, &bb_js::vm::PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::CloseWatcher),
    };
    let o = vm.new_host_object(Some(proto), C::CloseWatcher as u32, 0, false);
    if signal.is_some_and(|s| crate::net::signal_aborted(vm, s)) {
        // An aborted signal: a watcher that's never active.
        if let Some(ho) = vm.host_obj_mut(o) {
            ho.slots = vec![Value::Number(0.0)];
        }
        return Ok(Value::Object(o));
    }
    let id = establish(&h, Owner::Api(o));
    if let Some(x) = h.close_watchers.borrow_mut().watchers.get_mut(&id) {
        x.signal = signal;
    }
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![Value::Number(id as f64)];
    }
    Ok(Value::Object(o))
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "requestClose", 0, |vm, c| {
        let (h, id) = this_watcher(vm, &c)?;
        request_close(vm, &h, id, false, false)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "close", 0, |vm, c| {
        let (h, id) = this_watcher(vm, &c)?;
        close(vm, &h, id)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "destroy", 0, |vm, c| {
        let (h, id) = this_watcher(vm, &c)?;
        destroy(&h, id);
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["oncancel", "onclose"]);
}
