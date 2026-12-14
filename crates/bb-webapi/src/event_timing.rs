//! Event Timing (w3c.github.io/event-timing): PerformanceEventTiming entries for user input
//! events, `first-input`, interaction ids and `performance.interactionCount`, and
//! `performance.eventCounts` (EventCounts).
//!
//! A trusted event of one of the measured types dispatched in a window gets an entry when its
//! dispatch ends (§4.6 "finalize event timing"): its processing start and end, cancelable,
//! target and interaction id. The entries wait for the next rendering update, which gives
//! their duration (§4.7 "report event timing": from the event's timestamp to the rendering
//! update, rounded to 8 ms); then observers whose durationThreshold it meets get them, and
//! those of 104 ms or more go into the performance entry buffer.

use std::collections::HashMap;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::{host, js, this_of, Host};
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// §3 the event types whose timing is measured.
pub const TYPES: &[&str] = &[
    "auxclick",
    "beforeinput",
    "click",
    "compositionend",
    "compositionstart",
    "compositionupdate",
    "contextmenu",
    "dblclick",
    "dragend",
    "dragenter",
    "dragleave",
    "dragover",
    "dragstart",
    "drop",
    "gotpointercapture",
    "input",
    "keydown",
    "keypress",
    "keyup",
    "lostpointercapture",
    "mousedown",
    "mouseenter",
    "mouseleave",
    "mouseout",
    "mouseover",
    "mouseup",
    "pointercancel",
    "pointerdown",
    "pointerenter",
    "pointerleave",
    "pointerout",
    "pointerover",
    "pointerup",
    "touchcancel",
    "touchend",
    "touchstart",
];

/// The default and the least durationThreshold (§2.1, §4.5).
pub const DEFAULT_THRESHOLD: f64 = 104.0;
pub const MIN_THRESHOLD: f64 = 16.0;

/// PerformanceEventTiming's own attributes, in slot order after the entry's.
const ATTRS: &[&str] =
    &["processingStart", "processingEnd", "cancelable", "target", "targetSelector", "interactionId"];

/// A window's Event Timing state.
#[derive(Default)]
pub struct EventTimingState {
    /// Entries waiting for the next rendering update (event and first-input ones).
    pending: Vec<ObjRef>,
    /// The first input has been reported (§4.6 step 9).
    first_input: bool,
    /// Pointerdown entries held until their pointer's pointerup or pointercancel (when
    /// their interaction is known), by pointer, and whether their duration is known.
    held: Vec<(i64, ObjRef, bool)>,
    /// performance.eventCounts: the EventCounts object and its backing Map.
    counts: Option<(ObjRef, ObjRef)>,
    counted: HashMap<String, u64>,
    /// §4.3 the user interaction value and interaction count.
    interaction_value: u64,
    interaction_count: u64,
    /// The interaction id a pointer's pointerdown started (until its pointerup or click),
    /// and the last pointerup's, for the click that follows.
    pointer_ids: HashMap<i64, u64>,
    last_pointerup: Option<u64>,
    /// The interaction id of each key held down, by its `code`, and the last keydown's.
    key_ids: HashMap<String, u64>,
    last_key: Option<u64>,
}

impl EventTimingState {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.pending.iter().copied());
        out.extend(self.held.iter().map(|&(_, e, _)| e));
        if let Some((o, m)) = self.counts {
            out.push(o);
            out.push(m);
        }
    }

    /// A new interaction id (§4.3 "increase the interaction count").
    fn new_interaction(&mut self) -> u64 {
        if self.interaction_value == 0 {
            // A user-agent-defined start (not 0, so ids are never 0).
            self.interaction_value = 7_000;
        }
        self.interaction_value += 7;
        self.interaction_count += 1;
        self.interaction_value
    }
}

/// What dispatch learned before running the listeners: the event's type and processing start.
pub struct Begun {
    ty: String,
    start: f64,
    interaction_id: u64,
}

