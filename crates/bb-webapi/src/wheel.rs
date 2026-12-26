//! The wheel (UI Events §3.4 "Wheel Events"): the `wheel` event at what is under the pointer,
//! which can keep the browser from scrolling. Objects with `mousewheel` listeners only, as older
//! pages have, hear it by that name (w3c/uievents#331), with the `wheelDelta` they read.
//!
//! The embedder scrolls: it asks [`bb_dom::Document::wheel_target`] where the wheel goes, tells the page
//! with [`Window::wheel`](crate::Window::wheel), and moves what is there unless the page canceled
//! that. `drive` does the same for the WPT runner, whose browser this crate is.

use std::rc::Rc;

use bb_dom::NodeId;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::events::{set_field, trusted_event};
use crate::host::{dict_get, wrap, Host, NodeRef};

/// One turn of the wheel, or a move of two fingers on a touchpad.
#[derive(Debug, Clone, Copy, Default)]
pub struct Wheel {
    /// Where the pointer is in the viewport.
    pub at: (f64, f64),
    /// How far to scroll to the right and down, in CSS px.
    pub delta: (f64, f64),
    /// When, in ms (of any clock that only goes forward).
    pub time: f64,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

/// `wheelDelta` per CSS px: a notch is 48 px (what the shell scrolls) and always was 120.
const LEGACY: f64 = 120.0 / 48.0;

/// The types that the wheel's events are listened to by.
pub(crate) fn is_wheel(ty: &str) -> bool {
    matches!(ty, "wheel" | "mousewheel")
}

/// `wheelDeltaX`, `wheelDeltaY` or `wheelDelta` for deltas (x, y): up and left are positive.
pub(crate) fn legacy_delta(name: &str, x: f64, y: f64) -> f64 {
    let d = match name {
        "wheelDeltaX" => x,
        "wheelDeltaY" => y,
        _ if y != 0.0 => y,
        _ => x,
    };
    if d == 0.0 {
        0.0
    } else {
        -(d * LEGACY).round()
    }
}

/// Dispatch the `wheel` event for `w` at element `target` of window `h`'s document. Returns
/// whether the page leaves the scrolling to the browser.
pub fn fire(vm: &mut Vm, h: &Host, target: NodeId, w: &Wheel) -> JsResult<bool> {
    // (Whether it is cancelable depends on who listens: see `events::dispatch`.)
    let e = trusted_event(vm, h, C::WheelEvent, "wheel", true, true);
    let fields = [
        ("clientX", w.at.0),
        ("clientY", w.at.1),
        ("screenX", w.at.0.round()),
        ("screenY", w.at.1.round()),
        ("deltaX", w.delta.0),
        ("deltaY", w.delta.1),
    ];
    for (name, v) in fields {
        set_field(vm, e, name, Value::Number(v));
    }
    let keys = [("shiftKey", w.shift), ("ctrlKey", w.ctrl), ("altKey", w.alt), ("metaKey", w.meta)];
    for (name, v) in keys {
        set_field(vm, e, name, Value::Bool(v));
    }
    let t = wrap(vm, h, NodeRef { doc: h.main(), id: target })?;
    crate::events::dispatch(vm, h, e, t)
}

/// The WPT runner's wheel (WebDriver §17.4.4 "dispatch a scroll action") in window `h`: events and
/// scrolling as in the browser. Returns how far is left for what is around the window's frame.
fn drive(vm: &mut Vm, h: &Rc<Host>, w: &Wheel) -> JsResult<(f64, f64)> {
    let e = &h.embedder;
    let scroll = crate::scroll::position(h);
    let target = {
        let docs = h.docs.borrow();
        let d = &docs[h.main() as usize];
        let hit = e.element_at(d, (w.at.0 + scroll.0, w.at.1 + scroll.1), scroll);
        let target = d.wheel_target(hit, |d, n| e.box_info(d, n).is_some(), w.at, w.time);
        target.or_else(|| d.document_element())
    };
    let Some(target) = target else { return Ok(w.delta) };
    let mut left = w.delta;
    if let Some(child) = crate::frames::child_of(h, target) {
        let at = NodeRef { doc: h.main(), id: target };
        let Some(b) = crate::css::box_info_of(vm, h, at)? else { return Ok(left) };
        let corner = (b.border[0] + b.client[0] - scroll.0, b.border[1] + b.client[1] - scroll.1);
        let inner = Wheel { at: (w.at.0 - corner.0, w.at.1 - corner.1), ..*w };
        let realm = child.frames.borrow().realm;
        left = vm.try_in_realm(realm, |vm| drive(vm, &child, &inner)).unwrap_or(Ok(left))?;
    } else if !fire(vm, h, target, w)? {
        return Ok((0.0, 0.0));
    }
    Ok(crate::scroll::scroll_from(h, target, left))
}

/// `__bbTestDriver(window, "wheel", init)`: turn the wheel at a place in the window's viewport.
/// `init.first` tells that it is the first turn of a sequence of actions.
pub(crate) fn driver(vm: &mut Vm, h: &Rc<Host>, init: &Value) -> JsResult<Value> {
    let mut number = |name: &'static str| -> JsResult<f64> {
        let v = dict_get(vm, init, name)?;
        vm.to_number(&v)
    };
    let at = (number("clientX")?, number("clientY")?);
    let delta = (number("deltaX")?, number("deltaY")?);
    let mut flag = |name: &'static str| -> JsResult<bool> {
        let v = dict_get(vm, init, name)?;
        Ok(vm.to_boolean(&v))
    };
    if flag("first")? {
        for w in crate::frames::family(h) {
            w.docs.borrow()[w.main() as usize].wheel_stopped();
        }
    }
    let (shift, ctrl, alt, meta) = (flag("shiftKey")?, flag("ctrlKey")?, flag("altKey")?, flag("metaKey")?);
    drive(vm, h, &Wheel { at, delta, time: h.embedder.now_ms(), shift, ctrl, alt, meta })?;
    Ok(Value::Undefined)
}

/// Who listens to the wheel in a window (whether at an element of it or at the window itself).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Hears {
    #[default]
    Nobody,
    /// Only passive listeners: they can't keep the browser from scrolling.
    Passively,
    /// A listener that may cancel the event.
    MayCancel,
}

/// Remember a new listener for events of type `ty`. (That one was there is all that's kept: when
/// it is removed, the wheel only takes the longer way through the page.)
pub(crate) fn listened(h: &Host, ty: &str, passive: bool) {
    if is_wheel(ty) {
        let new = if passive { Hears::Passively } else { Hears::MayCancel };
        h.hears_wheel.set(h.hears_wheel.get().max(new));
    }
}

/// Who listens to the wheel in window `h` and the windows of its frames.
pub fn heard(h: &Host) -> Hears {
    crate::frames::family(h).iter().map(|w| w.hears_wheel.get()).max().unwrap_or_default()
}

impl crate::Window {
    /// Tell the page of the wheel over element `target` of the window's document, in a task.
    /// Returns whether it leaves the scrolling to the browser.
    pub fn wheel(&mut self, target: NodeId, w: &Wheel) -> bool {
        let h = self.host.clone();
        self.begin_task();
        let r = fire(&mut self.vm, &h, target, w);
        let proceed = *r.as_ref().unwrap_or(&true);
        self.end_task(r.map(|_| ()));
        proceed
    }
}
