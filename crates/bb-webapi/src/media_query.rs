//! `matchMedia()` and MediaQueryList (CSSOM View §4.2), and "evaluate media queries and
//! report changes" in the rendering update.
//!
//! A MediaQueryList keeps its serialized media query list, its matches state as of the
//! last evaluation and a creation number. The page's event listener table is the list of
//! MediaQueryLists the report step looks at: one without a `change` listener or `onchange`
//! has no event to fire (so one whose first listener comes later compares with its state
//! when it was made or last reported, not with the last evaluation).

use std::rc::Rc;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::*;
use crate::idl::{attr, op};

type R = JsResult<Value>;

const SLOT_MEDIA: usize = 0;
const SLOT_MATCHES: usize = 1;
const SLOT_ID: usize = 2;

fn slot(vm: &Vm, o: ObjRef, i: usize) -> Value {
    vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or(Value::Undefined)
}

fn set_slot(vm: &mut Vm, o: ObjRef, i: usize, v: Value) {
    if let Some(h) = vm.host_obj_mut(o) {
        if h.slots.len() <= i {
            h.slots.resize(i + 1, Value::Undefined);
        }
        h.slots[i] = v;
    }
}

/// The environment window `h`'s media queries are evaluated against: its viewport, the
/// user's color scheme preference, the screen medium and a device pixel ratio of 1 (as
/// `devicePixelRatio`).
pub fn context(h: &Host) -> bb_css::MediaContext {
    let (width, height) = h.embedder.viewport();
    bb_css::MediaContext {
        width: width as f32,
        height: height as f32,
        dark: h.embedder.prefers_dark(),
        print: false,
        dppx: 1.0,
    }
}

fn evaluate(h: &Host, media: &str) -> bool {
    bb_css::MediaQueryList::parse_str(media).evaluate(&context(h))
}

/// `matchMedia(query)`: a new MediaQueryList for the query, serialized.
pub fn match_media(vm: &mut Vm, c: NativeCall) -> R {
    let query = rstr(vm, &c.arg(0))?;
    let h = host(vm)?;
    let media = bb_css::cssom::serialize_media(&query);
    let matches = evaluate(&h, &media);
    let id = {
        let n = h.misc_str("matchMedia.next").parse::<u64>().unwrap_or(0) + 1;
        h.set_misc_str("matchMedia.next", &n.to_string());
        n
    };
    let o = vm.new_host_object(Some(h.proto(C::MediaQueryList)), C::MediaQueryList as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js(&media), Value::Bool(matches), Value::Number(id as f64)];
    }
    Ok(Value::Object(o))
}

fn this_list(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, ObjRef)> {
    this_of(vm, &c.this, C::MediaQueryList)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    Ok((host(vm)?, o))
}

/// Call EventTarget's `name` (addEventListener/removeEventListener) on `this` for `change`.
fn change_listener(vm: &mut Vm, c: &NativeCall, name: &'static str) -> R {
    let (h, _) = this_list(vm, c)?;
    let cb = c.arg(0);
    if cb.is_nullish() {
        return Ok(Value::Undefined);
    }
    let et = h.proto(C::EventTarget);
    let f = vm.get(et, &bb_js::vm::PropKey::lit(name))?;
    vm.call(&f, c.this.clone(), vec![js("change"), cb])?;
    Ok(Value::Undefined)
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "media",
        |vm, c| {
            let (_, o) = this_list(vm, &c)?;
            Ok(slot(vm, o, SLOT_MEDIA))
        },
        None,
    );
    // Whether the media query list matches the document's state now.
    attr(
        vm,
        proto,
        "matches",
        |vm, c| {
            let (h, o) = this_list(vm, &c)?;
            let media = rstr(vm, &slot(vm, o, SLOT_MEDIA))?;
            Ok(Value::Bool(evaluate(&h, &media)))
        },
        None,
    );
    // The legacy addListener()/removeListener(): aliases of the change event's listeners.
    op(vm, proto, "addListener", 1, |vm, c| change_listener(vm, &c, "addEventListener"));
    op(vm, proto, "removeListener", 1, |vm, c| change_listener(vm, &c, "removeEventListener"));
    crate::events::setup_named_handlers(vm, proto, &["onchange"]);
}

/// The current realm's MediaQueryLists that have listeners (in window `w`'s page's table).
fn lists(vm: &Vm, w: &Host) -> Vec<ObjRef> {
    let realm = vm.cur_realm;
    w.listeners
        .borrow()
        .keys()
        .copied()
        .filter(|&o| match &vm.heap.obj(o).kind {
            bb_js::vm::heap::Kind::Host(x) => x.realm == realm && x.class == C::MediaQueryList as u32,
            _ => false,
        })
        .collect()
}

/// Whether window `w` has a MediaQueryList with listeners (the report step's work).
pub fn has_lists(vm: &Vm, w: &Host) -> bool {
    !lists(vm, w).is_empty()
}

/// CSSOM View §4.2 "evaluate media queries and report changes" for window `w`: each of its
/// MediaQueryLists (in creation order) whose matches state changed since the last time fires
/// a `change` MediaQueryListEvent. Returns whether one fired.
pub fn report_changes(vm: &mut Vm, w: &Rc<Host>) -> JsResult<bool> {
    let mut lists = lists(vm, w);
    if lists.is_empty() {
        return Ok(false);
    }
    lists.sort_by(|a, b| {
        let n = |o: &ObjRef| match slot(vm, *o, SLOT_ID) {
            Value::Number(n) => n,
            _ => 0.0,
        };
        n(a).total_cmp(&n(b))
    });
    let mut fired = false;
    for o in lists {
        let media = rstr(vm, &slot(vm, o, SLOT_MEDIA))?;
        let now = evaluate(w, &media);
        if matches!(slot(vm, o, SLOT_MATCHES), Value::Bool(b) if b == now) {
            continue;
        }
        set_slot(vm, o, SLOT_MATCHES, Value::Bool(now));
        let e = crate::events::trusted_event(vm, w, C::MediaQueryListEvent, "change", false, false);
        crate::events::set_field(vm, e, "media", js(&media));
        crate::events::set_field(vm, e, "matches", Value::Bool(now));
        crate::events::dispatch(vm, w, e, Value::Object(o))?;
        fired = true;
    }
    Ok(fired)
}