/// §4.6 "initialize event timing": a trusted event of a measured type dispatched in a window.
pub fn begin(vm: &Vm, h: &Host, e: ObjRef, ty: &str) -> Option<Begun> {
    if !h.frames.borrow().window_scope || !crate::events::is_trusted(vm, e) || !TYPES.contains(&ty) {
        return None;
    }
    // The interaction id is known when dispatch starts: a click that a click forwards
    // (a label's) doesn't take the pointer's.
    let interaction_id = interaction_id(vm, h, e, ty);
    Some(Begun { ty: ty.to_string(), start: crate::perf::coarsen(h.now()), interaction_id })
}

fn number_field(vm: &Vm, e: ObjRef, name: &str) -> Option<f64> {
    match crate::events::get_field(vm, e, name) {
        Some(Value::Number(n)) => Some(n),
        _ => None,
    }
}

/// §4.6 "finalize event timing": the entry, the event count and the interaction id.
pub fn end(vm: &mut Vm, h: &Host, e: ObjRef, target: &Value, begun: Begun) {
    let processing_end = crate::perf::coarsen(h.now());
    let ty = begun.ty;
    count(vm, h, &ty);
    let start = crate::perf::coarsen(crate::events::time_stamp(vm, e));
    let cancelable = crate::events::is_cancelable(vm, e);
    let interaction_id = begun.interaction_id;
    // The target, if it's a node, and its selector.
    let (target, selector) = match crate::host::node_of(vm, target) {
        Some(n) => {
            let selector = crate::host::with_doc(vm, h, n.doc, |d| target_selector(h, d, n.doc, n.id))
                .unwrap_or_default();
            (target.clone(), selector)
        }
        None => (Value::Null, String::new()),
    };
    let entry = new_event_entry(
        vm,
        h,
        &ty,
        start,
        [begun.start, processing_end],
        cancelable,
        target,
        &selector,
        interaction_id,
    );
    let pointer = number_field(vm, e, "pointerId").map_or(1, |n| n as i64);
    let mut et = h.perf.borrow_mut();
    let state = &mut et.events;
    state.pending.push(entry);
    match ty.as_str() {
        // §4.6: a pointerdown's entry waits for the end of its press.
        "pointerdown" => state.held.push((pointer, entry, false)),
        // A contextmenu shown by the press ends it too (there may be no pointerup).
        "pointerup" | "pointercancel" | "contextmenu" => {
            let Some(i) = state.held.iter().position(|&(p, _, _)| p == pointer) else { return };
            let (_, down, reported) = state.held.remove(i);
            let cancel = ty == "pointercancel";
            // A canceled press is no interaction, and no first input.
            let first = !cancel && !state.first_input;
            state.first_input |= first;
            drop(et);
            if cancel {
                if let Some(ho) = vm.host_obj_mut(down) {
                    ho.slots[10] = Value::Number(0.0);
                }
            }
            let copy = first.then(|| copy_as_first_input(vm, h, down));
            if reported {
                // Its duration is known: it goes to observers now.
                let duration = match vm.host_obj(down).and_then(|ho| ho.slots.get(3).cloned()) {
                    Some(Value::Number(n)) => n,
                    _ => 0.0,
                };
                queue_event(vm, h, down, duration);
                if let Some(copy) = copy {
                    crate::perf::queue_entry(vm, h, copy, true);
                }
            } else if let Some(copy) = copy {
                h.perf.borrow_mut().events.pending.push(copy);
            }
        }
        // §4.6 step 9: the first input (the mousedown and click of a press are part of its
        // pointerdown's).
        "keydown" | "mousedown" | "click" if !state.first_input && state.held.is_empty() => {
            state.first_input = true;
            drop(et);
            let copy = copy_as_first_input(vm, h, entry);
            h.perf.borrow_mut().events.pending.push(copy);
        }
        _ => {}
    }
}

/// Queue an `event` entry whose duration is known, if it's long enough for any observer.
fn queue_event(vm: &mut Vm, h: &Host, e: ObjRef, duration: f64) {
    if duration >= MIN_THRESHOLD {
        crate::perf::queue_event_entry(vm, h, e, duration, duration >= DEFAULT_THRESHOLD);
    }
}

/// The interaction id of event `e` of type `ty` (§4.4 "compute interactionId").
fn interaction_id(vm: &Vm, h: &Host, e: ObjRef, ty: &str) -> u64 {
    let pointer = number_field(vm, e, "pointerId").map(|n| n as i64).unwrap_or(1);
    let code = match crate::events::get_field(vm, e, "code") {
        Some(Value::String(s)) => bb_js::vm::to_rust(&s),
        _ => String::new(),
    };
    let composing = matches!(crate::events::get_field(vm, e, "isComposing"), Some(Value::Bool(true)));
    let mut p = h.perf.borrow_mut();
    let s = &mut p.events;
    match ty {
        "pointerdown" => {
            let id = s.new_interaction();
            s.pointer_ids.insert(pointer, id);
            s.last_key = None;
            id
        }
        // A pointerup without its pointerdown is no interaction.
        "pointerup" => {
            let id = s.pointer_ids.remove(&pointer).unwrap_or(0);
            s.last_pointerup = Some(id);
            id
        }
        "contextmenu" => s.pointer_ids.get(&pointer).copied().or(s.last_pointerup).unwrap_or(0),
        // A click from a press, or from a key (a button's Space or a link's Enter).
        "click" | "auxclick" => s.last_pointerup.take().or_else(|| s.last_key.take()).unwrap_or(0),
        "keydown" if !composing => {
            let id = s.new_interaction();
            s.key_ids.insert(code, id);
            s.last_key = Some(id);
            id
        }
        "keypress" if !composing => s.key_ids.get(&code).copied().unwrap_or(0),
        "keyup" if !composing => s.key_ids.remove(&code).unwrap_or(0),
        _ => 0,
    }
}

/// targetSelector (a tentative addition): a selector path to the target from its nearest
/// inclusive ancestor with an ID, or from the root, as `HTML > BODY:nth-child(2) > DIV#x`.
fn target_selector(h: &Host, d: &bb_dom::Document, doc: u32, n: bb_dom::NodeId) -> String {
    let plain = |id: &str| {
        !id.is_empty()
            && !id.starts_with(|c: char| c.is_ascii_digit() || c == '-')
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    let mut parts = Vec::new();
    let mut cur = Some(n);
    while let Some(c) = cur {
        let Some(e) = d.element(c) else { break };
        let tag = crate::dom::tag_name(h, doc, e);
        if let Some(id) = e.attr("id").filter(|id| plain(id)) {
            parts.push(format!("{tag}#{id}"));
            break;
        }
        let parent = d.parent(c).filter(|&p| d.element(p).is_some());
        match parent {
            Some(p) => {
                let k =
                    d.children(p).filter(|&x| d.element(x).is_some()).position(|x| x == c).unwrap_or(0) + 1;
                parts.push(format!("{tag}:nth-child({k})"));
            }
            None => parts.push(tag),
        }
        cur = parent;
    }
    parts.reverse();
    parts.join(" > ")
}

#[allow(clippy::too_many_arguments)]
fn new_event_entry(
    vm: &mut Vm,
    h: &Host,
    name: &str,
    start: f64,
    [processing_start, processing_end]: [f64; 2],
    cancelable: bool,
    target: Value,
    selector: &str,
    interaction_id: u64,
) -> ObjRef {
    let o = vm.new_host_object(
        Some(h.proto(C::PerformanceEventTiming)),
        C::PerformanceEventTiming as u32,
        0,
        false,
    );
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![
            js(name),
            js("event"),
            Value::Number(start),
            Value::Number(0.0),
            Value::Null,
            Value::Number(processing_start),
            Value::Number(processing_end),
            Value::Bool(cancelable),
            target,
            js(selector),
            Value::Number(interaction_id as f64),
        ];
    }
    o
}

fn copy_as_first_input(vm: &mut Vm, h: &Host, e: ObjRef) -> ObjRef {
    let slots = vm.host_obj(e).map(|ho| ho.slots.clone()).unwrap_or_default();
    let o = vm.new_host_object(
        Some(h.proto(C::PerformanceEventTiming)),
        C::PerformanceEventTiming as u32,
        0,
        false,
    );
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = slots;
        ho.slots[1] = js("first-input");
    }
    o
}

/// §4.7 "report event timing", in the rendering update: each waiting entry's duration, then
/// to observers and the buffer. Returns whether any was reported.
pub fn report(vm: &mut Vm, h: &Host) -> bool {
    let pending = std::mem::take(&mut h.perf.borrow_mut().events.pending);
    if pending.is_empty() {
        return false;
    }
    let render = crate::perf::coarsen(h.now());
    for e in pending {
        let (start, processing_end, ty) = {
            let Some(ho) = vm.host_obj(e) else { continue };
            let n = |i: usize| match ho.slots.get(i) {
                Some(Value::Number(n)) => *n,
                _ => 0.0,
            };
            let ty = match ho.slots.get(1) {
                Some(Value::String(s)) => bb_js::vm::to_rust(s),
                _ => String::new(),
            };
            (n(2), n(6), ty)
        };
        // The duration: to the rendering update (at least through processing), rounded to
        // the nearest 8 ms.
        let raw = (render.max(processing_end) - start).max(0.0);
        let duration = (raw / 8.0).round() * 8.0;
        if let Some(ho) = vm.host_obj_mut(e) {
            ho.slots[3] = Value::Number(duration);
        }
        // A held pointerdown goes to observers when its press ends.
        if let Some(held) = h.perf.borrow_mut().events.held.iter_mut().find(|x| x.1 == e) {
            held.2 = true;
            continue;
        }
        if ty == "first-input" {
            crate::perf::queue_entry(vm, h, e, true);
        } else {
            queue_event(vm, h, e, duration);
        }
    }
    true
}

/// Count an event of type `ty` in performance.eventCounts.
fn count(vm: &mut Vm, h: &Host, ty: &str) {
    let n = {
        let mut p = h.perf.borrow_mut();
        let c = p.events.counted.entry(ty.to_string()).or_insert(0);
        *c += 1;
        *c
    };
    if let Some((_, map)) = h.perf.borrow().events.counts {
        let _ = set_map(vm, map, ty, n);
    }
}

fn set_map(vm: &mut Vm, map: ObjRef, key: &str, n: u64) -> JsResult<()> {
    let set = vm.get(map, &PropKey::lit("set"))?;
    vm.call(&set, Value::Object(map), vec![js(key), Value::Number(n as f64)])?;
    Ok(())
}

/// `performance.eventCounts` ([SameObject]): an EventCounts whose backing Map has every
/// measured type, at its count.
pub fn event_counts(vm: &mut Vm, h: &Host) -> R {
    if let Some((o, _)) = h.perf.borrow().events.counts {
        return Ok(Value::Object(o));
    }
    let map_ctor = vm.get(vm.realm.map_proto, &PropKey::lit("constructor"))?;
    let Value::Object(ctor) = map_ctor else { return Ok(Value::Undefined) };
    let Value::Object(map) = vm.construct(ctor, Vec::new(), None)? else { return Ok(Value::Undefined) };
    for ty in TYPES {
        let n = h.perf.borrow().events.counted.get(*ty).copied().unwrap_or(0);
        set_map(vm, map, ty, n)?;
    }
    let o = vm.new_host_object(Some(h.proto(C::EventCounts)), C::EventCounts as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![Value::Object(map)];
    }
    h.perf.borrow_mut().events.counts = Some((o, map));
    Ok(Value::Object(o))
}

pub fn interaction_count(h: &Host) -> f64 {
    h.perf.borrow().events.interaction_count as f64
}

/// EventCounts (§2.2): a readonly maplike over the backing Map.
pub fn setup_event_counts(vm: &mut Vm, proto: ObjRef) {
    fn backing(vm: &mut Vm, c: &NativeCall) -> JsResult<Value> {
        this_of(vm, &c.this, C::EventCounts)?;
        let Value::Object(o) = c.this else { return Ok(Value::Undefined) };
        Ok(vm.host_obj(o).and_then(|h| h.slots.first().cloned()).unwrap_or_default())
    }
    fn forward(vm: &mut Vm, c: &NativeCall, method: &'static str) -> R {
        let map = backing(vm, c)?;
        let Value::Object(m) = map else { return Ok(Value::Undefined) };
        let f = vm.get(m, &PropKey::lit(method))?;
        vm.call(&f, map, c.args.clone())
    }
    attr(
        vm,
        proto,
        "size",
        |vm, c| {
            let map = backing(vm, &c)?;
            let Value::Object(m) = map else { return Ok(Value::Undefined) };
            vm.get(m, &PropKey::lit("size"))
        },
        None,
    );
    op(vm, proto, "get", 1, |vm, c| forward(vm, &c, "get"));
    op(vm, proto, "has", 1, |vm, c| forward(vm, &c, "has"));
    op(vm, proto, "keys", 0, |vm, c| forward(vm, &c, "keys"));
    op(vm, proto, "values", 0, |vm, c| forward(vm, &c, "values"));
    op(vm, proto, "entries", 0, |vm, c| forward(vm, &c, "entries"));
    op(vm, proto, "forEach", 1, |vm, c| {
        // The callback's third argument is the EventCounts, not the Map (WebIDL §3.7.12).
        let map = backing(vm, &c)?;
        let this = c.this.clone();
        let f = c.arg(0);
        if !vm.is_callable(&f) {
            return vm.type_error("forEach needs a function");
        }
        let Value::Object(m) = map else { return Ok(Value::Undefined) };
        let entries = vm.get(m, &PropKey::lit("entries"))?;
        let it = vm.call(&entries, map, Vec::new())?;
        let items = crate::host::sequence(vm, &it)?;
        for item in items {
            let Value::Object(pair) = item else { continue };
            let k = vm.get(pair, &PropKey::from_u32(0))?;
            let v = vm.get(pair, &PropKey::from_u32(1))?;
            vm.call(&f, c.arg(1), vec![v, k, this.clone()])?;
        }
        Ok(Value::Undefined)
    });
    // @@iterator is entries.
    let entries = vm.get(proto, &PropKey::lit("entries")).unwrap_or_default();
    let key = PropKey::Sym(vm.realm.sym_iterator.clone());
    vm.heap.obj_mut(proto).props.insert(key, bb_js::vm::heap::Prop::data(entries, true, false, true));
}

pub fn setup_event_timing(vm: &mut Vm, proto: ObjRef) {
    for (i, name) in ATTRS.iter().enumerate() {
        crate::idl::attr_with(vm, proto, name, getter, None, vec![Value::Number(i as f64)]);
    }
    op(vm, proto, "toJSON", 0, |vm, c| {
        this_of(vm, &c.this, C::PerformanceEventTiming)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let o = vm.new_object();
        let slots = vm.host_obj(e).map(|h| h.slots.clone()).unwrap_or_default();
        for (name, i) in [("name", 0), ("entryType", 1), ("startTime", 2), ("duration", 3)] {
            vm.create_data_property(o, PropKey::named(name), slots.get(i).cloned().unwrap_or_default())?;
        }
        // [Default] toJSON leaves out `target` (a Node isn't a JSON type).
        for (i, name) in ATTRS.iter().enumerate() {
            if *name == "target" {
                continue;
            }
            vm.create_data_property(o, PropKey::named(name), slots.get(5 + i).cloned().unwrap_or_default())?;
        }
        Ok(Value::Object(o))
    });
}

fn getter(vm: &mut Vm, c: NativeCall) -> R {
    this_of(vm, &c.this, C::PerformanceEventTiming)?;
    let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
    let i = match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as usize,
        _ => return Ok(Value::Undefined),
    };
    let v = vm.host_obj(e).and_then(|h| h.slots.get(5 + i).cloned()).unwrap_or_default();
    // §2.1 target: null once the node left the document (no longer connected).
    if ATTRS[i] == "target" {
        if let Some(n) = crate::host::node_of(vm, &v) {
            let h = host(vm)?;
            let connected = crate::host::with_doc(vm, &h, n.doc, |d| d.is_connected(n.id)).unwrap_or(false);
            if !connected {
                return Ok(Value::Null);
            }
        }
    }
    Ok(v)
}
