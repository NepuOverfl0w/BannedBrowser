//! Events (DOM §2): Event and its subclasses, EventTarget, dispatch, and event handlers
//! (HTML §8.1.8). An Event's state lives in its slots (traced, freed with the object):
//! 0 type, 1 flags, 2 target, 3 currentTarget, 4 eventPhase, 5 timeStamp, 6 the subclass
//! fields (an object), 7 the event path while dispatching.

use std::cell::Cell;
use std::rc::Rc;

use bb_js::vm::heap::{NativeCall, ObjRef, Prop, Slot};
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};

use crate::class::{self, C};
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, attr_with, callee_slots, constant, op};

type R = JsResult<Value>;

const BUBBLES: u32 = 1;
const CANCELABLE: u32 = 2;
const COMPOSED: u32 = 4;
const STOP: u32 = 8;
const STOP_IMMEDIATE: u32 = 16;
const CANCELED: u32 = 32;
const INITIALIZED: u32 = 64;
const DISPATCH: u32 = 128;
const TRUSTED: u32 = 256;
const IN_PASSIVE: u32 = 512;
/// DOM §2.10 "legacy target override flag", for one dispatch.
const TARGET_OVERRIDE: u32 = 1024;

const S_TYPE: usize = 0;
const S_FLAGS: usize = 1;
const S_TARGET: usize = 2;
const S_CURRENT: usize = 3;
const S_PHASE: usize = 4;
const S_TIME: usize = 5;
const S_EXTRA: usize = 6;
const S_PATH: usize = 7;

fn event_obj(vm: &mut Vm, v: &Value) -> JsResult<ObjRef> {
    match (v, vm.host_data(v)) {
        (Value::Object(o), Some((c, _))) if class::implements(c, C::Event) => Ok(*o),
        _ => vm.type_error("Illegal invocation: not an Event"),
    }
}

fn slot(vm: &Vm, o: ObjRef, i: usize) -> Value {
    vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or_default()
}

fn set_slot(vm: &mut Vm, o: ObjRef, i: usize, v: Value) {
    if let Some(h) = vm.host_obj_mut(o) {
        if h.slots.len() <= i {
            h.slots.resize(i + 1, Value::Undefined);
        }
        h.slots[i] = v;
    }
}

fn flags(vm: &Vm, o: ObjRef) -> u32 {
    match slot(vm, o, S_FLAGS) {
        Value::Number(n) => n as u32,
        _ => 0,
    }
}

fn set_flags(vm: &mut Vm, o: ObjRef, f: u32) {
    set_slot(vm, o, S_FLAGS, Value::Number(f as f64));
}

fn flag_on(vm: &mut Vm, o: ObjRef, f: u32, on: bool) {
    let cur = flags(vm, o);
    set_flags(vm, o, if on { cur | f } else { cur & !f });
}

/// A new event of interface `class`.
pub fn new_event(vm: &mut Vm, h: &Host, class: C, proto: Option<ObjRef>, ty: &str, f: u32) -> ObjRef {
    let proto = proto.unwrap_or_else(|| h.proto(class));
    let o = vm.new_host_object(Some(proto), class as u32, 0, false);
    let extra = vm.new_object_with_proto(None);
    // DOM §2.2 timeStamp: the current high resolution time, coarsened as performance.now()
    // is (High Resolution Time §7.1).
    let now = crate::perf::coarsen(h.now());
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![
            js(ty),
            Value::Number(f as f64),
            Value::Null,
            Value::Null,
            Value::Number(0.0),
            Value::Number(now),
            Value::Object(extra),
            Value::Undefined,
        ];
    }
    // [LegacyUnforgeable] isTrusted: an own accessor on every event (WebIDL §3.7.7).
    if let Some(g) = h.misc.borrow().get("isTrusted").copied() {
        vm.heap.obj_mut(o).props.insert(
            PropKey::lit("isTrusted"),
            Prop {
                slot: Slot::Accessor(Some(g), None),
                writable: false,
                enumerable: true,
                configurable: false,
            },
        );
    }
    o
}

/// Set a subclass field of an event.
/// Whether event `o` is being dispatched (its dispatch flag).
pub fn is_dispatching(vm: &Vm, o: ObjRef) -> bool {
    flags(vm, o) & DISPATCH != 0
}

/// Whether event `o`'s canceled flag is set.
pub fn is_canceled(vm: &Vm, o: ObjRef) -> bool {
    flags(vm, o) & CANCELED != 0
}

/// Set event `o`'s stop propagation and stop immediate propagation flags.
pub fn stop_immediate_propagation(vm: &mut Vm, o: ObjRef) {
    flag_on(vm, o, STOP | STOP_IMMEDIATE, true);
}

/// Whether event `o` is trusted (its isTrusted).
pub fn is_trusted(vm: &Vm, o: ObjRef) -> bool {
    flags(vm, o) & TRUSTED != 0
}

/// Event `o`'s timeStamp.
pub fn time_stamp(vm: &Vm, o: ObjRef) -> f64 {
    match slot(vm, o, S_TIME) {
        Value::Number(n) => n,
        _ => 0.0,
    }
}

/// Whether event `o` is cancelable.
pub fn is_cancelable(vm: &Vm, o: ObjRef) -> bool {
    flags(vm, o) & CANCELABLE != 0
}

pub fn set_field(vm: &mut Vm, o: ObjRef, name: &str, v: Value) {
    if let Value::Object(x) = slot(vm, o, S_EXTRA) {
        vm.heap.obj_mut(x).props.insert(PropKey::named(name), Prop::data(v, true, true, true));
    }
}

pub fn get_field(vm: &Vm, o: ObjRef, name: &str) -> Option<Value> {
    match slot(vm, o, S_EXTRA) {
        Value::Object(x) => vm.heap.obj(x).props.get(&PropKey::named(name)).and_then(|p| match &p.slot {
            Slot::Data(v) => Some(v.clone()),
            _ => None,
        }),
        _ => None,
    }
}

/// The PointerEvent fields that are lists of other such events (absent if there are none).
pub(crate) const COALESCED: &str = "coalescedEvents";
const PREDICTED: &str = "predictedEvents";

/// Members of init dictionaries that aren't attributes of the events.
const HIDDEN: [&str; 4] = [COALESCED, PREDICTED, "modifierAltGraph", "modifierCapsLock"];

/// Whether the coordinates of an event can have fractions (CSSOM View §10): only pointer events,
/// but not those that were mouse events once.
pub(crate) fn has_fractions(class: C, ty: &str) -> bool {
    class == C::PointerEvent && !matches!(ty, "click" | "auxclick" | "contextmenu")
}

/// Pointer Events §4.1.4 "converting between tiltX / tiltY and altitudeAngle / azimuthAngle": what
/// a new event's init dictionary has one pair of (at least a part) tells the other.
fn convert_tilt(given: &[&str], fields: &mut [(&'static str, Value)]) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let number = |fields: &[(&'static str, Value)], name: &str| match fields.iter().find(|f| f.0 == name) {
        Some((_, Value::Number(n))) => *n,
        _ => 0.0,
    };
    let any = |a: &str, b: &str| given.contains(&a) || given.contains(&b);
    let (a, b) = match (any("tiltX", "tiltY"), any("altitudeAngle", "azimuthAngle")) {
        (true, false) => {
            let (x, y) = (number(fields, "tiltX"), number(fields, "tiltY"));
            let flat = |v: f64| v.abs() == 90.0;
            let azimuth = if (x, y) == (0.0, 0.0) || (flat(x) && flat(y)) {
                0.0 // (The pen stands upright, or that is undefined.)
            } else if y == 0.0 || flat(x) {
                if x > 0.0 {
                    0.0
                } else {
                    PI
                }
            } else if x == 0.0 || flat(y) {
                if y > 0.0 {
                    FRAC_PI_2
                } else {
                    3.0 * FRAC_PI_2
                }
            } else {
                let a = y.to_radians().tan().atan2(x.to_radians().tan());
                if a < 0.0 {
                    a + 2.0 * PI
                } else {
                    a
                }
            };
            let altitude = if flat(x) || flat(y) {
                0.0
            } else if x == 0.0 {
                FRAC_PI_2 - y.to_radians().abs()
            } else if y == 0.0 {
                FRAC_PI_2 - x.to_radians().abs()
            } else {
                (1.0 / (x.to_radians().tan().powi(2) + y.to_radians().tan().powi(2)).sqrt()).atan()
            };
            (("azimuthAngle", azimuth), ("altitudeAngle", altitude))
        }
        (false, true) => {
            let (azimuth, altitude) = (number(fields, "azimuthAngle"), number(fields, "altitudeAngle"));
            let (cos, sin) = (azimuth.cos(), azimuth.sin());
            // (Along an axis, the other tilt is 0 however the sine is rounded.)
            let axis = |v: f64| if v.abs() < 1e-9 { 0.0 } else { v };
            let (x, y) = (axis(cos), axis(sin));
            let tilt = |v: f64| match (v == 0.0, altitude == 0.0) {
                (true, _) => 0.0,
                (_, true) => v.signum() * 90.0,
                _ => (v / altitude.tan()).atan().to_degrees().round() + 0.0,
            };
            (("tiltX", tilt(x)), ("tiltY", tilt(y)))
        }
        _ => return,
    };
    for (name, v) in [a, b] {
        if let Some(f) = fields.iter_mut().find(|f| f.0 == name) {
            f.1 = Value::Number(v);
        }
    }
}

/// The fields each interface's init dictionary adds, with their kinds (b = boolean, l =
/// long, s = DOMString, a = any, n = Node/Window/EventTarget or null), in the order WebIDL
/// reads them (inherited dictionaries first, then lexicographic).
fn init_fields(c: C) -> Vec<(&'static str, char, Value)> {
    let ui = vec![("detail", 'l', Value::Number(0.0)), ("view", 'n', Value::Null)];
    let modifiers = vec![
        ("altKey", 'b', Value::Bool(false)),
        ("ctrlKey", 'b', Value::Bool(false)),
        ("metaKey", 'b', Value::Bool(false)),
        ("modifierAltGraph", 'b', Value::Bool(false)),
        ("modifierCapsLock", 'b', Value::Bool(false)),
        ("shiftKey", 'b', Value::Bool(false)),
    ];
    match c {
        C::CustomEvent => vec![("detail", 'a', Value::Null)],
        C::UIEvent => ui,
        C::FocusEvent => [ui, vec![("relatedTarget", 'n', Value::Null)]].concat(),
        C::MouseEvent => [
            ui,
            modifiers,
            vec![
                ("button", 'l', Value::Number(0.0)),
                ("buttons", 'l', Value::Number(0.0)),
                ("clientX", 'D', Value::Number(0.0)),
                ("clientY", 'D', Value::Number(0.0)),
                // Pointer Lock §7.
                ("movementX", 'D', Value::Number(0.0)),
                ("movementY", 'D', Value::Number(0.0)),
                ("relatedTarget", 'n', Value::Null),
                ("screenX", 'D', Value::Number(0.0)),
                ("screenY", 'D', Value::Number(0.0)),
            ],
        ]
        .concat(),
        // UI Events §6.2.1 WheelEventInit.
        C::WheelEvent => [
            init_fields(C::MouseEvent),
            vec![
                ("deltaX", 'D', Value::Number(0.0)),
                ("deltaY", 'D', Value::Number(0.0)),
                ("deltaZ", 'D', Value::Number(0.0)),
                ("deltaMode", 'u', Value::Number(0.0)),
            ],
        ]
        .concat(),
        // Pointer Events §4.1.2 PointerEventInit.
        C::PointerEvent => [
            init_fields(C::MouseEvent),
            vec![
                ("pointerId", 'l', Value::Number(0.0)),
                ("width", 'd', Value::Number(1.0)),
                ("height", 'd', Value::Number(1.0)),
                ("pressure", 'f', Value::Number(0.0)),
                ("tangentialPressure", 'f', Value::Number(0.0)),
                ("tiltX", 'l', Value::Number(0.0)),
                ("tiltY", 'l', Value::Number(0.0)),
                ("twist", 'l', Value::Number(0.0)),
                ("persistentDeviceId", 'l', Value::Number(0.0)),
                ("altitudeAngle", 'd', Value::Number(std::f64::consts::FRAC_PI_2)),
                ("azimuthAngle", 'd', Value::Number(0.0)),
                ("pointerType", 's', js("")),
                ("isPrimary", 'b', Value::Bool(false)),
                (COALESCED, 'C', Value::Undefined),
                (PREDICTED, 'C', Value::Undefined),
            ],
        ]
        .concat(),
        // UI Events §5.5.1 InputEventInit.
        C::InputEvent => [
            ui,
            vec![
                ("data", 'S', Value::Null),
                ("isComposing", 'b', Value::Bool(false)),
                ("inputType", 's', js("")),
                ("dataTransfer", 'n', Value::Null),
            ],
        ]
        .concat(),
        C::KeyboardEvent => [
            ui,
            modifiers,
            vec![
                ("charCode", 'l', Value::Number(0.0)),
                ("code", 's', js("")),
                ("isComposing", 'b', Value::Bool(false)),
                ("key", 's', js("")),
                ("keyCode", 'l', Value::Number(0.0)),
                ("location", 'l', Value::Number(0.0)),
                ("repeat", 'b', Value::Bool(false)),
            ],
        ]
        .concat(),
        C::ProgressEvent => vec![
            ("lengthComputable", 'b', Value::Bool(false)),
            ("loaded", 'd', Value::Number(0.0)),
            ("total", 'd', Value::Number(0.0)),
        ],
        C::FormDataEvent => vec![("formData", 'F', Value::Undefined)],
        C::SubmitEvent => vec![("submitter", 'n', Value::Null)],
        C::PageTransitionEvent => vec![("persisted", 'b', Value::Bool(false))],
        // CSS Font Loading §3.1 FontFaceSetLoadEventInit.
        C::FontFaceSetLoadEvent => vec![("fontfaces", 'W', Value::Undefined)],
        // UI Events §5.7.1 CompositionEventInit; §A.2.2 TextEvent (legacy, same data).
        C::CompositionEvent | C::TextEvent => [ui, vec![("data", 's', js(""))]].concat(),
        // HTML §6.11.5 DragEventInit.
        C::DragEvent => [init_fields(C::MouseEvent), vec![("dataTransfer", 'n', Value::Null)]].concat(),
        // HTML §12.2.1 StorageEventInit.
        C::StorageEvent => vec![
            ("key", 'S', Value::Null),
            ("newValue", 'S', Value::Null),
            ("oldValue", 'S', Value::Null),
            ("storageArea", 'n', Value::Null),
            ("url", 's', js("")),
        ],
        // Device Orientation §4.1 DeviceOrientationEventInit (N: double?, null by default).
        C::DeviceOrientationEvent => vec![
            ("absolute", 'b', Value::Bool(false)),
            ("alpha", 'N', Value::Null),
            ("beta", 'N', Value::Null),
            ("gamma", 'N', Value::Null),
        ],
        // Device Orientation §4.2 DeviceMotionEventInit: A and T are the acceleration and
        // rotation rate dictionaries, which become DeviceMotionEventAcceleration and
        // DeviceMotionEventRotationRate objects (null when absent).
        C::DeviceMotionEvent => vec![
            ("acceleration", 'A', Value::Null),
            ("accelerationIncludingGravity", 'A', Value::Null),
            ("interval", 'd', Value::Number(0.0)),
            ("rotationRate", 'T', Value::Null),
        ],
        // HTML §7.4.6.5 PopStateEventInit and §7.4.6.6 HashChangeEventInit.
        C::PopStateEvent => {
            vec![("state", 'a', Value::Null), ("hasUAVisualTransition", 'b', Value::Bool(false))]
        }
        C::HashChangeEvent => vec![("oldURL", 's', js("")), ("newURL", 's', js(""))],
        // HTML §4.8.11.12.3 TrackEventInit.
        C::TrackEvent => vec![("track", 'n', Value::Null)],
        // CSS Animations §4.1.1 AnimationEventInit.
        C::AnimationEvent => vec![
            ("animation", 'n', Value::Null),
            ("animationName", 's', js("")),
            ("elapsedTime", 'D', Value::Number(0.0)),
            ("pseudoElement", 's', js("")),
        ],
        // Web Animations §6.9 AnimationPlaybackEventInit.
        C::AnimationPlaybackEvent => {
            vec![("currentTime", 'N', Value::Null), ("timelineTime", 'N', Value::Null)]
        }
        // CSSOM View §4.2 MediaQueryListEventInit.
        C::MediaQueryListEvent => vec![("media", 's', js("")), ("matches", 'b', Value::Bool(false))],
        // CSS Transitions §6.1.1 TransitionEventInit.
        C::TransitionEvent => vec![
            ("animation", 'n', Value::Null),
            ("propertyName", 's', js("")),
            ("elapsedTime", 'D', Value::Number(0.0)),
            ("pseudoElement", 's', js("")),
        ],
        // HTML §7.2.6.10.1 NavigateEventInit.
        C::NavigateEvent => vec![
            ("canIntercept", 'b', Value::Bool(false)),
            ("destination", 'I', Value::Undefined),
            ("downloadRequest", 'S', Value::Null),
            ("formData", 'i', Value::Null),
            ("hasUAVisualTransition", 'b', Value::Bool(false)),
            ("hashChange", 'b', Value::Bool(false)),
            ("info", 'a', Value::Undefined),
            ("navigationType", 'y', js("push")),
            ("signal", 'I', Value::Undefined),
            ("sourceElement", 'E', Value::Null),
            ("userInitiated", 'b', Value::Bool(false)),
        ],
        // HTML §7.2.7.1 NavigationCurrentEntryChangeEventInit.
        C::NavigationCurrentEntryChangeEvent => {
            vec![("from", 'I', Value::Undefined), ("navigationType", 'Y', Value::Null)]
        }
        C::ToggleEvent => {
            vec![("newState", 's', js("")), ("oldState", 's', js("")), ("source", 'E', Value::Null)]
        }
        // HTML §4.10.6 CommandEventInit.
        C::CommandEvent => vec![("source", 'E', Value::Null), ("command", 's', js(""))],
        // Service Workers §4.5 FetchEventInit (`request` is required: 'R').
        C::FetchEvent => vec![
            ("request", 'R', Value::Undefined),
            ("preloadResponse", 'a', Value::Undefined),
            ("clientId", 's', js("")),
            ("resultingClientId", 's', js("")),
            ("replacesClientId", 's', js("")),
            ("handled", 'a', Value::Undefined),
        ],
        C::MessageEvent | C::ExtendableMessageEvent => vec![
            ("data", 'a', Value::Null),
            ("lastEventId", 's', js("")),
            ("origin", 's', js("")),
            ("ports", 'P', Value::Undefined),
            ("source", 'a', Value::Null),
        ],
        C::PromiseRejectionEvent => {
            vec![("promise", 'O', Value::Undefined), ("reason", 'a', Value::Undefined)]
        }
        // CSP3 §5.1 SecurityPolicyViolationEventInit (V: its disposition).
        C::SecurityPolicyViolationEvent => vec![
            ("blockedURI", 'v', js("")),
            ("columnNumber", 'u', Value::Number(0.0)),
            ("disposition", 'V', js("enforce")),
            ("documentURI", 'v', js("")),
            ("effectiveDirective", 's', js("")),
            ("lineNumber", 'u', Value::Number(0.0)),
            ("originalPolicy", 's', js("")),
            ("referrer", 'v', js("")),
            ("sample", 's', js("")),
            ("sourceFile", 'v', js("")),
            ("statusCode", 'h', Value::Number(0.0)),
            ("violatedDirective", 's', js("")),
        ],
        // WebSockets §"The CloseEvent interface": CloseEventInit.
        C::CloseEvent => {
            vec![
                ("wasClean", 'b', Value::Bool(false)),
                ("code", 'h', Value::Number(0.0)),
                ("reason", 'v', js("")),
            ]
        }
        // IndexedDB §4.3 IDBVersionChangeEventInit (q: unsigned long long, Q: nullable).
        C::IDBVersionChangeEvent => {
            vec![("oldVersion", 'q', Value::Number(0.0)), ("newVersion", 'Q', Value::Null)]
        }
        C::ErrorEvent => vec![
            ("colno", 'l', Value::Number(0.0)),
            ("error", 'a', Value::Undefined),
            ("filename", 's', js("")),
            ("lineno", 'l', Value::Number(0.0)),
            ("message", 's', js("")),
        ],
        _ => Vec::new(),
    }
}

/// Event and subclass constructors (DOM §2.5 "inner event creation steps").
/// A WebIDL `double?` dictionary member: null (or undefined) stays null; anything else must
/// be a finite number.
fn nullable_double(vm: &mut Vm, v: &Value, name: &str) -> R {
    if v.is_nullish() {
        return Ok(Value::Null);
    }
    let n = vm.to_number(v)?;
    if !n.is_finite() {
        return vm.type_error(&format!("{name} must be a finite number"));
    }
    Ok(Value::Number(n))
}

/// DeviceMotionEventAcceleration (x, y, z) and DeviceMotionEventRotationRate (alpha, beta,
/// gamma), Device Orientation §4.2: read-only values a DeviceMotionEvent made from its init
/// dictionary, in the object's slots.
pub fn setup_device_motion_values(vm: &mut Vm, proto: ObjRef, c: C) {
    let names =
        if c == C::DeviceMotionEventAcceleration { ["x", "y", "z"] } else { ["alpha", "beta", "gamma"] };
    for (i, n) in names.iter().enumerate() {
        attr_with(
            vm,
            proto,
            n,
            |vm, c| {
                let s = callee_slots(vm, c.callee);
                let (class, i) = match (s.first(), s.get(1)) {
                    (Some(Value::Number(k)), Some(Value::Number(i))) => (*k as u32, *i as usize),
                    _ => return Ok(Value::Undefined),
                };
                let class = crate::class::from_u32(class).unwrap_or(C::DeviceMotionEventAcceleration);
                this_of(vm, &c.this, class)?;
                let Value::Object(o) = c.this else { return Ok(Value::Null) };
                Ok(slot(vm, o, i))
            },
            None,
            vec![Value::Number(c as u32 as f64), Value::Number(i as f64)],
        );
    }
}

pub fn event_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Failed to construct: use 'new'") };
    if c.args.is_empty() {
        return vm.type_error("Failed to construct: 1 argument required");
    }
    let h = host(vm)?;
    let class = class::ALL.iter().copied().find(|&k| h.ctor(k) == c.callee).unwrap_or(C::Event);
    let ty = rstr(vm, &c.arg(0))?;
    let dict = c.arg(1);
    let mut f = INITIALIZED;
    for (name, bit) in [("bubbles", BUBBLES), ("cancelable", CANCELABLE), ("composed", COMPOSED)] {
        let v = dict_get(vm, &dict, name)?;
        if vm.to_boolean(&v) {
            f |= bit;
        }
    }
    let mut fields = Vec::new();
    let mut given = Vec::new();
    for (name, kind, def) in init_fields(class) {
        let v = dict_get(vm, &dict, name)?;
        if !v.is_undefined() {
            given.push(name);
        }
        let v = match (kind, &v) {
            // sequence<MessagePort> as a FrozenArray.
            ('P', _) if v.is_undefined() => crate::worker::frozen_ports(vm, Vec::new()),
            ('P', _) => crate::worker::ports_arg(vm, &v)?,
            // sequence<FontFace> as a FrozenArray.
            ('W', _) => crate::fonts::faces_init(vm, &v)?,
            ('R', _) => {
                if !vm.host_data(&v).is_some_and(|(k, _)| k == C::Request as u32) {
                    return vm.type_error("FetchEvent needs a Request request");
                }
                v
            }
            // A required `object` member.
            ('O', Value::Object(_)) => v,
            ('O', _) => return vm.type_error(&format!("{name} must be an object")),
            ('F', _) => {
                if !vm.host_data(&v).is_some_and(|(k, _)| k == C::FormData as u32) {
                    return vm.type_error("FormDataEvent needs a FormData formData");
                }
                v
            }
            // A member of an interface type: required (I), or nullable (i).
            ('i', Value::Undefined | Value::Null) => Value::Null,
            ('I' | 'i', _) => {
                let interface = match name {
                    "destination" => C::NavigationDestination,
                    "signal" => C::AbortSignal,
                    "from" => C::NavigationHistoryEntry,
                    _ => C::FormData,
                };
                if !vm.host_data(&v).is_some_and(|(k, _)| class::implements(k, interface)) {
                    return vm.type_error(&format!("{name} must be a {}", class::name(interface)));
                }
                v
            }
            (_, Value::Undefined) => def,
            // HTML §7.2.6 NavigationType (Y: nullable).
            ('Y', Value::Null) => Value::Null,
            ('y' | 'Y', _) => {
                let kind = rstr(vm, &v)?;
                if !matches!(kind.as_str(), "push" | "replace" | "reload" | "traverse") {
                    return vm.type_error(&format!("'{kind}' is not a NavigationType"));
                }
                js(&kind)
            }
            ('V', _) => {
                let kind = rstr(vm, &v)?;
                if !matches!(kind.as_str(), "enforce" | "report") {
                    return vm.type_error(&format!("'{kind}' is not a violation's disposition"));
                }
                js(&kind)
            }
            ('b', _) => Value::Bool(vm.to_boolean(&v)),
            ('l', _) => Value::Number(vm.to_int32(&v)? as f64),
            // WebIDL unsigned short: ToUint16.
            ('h', _) => {
                let n = vm.to_number(&v)?;
                let n = if n.is_finite() { n.trunc().rem_euclid(65536.0) } else { 0.0 };
                Value::Number(n)
            }
            ('d', _) => Value::Number(vm.to_number(&v)?),
            // WebIDL double (restricted): a finite number.
            ('D', _) => {
                let n = vm.to_number(&v)?;
                if !n.is_finite() {
                    return vm.type_error(&format!("{name} must be a finite number"));
                }
                Value::Number(n)
            }
            // WebIDL unsigned long: ToUint32.
            ('u', _) => Value::Number(vm.to_uint32(&v)? as f64),
            // WebIDL unsigned long long (§3.2.4.10): ToNumber, truncate, modulo 2^64. Values
            // past 2^53 lose precision as doubles anyway.
            ('Q', Value::Null) => Value::Null,
            ('q', _) | ('Q', _) => {
                let n = vm.to_number(&v)?;
                let n = if n.is_finite() { n.trunc().rem_euclid(18446744073709551616.0) } else { 0.0 };
                Value::Number(n)
            }
            // sequence<PointerEvent>.
            ('C', _) => {
                let list = crate::host::sequence(vm, &v)?;
                if list
                    .iter()
                    .any(|e| !vm.host_data(e).is_some_and(|(k, _)| class::implements(k, C::PointerEvent)))
                {
                    return vm.type_error(&format!("{name} must be a list of PointerEvents"));
                }
                Value::Object(vm.new_array(list))
            }
            // WebIDL float: a finite number, rounded to single precision.
            ('f', _) => {
                let n = vm.to_number(&v)?;
                if !n.is_finite() {
                    return vm.type_error(&format!("{name} must be a finite number"));
                }
                Value::Number(n as f32 as f64)
            }
            ('N', _) => nullable_double(vm, &v, name)?,
            ('A', _) | ('T', _) => {
                let (class, names) = if kind == 'A' {
                    (C::DeviceMotionEventAcceleration, ["x", "y", "z"])
                } else {
                    (C::DeviceMotionEventRotationRate, ["alpha", "beta", "gamma"])
                };
                if !matches!(v, Value::Object(_) | Value::Null) {
                    return vm.type_error(&format!("{name} must be a dictionary"));
                }
                let mut values = Vec::with_capacity(3);
                for n in names {
                    let x = dict_get(vm, &v, n)?;
                    values.push(nullable_double(vm, &x, n)?);
                }
                let o = vm.new_host_object(Some(h.proto(class)), class as u32, 0, false);
                if let Some(ho) = vm.host_obj_mut(o) {
                    ho.slots = values;
                }
                Value::Object(o)
            }
            // DOMString?: null stays null.
            ('S', Value::Null) => Value::Null,
            ('S', _) => js(&rstr(vm, &v)?),
            ('s', _) => js(&rstr(vm, &v)?),
            // USVString: lone surrogates become U+FFFD.
            ('v', _) => js(&rstr(vm, &v)?),
            ('n' | 'E', Value::Null) => Value::Null,
            // Element?
            ('E', _) => {
                if !matches!(vm.host_data(&v), Some((c, _)) if class::implements(c, C::Element)) {
                    return vm.type_error(&format!("{name} is not an Element"));
                }
                v
            }
            ('n', _) => {
                if vm.host_data(&v).is_none()
                    && vm.window_proxy_id(&v).is_none()
                    && !matches!(&v, Value::Object(o) if Some(*o) == h.window.get())
                {
                    return vm.type_error(&format!("{name} is not of the expected type"));
                }
                v
            }
            _ => v,
        };
        // Coordinates are whole numbers, if they can't have fractions.
        let v = match v {
            Value::Number(n)
                if matches!(name, "clientX" | "clientY" | "screenX" | "screenY")
                    && !has_fractions(class, &ty) =>
            {
                Value::Number(n.floor())
            }
            v => v,
        };
        fields.push((name, v));
    }
    if class == C::PointerEvent {
        convert_tilt(&given, &mut fields);
    }
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => Some(p),
        _ => None,
    };
    let o = new_event(vm, &h, class, proto, &ty, f);
    for (name, v) in fields {
        set_field(vm, o, name, v);
    }
    Ok(Value::Object(o))
}

pub fn custom_event_ctor(vm: &mut Vm, c: NativeCall) -> R {
    event_ctor(vm, c)
}

/// document.createEvent (DOM §4.5).
pub fn create_event(vm: &mut Vm, c: NativeCall) -> R {
    let name = rstr(vm, &c.arg(0))?.to_ascii_lowercase();
    this_of(vm, &c.this, C::Document)?;
    let class = match name.as_str() {
        "event" | "events" | "htmlevents" | "svgevents" => C::Event,
        "customevent" => C::CustomEvent,
        "uievent" | "uievents" => C::UIEvent,
        "mouseevent" | "mouseevents" => C::MouseEvent,
        "keyboardevent" => C::KeyboardEvent,
        "focusevent" => C::FocusEvent,
        "compositionevent" => C::CompositionEvent,
        "textevent" => C::TextEvent,
        "dragevent" => C::DragEvent,
        "storageevent" => C::StorageEvent,
        "deviceorientationevent" => C::DeviceOrientationEvent,
        "devicemotionevent" => C::DeviceMotionEvent,
        "beforeunloadevent" => C::BeforeUnloadEvent,
        "messageevent" => C::MessageEvent,
        "hashchangeevent" => C::HashChangeEvent,
        _ => return throw(vm, "NotSupportedError", &format!("unknown event interface '{name}'")),
    };
    let h = host(vm)?;
    let o = new_event(vm, &h, class, None, "", 0);
    for (n, _, d) in init_fields(class) {
        set_field(vm, o, n, d);
    }
    Ok(Value::Object(o))
}

pub fn setup_event(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for (n, v) in [("NONE", 0), ("CAPTURING_PHASE", 1), ("AT_TARGET", 2), ("BUBBLING_PHASE", 3)] {
        constant(vm, ctor, n, Value::Number(v as f64));
        constant(vm, proto, n, Value::Number(v as f64));
    }
    if let Ok(h) = host(vm) {
        let g = realm::native(vm, "get isTrusted", 0, |vm, c| {
            let o = event_obj(vm, &c.this)?;
            Ok(Value::Bool(flags(vm, o) & TRUSTED != 0))
        });
        h.misc.borrow_mut().insert("isTrusted", g);
    }
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            Ok(slot(vm, o, S_TYPE))
        },
        None,
    );
    attr(
        vm,
        proto,
        "target",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            let t = slot(vm, o, S_TARGET);
            Ok(crate::frames::expose(vm, t))
        },
        None,
    );
    attr(
        vm,
        proto,
        "srcElement",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            let t = slot(vm, o, S_TARGET);
            Ok(crate::frames::expose(vm, t))
        },
        None,
    );
    attr(
        vm,
        proto,
        "currentTarget",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            let t = slot(vm, o, S_CURRENT);
            Ok(crate::frames::expose(vm, t))
        },
        None,
    );
    attr(
        vm,
        proto,
        "eventPhase",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            Ok(slot(vm, o, S_PHASE))
        },
        None,
    );
    attr(
        vm,
        proto,
        "timeStamp",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            Ok(slot(vm, o, S_TIME))
        },
        None,
    );
    for (name, bit) in [
        ("bubbles", BUBBLES),
        ("cancelable", CANCELABLE),
        ("composed", COMPOSED),
        ("defaultPrevented", CANCELED),
    ] {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let o = event_obj(vm, &c.this)?;
                let bit = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as u32,
                    _ => 0,
                };
                Ok(Value::Bool(flags(vm, o) & bit != 0))
            },
            None,
            vec![Value::Number(bit as f64)],
        );
    }
    attr(
        vm,
        proto,
        "returnValue",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            Ok(Value::Bool(flags(vm, o) & CANCELED == 0))
        },
        Some(|vm, c| {
            let o = event_obj(vm, &c.this)?;
            if !vm.to_boolean(&c.arg(0)) {
                cancel(vm, o);
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "cancelBubble",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            Ok(Value::Bool(flags(vm, o) & STOP != 0))
        },
        Some(|vm, c| {
            let o = event_obj(vm, &c.this)?;
            if vm.to_boolean(&c.arg(0)) {
                flag_on(vm, o, STOP, true);
            }
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "composedPath", 0, |vm, c| {
        let o = event_obj(vm, &c.this)?;
        let items = if flags(vm, o) & DISPATCH != 0 { composed_path(vm, o)? } else { Vec::new() };
        Ok(Value::Object(vm.new_array(items)))
    });
    op(vm, proto, "stopPropagation", 0, |vm, c| {
        let o = event_obj(vm, &c.this)?;
        flag_on(vm, o, STOP, true);
        Ok(Value::Undefined)
    });
    op(vm, proto, "stopImmediatePropagation", 0, |vm, c| {
        let o = event_obj(vm, &c.this)?;
        flag_on(vm, o, STOP | STOP_IMMEDIATE, true);
        Ok(Value::Undefined)
    });
    op(vm, proto, "preventDefault", 0, |vm, c| {
        let o = event_obj(vm, &c.this)?;
        cancel(vm, o);
        Ok(Value::Undefined)
    });
    op(vm, proto, "initEvent", 1, |vm, c| {
        let ty = rstr(vm, &c.arg(0))?;
        let (b, ca) = (vm.to_boolean(&c.arg(1)), vm.to_boolean(&c.arg(2)));
        let o = event_obj(vm, &c.this)?;
        init_event(vm, o, &ty, b, ca);
        Ok(Value::Undefined)
    });
}

/// DOM §2.5 "initialize" (unless dispatching).
pub(crate) fn init_event(vm: &mut Vm, o: ObjRef, ty: &str, bubbles: bool, cancelable: bool) {
    let f = flags(vm, o);
    if f & DISPATCH != 0 {
        return;
    }
    let mut nf = (f & (TRUSTED | COMPOSED)) | INITIALIZED;
    if bubbles {
        nf |= BUBBLES;
    }
    if cancelable {
        nf |= CANCELABLE;
    }
    nf &= !TRUSTED;
    set_flags(vm, o, nf);
    set_slot(vm, o, S_TYPE, js(ty));
    set_slot(vm, o, S_TARGET, Value::Null);
}

/// DOM §2.5 "set the canceled flag".
fn cancel(vm: &mut Vm, o: ObjRef) {
    let f = flags(vm, o);
    if f & CANCELABLE != 0 && f & IN_PASSIVE == 0 {
        set_flags(vm, o, f | CANCELED);
    }
}

/// Set the canceled flag of event `o` if it is being dispatched, though it may not be
/// cancelable (HTML §7.2.6.8 "abort the ongoing navigation").
pub fn cancel_dispatched(vm: &mut Vm, o: ObjRef) {
    if is_dispatching(vm, o) {
        flag_on(vm, o, CANCELED, true);
    }
}

/// Give ErrorEvent `e` the error information of `err` (HTML §8.1.4.6 "extract error
/// information").
pub fn set_error(vm: &mut Vm, h: &Host, e: ObjRef, err: &Value) {
    let msg = vm.describe(err);
    set_field(vm, e, "message", js(&format!("Uncaught {msg}")));
    set_field(vm, e, "filename", js(&h.url.borrow().href()));
    set_field(vm, e, "lineno", Value::Number(0.0));
    set_field(vm, e, "colno", Value::Number(0.0));
    set_field(vm, e, "error", err.clone());
}

/// A subclass field getter (its name and default in the callee's slots).
pub fn field_getter(vm: &mut Vm, c: NativeCall) -> R {
    let o = event_obj(vm, &c.this)?;
    let s = callee_slots(vm, c.callee);
    let name = match s.first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Value::Undefined),
    };
    Ok(get_field(vm, o, &name).unwrap_or_else(|| s.get(1).cloned().unwrap_or_default()))
}

pub(crate) fn define_fields(vm: &mut Vm, proto: ObjRef, c: C, skip: &[&str]) {
    for (name, _, def) in init_fields(c) {
        if !skip.contains(&name) && !HIDDEN.contains(&name) {
            attr_with(vm, proto, name, field_getter, None, vec![js(name), def]);
        }
    }
}

pub fn setup_custom_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::CustomEvent, &[]);
    op(vm, proto, "initCustomEvent", 1, |vm, c| {
        let ty = rstr(vm, &c.arg(0))?;
        let (b, ca) = (vm.to_boolean(&c.arg(1)), vm.to_boolean(&c.arg(2)));
        let o = event_obj(vm, &c.this)?;
        if flags(vm, o) & DISPATCH == 0 {
            init_event(vm, o, &ty, b, ca);
            let d = match c.arg(3) {
                Value::Undefined => Value::Null,
                v => v,
            };
            set_field(vm, o, "detail", d);
        }
        Ok(Value::Undefined)
    });
}

/// SubmitEvent (HTML §4.10.21.3): its submitter.
pub fn setup_submit_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::SubmitEvent, &[]);
}

/// ToggleEvent (HTML §8.1.8.4): oldState and newState.
pub fn setup_toggle_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::ToggleEvent, &["source"]);
    attr(vm, proto, "source", retargeted_source, None);
}

/// CommandEvent (HTML §4.10.6): command and source.
pub fn setup_command_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::CommandEvent, &["source"]);
    attr(vm, proto, "source", retargeted_source, None);
}

/// The `source` getter of ToggleEvent and CommandEvent: the source retargeted against the
/// event's current target (or, after dispatch, its target), so a source in a shadow tree
/// shows as its host to listeners outside it.
fn retargeted_source(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let o = event_obj(vm, &c.this)?;
    let src = get_field(vm, o, "source").unwrap_or(Value::Null);
    let against = match slot(vm, o, S_CURRENT) {
        Value::Null | Value::Undefined => slot(vm, o, S_TARGET),
        v => v,
    };
    if matches!(against, Value::Null | Value::Undefined) || src.is_nullish() {
        return Ok(src);
    }
    let h = host(vm)?;
    retarget(vm, &h, &src, &against)
}

/// An event interface whose members are its init dictionary's fields.
pub fn setup_simple_event(vm: &mut Vm, proto: ObjRef, c: C) {
    define_fields(vm, proto, c, &[]);
}

/// PageTransitionEvent (HTML §7.4.6.1): persisted.
pub fn setup_page_transition_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::PageTransitionEvent, &[]);
}

/// Fire the submit event at `form` (HTML §4.10.21.3 "submit" step 6.3): a trusted,
/// bubbling, cancelable SubmitEvent. Returns false if a listener canceled it.
pub fn fire_submit(vm: &mut Vm, h: &Host, form: NodeRef, submitter: Option<NodeRef>) -> JsResult<bool> {
    let e = trusted_event(vm, h, C::SubmitEvent, "submit", true, true);
    let s = match submitter {
        Some(s) => wrap(vm, h, s)?,
        None => Value::Null,
    };
    set_field(vm, e, "submitter", s);
    let t = wrap(vm, h, form)?;
    dispatch(vm, h, e, t)
}

/// The legacy initXEvent methods (UI Events §A): type, bubbles, cancelable, then `fields`.
fn legacy_init(vm: &mut Vm, c: &NativeCall, fields: &[(&str, char)]) -> R {
    let ty = rstr(vm, &c.arg(0))?;
    let (b, ca) = (vm.to_boolean(&c.arg(1)), vm.to_boolean(&c.arg(2)));
    let o = event_obj(vm, &c.this)?;
    let mut vals = Vec::with_capacity(fields.len());
    for (i, (_, k)) in fields.iter().enumerate() {
        let a = c.arg(3 + i);
        vals.push(match k {
            'S' if a.is_nullish() => Value::Null,
            'S' => js(&rstr(vm, &a)?),
            'u' if matches!(a, Value::Undefined) => js(""),
            'u' => js(&rstr(vm, &a)?),
            'b' => Value::Bool(vm.to_boolean(&a)),
            'l' => Value::Number(vm.to_int32(&a)? as f64),
            's' => js(&rstr(vm, &a)?),
            _ if a.is_nullish() => Value::Null,
            _ if matches!(a, Value::Object(_)) => a,
            _ => return vm.type_error("expected an object or null"),
        });
    }
    if flags(vm, o) & DISPATCH == 0 {
        init_event(vm, o, &ty, b, ca);
        for ((name, _), v) in fields.iter().zip(vals) {
            set_field(vm, o, name, v);
        }
    }
    Ok(Value::Undefined)
}

pub fn setup_ui_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::UIEvent, &[]);
    op(vm, proto, "initUIEvent", 1, |vm, c| legacy_init(vm, &c, &[("view", 'n'), ("detail", 'l')]));
    attr(
        vm,
        proto,
        "which",
        |vm, c| {
            let o = event_obj(vm, &c.this)?;
            Ok(get_field(vm, o, "keyCode")
                .or_else(|| {
                    get_field(vm, o, "button").map(|b| match b {
                        Value::Number(n) => Value::Number(n + 1.0),
                        v => v,
                    })
                })
                .unwrap_or(Value::Number(0.0)))
        },
        None,
    );
}

/// Pointer Events §4.1 PointerEvent: the pointer's fields, and the lists of coalesced and
/// predicted events (of real input, no move has any but itself, and none are predicted).
pub fn setup_pointer_event(vm: &mut Vm, proto: ObjRef) {
    let inherited: Vec<&str> = init_fields(C::MouseEvent).into_iter().map(|f| f.0).collect();
    define_fields(vm, proto, C::PointerEvent, &inherited);
    fn list(vm: &mut Vm, c: &NativeCall, name: &str) -> R {
        let e = event_obj(vm, &c.this)?;
        let events = match get_field(vm, e, name) {
            Some(v @ Value::Object(_)) => crate::host::sequence(vm, &v)?,
            _ => Vec::new(),
        };
        // Those events of a trusted event are at its target (§4.1.1.2).
        if is_trusted(vm, e) {
            let target = slot(vm, e, S_TARGET);
            for x in &events {
                if let Value::Object(x) = x {
                    set_slot(vm, *x, S_TARGET, target.clone());
                }
            }
        }
        Ok(Value::Object(vm.new_array(events)))
    }
    if host(vm).is_ok_and(|h| crate::service_worker::secure_context(&h)) {
        op(vm, proto, "getCoalescedEvents", 0, |vm, c| list(vm, &c, COALESCED));
    }
    op(vm, proto, "getPredictedEvents", 0, |vm, c| list(vm, &c, PREDICTED));
}

/// EventModifierInit's modifiers (UI Events §3.3.2), as `getModifierState` knows them.
fn modifier_state(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "getModifierState", 1, |vm, c| {
        let k = rstr(vm, &c.arg(0))?;
        let o = event_obj(vm, &c.this)?;
        let f = match k.as_str() {
            "Alt" => "altKey",
            "AltGraph" => "modifierAltGraph",
            "CapsLock" => "modifierCapsLock",
            "Control" => "ctrlKey",
            "Meta" => "metaKey",
            "Shift" => "shiftKey",
            _ => return Ok(Value::Bool(false)),
        };
        Ok(get_field(vm, o, f).unwrap_or(Value::Bool(false)))
    });
}

/// UI Events §6.2 WheelEvent: the deltas and their mode, with the DOM_DELTA_* constants.
pub fn setup_wheel_event(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    let inherited: Vec<&str> = init_fields(C::MouseEvent).into_iter().map(|f| f.0).collect();
    define_fields(vm, proto, C::WheelEvent, &inherited);
    for (name, v) in [("DOM_DELTA_PIXEL", 0.0), ("DOM_DELTA_LINE", 1.0), ("DOM_DELTA_PAGE", 2.0)] {
        crate::idl::constant(vm, proto, name, Value::Number(v));
        crate::idl::constant(vm, ctor, name, Value::Number(v));
    }
    for name in ["wheelDelta", "wheelDeltaX", "wheelDeltaY"] {
        attr_with(vm, proto, name, wheel_delta, None, vec![js(name)]);
    }
}

/// `wheelDelta`, `wheelDeltaX` and `wheelDeltaY`, from before there was a standard.
fn wheel_delta(vm: &mut Vm, c: NativeCall) -> R {
    let e = event_obj(vm, &c.this)?;
    let name = match callee_slots(vm, c.callee).first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Value::Undefined),
    };
    let delta = |name| match get_field(vm, e, name) {
        Some(Value::Number(n)) => n,
        _ => 0.0,
    };
    Ok(Value::Number(crate::wheel::legacy_delta(&name, delta("deltaX"), delta("deltaY"))))
}

/// UI Events §5.5 InputEvent: data, isComposing, inputType, dataTransfer and
/// getTargetRanges() (empty: no static ranges are reported yet).
pub fn setup_input_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::InputEvent, &["detail", "view"]);
    op(vm, proto, "getTargetRanges", 0, |vm, c| {
        event_obj(vm, &c.this)?;
        Ok(Value::Object(vm.new_array(Vec::new())))
    });
}

/// CompositionEvent and TextEvent (UI Events §5.7, §A.2.2), DragEvent (HTML §6.11.5),
/// StorageEvent (HTML §12.2.1) and BeforeUnloadEvent (HTML §7.1.8.3): their own fields and
/// legacy init methods.
pub fn setup_more_events(vm: &mut Vm, proto: ObjRef, c: C) {
    let parent = match c {
        C::CompositionEvent | C::TextEvent => C::UIEvent,
        C::DragEvent => C::MouseEvent,
        _ => C::Event,
    };
    let inherited: Vec<&str> = init_fields(parent).into_iter().map(|(n, _, _)| n).collect();
    define_fields(vm, proto, c, &inherited);
    match c {
        C::CompositionEvent => {
            op(vm, proto, "initCompositionEvent", 1, |vm, c| {
                legacy_init(vm, &c, &[("view", 'n'), ("data", 's')])
            });
        }
        C::TextEvent => {
            op(vm, proto, "initTextEvent", 1, |vm, c| legacy_init(vm, &c, &[("view", 'n'), ("data", 's')]));
        }
        C::StorageEvent => {
            op(vm, proto, "initStorageEvent", 1, |vm, c| {
                legacy_init(
                    vm,
                    &c,
                    &[("key", 'S'), ("oldValue", 'S'), ("newValue", 'S'), ("url", 'u'), ("storageArea", 'n')],
                )
            });
        }
        // returnValue is a DOMString here (Event's own is a boolean).
        C::BeforeUnloadEvent => attr(
            vm,
            proto,
            "returnValue",
            |vm, c| {
                let o = event_obj(vm, &c.this)?;
                Ok(get_field(vm, o, "beforeUnloadReturnValue").unwrap_or_else(|| js("")))
            },
            Some(|vm, c| {
                let v = rstr(vm, &c.arg(0))?;
                let o = event_obj(vm, &c.this)?;
                set_field(vm, o, "beforeUnloadReturnValue", js(&v));
                Ok(Value::Undefined)
            }),
        ),
        _ => {}
    }
}

/// UI Events §5.3 FocusEvent: relatedTarget.
pub fn setup_focus_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::FocusEvent, &["detail", "view"]);
}

pub fn setup_mouse_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::MouseEvent, &["detail", "view"]);
    op(vm, proto, "initMouseEvent", 1, |vm, c| {
        legacy_init(
            vm,
            &c,
            &[
                ("view", 'n'),
                ("detail", 'l'),
                ("screenX", 'l'),
                ("screenY", 'l'),
                ("clientX", 'l'),
                ("clientY", 'l'),
                ("ctrlKey", 'b'),
                ("altKey", 'b'),
                ("shiftKey", 'b'),
                ("metaKey", 'b'),
                ("button", 'l'),
                ("relatedTarget", 'n'),
            ],
        )
    });
    for (alias, field) in [("x", "clientX"), ("y", "clientY")] {
        attr_with(vm, proto, alias, field_getter, None, vec![js(field), Value::Number(0.0)]);
    }
    // CSSOM View §10: from the origin of the document rather than of the viewport.
    fn page_coordinate(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
        let vertical = matches!(crate::idl::callee_slots(vm, c.callee).get(1), Some(Value::Bool(true)));
        let client = field_getter(vm, c)?;
        let (x, y) = crate::scroll::position(&*host(vm)?);
        Ok(match client {
            Value::Number(n) => Value::Number(n + if vertical { y } else { x }),
            v => v,
        })
    }
    attr_with(vm, proto, "pageX", page_coordinate, None, vec![js("clientX"), Value::Bool(false)]);
    attr_with(vm, proto, "pageY", page_coordinate, None, vec![js("clientY"), Value::Bool(true)]);
    // … and (while the event is dispatched) of its target's padding box. What an SVG image is
    // made of has no box of its own: that is the image's.
    fn offset_coordinate(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
        let vertical = matches!(crate::idl::callee_slots(vm, c.callee).get(1), Some(Value::Bool(true)));
        let o = event_obj(vm, &c.this)?;
        let page = page_coordinate(vm, c)?;
        let target = slot(vm, o, S_TARGET);
        if !is_dispatching(vm, o) || node_of(vm, &target).is_none() {
            return Ok(page);
        }
        let (h, n) = this_node(vm, &target, C::Node)?;
        let chain = with_doc(vm, &h, n.doc, |d| {
            std::iter::once(n.id)
                .chain(d.ancestors(n.id))
                .filter(|&a| d.node(a).is_element())
                .collect::<Vec<_>>()
        })?;
        for id in chain {
            if let Some(b) = crate::css::box_info_of(vm, &h, n.with(id))? {
                let client = |name: &str| match get_field(vm, o, name) {
                    Some(Value::Number(n)) => n,
                    _ => 0.0,
                };
                let (x, y) = (client("clientX"), client("clientY"));
                let (sx, sy) = crate::scroll::position(&h);
                let Some((x, y)) = b.in_padding(x + sx, y + sy) else { return Ok(Value::Number(0.0)) };
                return Ok(Value::Number(if vertical { y } else { x }));
            }
        }
        Ok(page)
    }
    attr_with(vm, proto, "offsetX", offset_coordinate, None, vec![js("clientX"), Value::Bool(false)]);
    attr_with(vm, proto, "offsetY", offset_coordinate, None, vec![js("clientY"), Value::Bool(true)]);
    modifier_state(vm, proto);
}

pub fn setup_keyboard_event(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    define_fields(vm, proto, C::KeyboardEvent, &["detail", "view"]);
    modifier_state(vm, proto);
    op(vm, proto, "initKeyboardEvent", 1, |vm, c| {
        legacy_init(
            vm,
            &c,
            &[
                ("view", 'n'),
                ("key", 's'),
                ("location", 'l'),
                ("ctrlKey", 'b'),
                ("altKey", 'b'),
                ("shiftKey", 'b'),
                ("metaKey", 'b'),
            ],
        )
    });
    for (n, v) in [
        ("DOM_KEY_LOCATION_STANDARD", 0),
        ("DOM_KEY_LOCATION_LEFT", 1),
        ("DOM_KEY_LOCATION_RIGHT", 2),
        ("DOM_KEY_LOCATION_NUMPAD", 3),
    ] {
        constant(vm, proto, n, Value::Number(v as f64));
        constant(vm, ctor, n, Value::Number(v as f64));
    }
}

pub fn setup_error_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::ErrorEvent, &[]);
}

// ---- EventTarget ----

pub fn event_target_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("EventTarget requires 'new'") };
    let h = host(vm)?;
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::EventTarget),
    };
    Ok(Value::Object(vm.new_host_object(Some(proto), C::EventTarget as u32, 0, false)))
}

/// The object an EventTarget method acts on: a platform EventTarget, or the window for
/// the global object (and an undefined `this`, as in a bare call in a page script).
fn target_of(vm: &mut Vm, h: &Host, this: &Value) -> JsResult<ObjRef> {
    // A Window's operations act on the window a WindowProxy `this` stands for.
    let this = &vm.unwrap_window_proxy(this);
    match this {
        Value::Undefined | Value::Null => match h.window.get() {
            Some(w) => Ok(w),
            None => vm.type_error("no window"),
        },
        Value::Object(o) if Some(*o) == h.window.get() => Ok(*o),
        Value::Object(o) => match vm.host_data(this) {
            Some((c, _)) if class::implements(c, C::EventTarget) => Ok(*o),
            _ => vm.type_error("Illegal invocation: not an EventTarget"),
        },
        _ => vm.type_error("Illegal invocation: not an EventTarget"),
    }
}

/// DOM §2.7 "flatten more" of the options argument: (capture, once, passive (None: not
/// given), signal).
type ListenerOptions = (bool, bool, Option<bool>, Option<ObjRef>);

/// DOM §2.10 "default passive value" for an event `ty` and target `t`: true for touchstart,
/// touchmove, wheel and mousewheel at a Window, a Document, or a document's document element
/// or body element.
fn default_passive(vm: &Vm, h: &Host, ty: &str, t: ObjRef) -> bool {
    if !matches!(ty, "touchstart" | "touchmove" | "wheel" | "mousewheel") {
        return false;
    }
    if Some(t) == h.window.get() {
        return true;
    }
    let Some(n) = node_of(vm, &Value::Object(t)) else { return false };
    if n.id == bb_dom::Document::ROOT {
        return true;
    }
    h.docs.try_borrow().is_ok_and(|docs| {
        docs.get(n.doc as usize).is_some_and(|d| d.document_element() == Some(n.id) || d.body() == Some(n.id))
    })
}

fn listener_options(vm: &mut Vm, v: &Value, full: bool) -> JsResult<ListenerOptions> {
    match v {
        Value::Object(_) => {
            let cap = dict_get(vm, v, "capture")?;
            let cap = vm.to_boolean(&cap);
            if !full {
                return Ok((cap, false, None, None));
            }
            let once = dict_get(vm, v, "once")?;
            let passive = dict_get(vm, v, "passive")?;
            let signal = match dict_get(vm, v, "signal")? {
                Value::Undefined => None,
                s => match (&s, vm.host_data(&s)) {
                    (Value::Object(o), Some((c, _))) if c == C::AbortSignal as u32 => Some(*o),
                    _ => return vm.type_error("signal is not an AbortSignal"),
                },
            };
            // An absent `passive` gets the "default passive value" (`default_passive`).
            let passive = (!passive.is_undefined()).then(|| vm.to_boolean(&passive));
            Ok((cap, vm.to_boolean(&once), passive, signal))
        }
        v => Ok((vm.to_boolean(v), false, None, None)),
    }
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => x == y,
        _ => false,
    }
}

pub fn setup_event_target(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "addEventListener", 2, |vm, c| {
        let h = host(vm)?;
        let t = target_of(vm, &h, &c.this)?;
        let ty = rstr(vm, &c.arg(0))?;
        let cb = c.arg(1);
        let (capture, once, passive, signal) = listener_options(vm, &c.arg(2), true)?;
        if signal.is_some_and(|s| crate::net::signal_aborted(vm, s)) {
            return Ok(Value::Undefined);
        }
        if !matches!(cb, Value::Object(_)) {
            if cb.is_nullish() {
                return Ok(Value::Undefined);
            }
            return vm.type_error("the listener must be an object");
        }
        let passive = passive.unwrap_or_else(|| default_passive(vm, &h, &ty, t));
        crate::wheel::listened(&h, &ty, passive);
        crate::pointer::listened(&h, &ty);
        let mut ls = h.listeners.borrow_mut();
        let list = ls.entry(t).or_default();
        if list
            .iter()
            .any(|l| !l.handler && l.ty == ty && l.capture == capture && same_value(&l.callback, &cb))
        {
            return Ok(Value::Undefined);
        }
        list.push(Listener {
            ty,
            callback: cb,
            capture,
            once,
            passive,
            removed: Rc::new(Cell::new(false)),
            handler: false,
            signal,
            realm: vm.host_realm(t).unwrap_or(vm.cur_realm),
        });
        Ok(Value::Undefined)
    });
    op(vm, proto, "removeEventListener", 2, |vm, c| {
        let h = host(vm)?;
        let t = target_of(vm, &h, &c.this)?;
        let ty = rstr(vm, &c.arg(0))?;
        let cb = c.arg(1);
        let (capture, ..) = listener_options(vm, &c.arg(2), false)?;
        if let Some(list) = h.listeners.borrow_mut().get_mut(&t) {
            if let Some(i) = list.iter().position(|l| {
                !l.handler && l.ty == ty && l.capture == capture && same_value(&l.callback, &cb)
            }) {
                list[i].removed.set(true);
                list.remove(i);
            }
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "dispatchEvent", 1, |vm, c| {
        let h = host(vm)?;
        let t = target_of(vm, &h, &c.this)?;
        let e = event_obj(vm, &c.arg(0))?;
        let f = flags(vm, e);
        if f & DISPATCH != 0 || f & INITIALIZED == 0 {
            return throw(vm, "InvalidStateError", "the event is being dispatched or not initialized");
        }
        flag_on(vm, e, TRUSTED, false);
        let r = dispatch(vm, &h, e, Value::Object(t))?;
        Ok(Value::Bool(r))
    });
}

// An event's path (DOM §2.9) lives in slot 7 while it is dispatched, as a flat array of
// PATH_STRIDE values per struct: invocation target, shadow-adjusted target (or null),
// relatedTarget (or null), and flags.
const PATH_STRIDE: usize = 4;
const P_IN_SHADOW: u32 = 1;
const P_ROOT_CLOSED: u32 = 2;
const P_SLOT_CLOSED: u32 = 4;

struct PathItem {
    target: ObjRef,
    adjusted: Option<ObjRef>,
    related: Value,
    flags: u32,
}

fn read_path(vm: &mut Vm, e: ObjRef) -> JsResult<Vec<PathItem>> {
    let Value::Object(a) = slot(vm, e, S_PATH) else { return Ok(Vec::new()) };
    let items = vm.list_from_array_like(&Value::Object(a))?;
    Ok(items
        .chunks(PATH_STRIDE)
        .filter_map(|c| {
            let Value::Object(target) = c[0] else { return None };
            Some(PathItem {
                target,
                adjusted: match c[1] {
                    Value::Object(o) => Some(o),
                    _ => None,
                },
                related: c[2].clone(),
                flags: match c[3] {
                    Value::Number(n) => n as u32,
                    _ => 0,
                },
            })
        })
        .collect())
}

/// DOM §4.2.2.1 "retarget" `a` against `b`: `a`, or the host of the shadow tree it is in,
/// moved out until `b` can see it.
pub fn retarget(vm: &mut Vm, h: &Host, a: &Value, b: &Value) -> JsResult<Value> {
    let Some(mut n) = node_of(vm, a) else { return Ok(a.clone()) };
    let bn = node_of(vm, b);
    let out = with_doc(vm, h, n.doc, |d| loop {
        let root = d.tree_root(n.id);
        let Some(host) = d.shadow_host(root) else { return n };
        if bn.is_some_and(|b| b.doc == n.doc && d.is_shadow_including_inclusive_ancestor(root, b.id)) {
            return n;
        }
        n = n.with(host);
    })?;
    if out == node_of(vm, a).unwrap_or(out) {
        return Ok(a.clone());
    }
    wrap(vm, h, out)
}

/// DOM §2.9 "get the parent" of `t` for an event of type `ty`; `first` is the path's first
/// invocation target.
fn get_the_parent(
    vm: &mut Vm,
    h: &Host,
    t: &Value,
    ty: &str,
    composed: bool,
    first: &Value,
) -> JsResult<Value> {
    let Some(n) = node_of(vm, t) else {
        return Ok(crate::idb::event_parent(vm, h, t).map_or(Value::Null, Value::Object));
    };
    let first = node_of(vm, first);
    enum P {
        Node(bb_dom::NodeId),
        Window,
        None,
    }
    let p = with_doc(vm, h, n.doc, |d| {
        if n.id == bb_dom::Document::ROOT {
            // A document's parent is its window, except for load events.
            return if n.doc == h.main() && ty != "load" { P::Window } else { P::None };
        }
        if let Some(host) = d.shadow_host(n.id) {
            let is_first_root = first.is_some_and(|f| f.doc == n.doc && d.tree_root(f.id) == n.id);
            return if !composed && is_first_root { P::None } else { P::Node(host) };
        }
        match d.find_slot(n.id, false).or_else(|| d.parent(n.id)) {
            Some(p) => P::Node(p),
            None => P::None,
        }
    })?;
    match p {
        P::Node(id) => wrap(vm, h, n.with(id)),
        P::Window => Ok(h.window.get().map_or(Value::Null, Value::Object)),
        P::None => Ok(Value::Null),
    }
}

/// Facts about a path entry: (is in a shadow tree, is a closed shadow root, its root).
fn node_facts(vm: &mut Vm, h: &Host, v: &Value) -> JsResult<(bool, bool, Option<NodeRef>)> {
    let Some(n) = node_of(vm, v) else { return Ok((false, false, None)) };
    with_doc(vm, h, n.doc, |d| {
        let root = d.tree_root(n.id);
        let in_shadow = d.is_shadow_root(root);
        let closed = d.shadow_info(n.id).is_some_and(|i| !i.open);
        (in_shadow, closed, Some(n.with(root)))
    })
}

/// DOM §2.9 "dispatch" event `e` at `target`; returns false if it was canceled.
pub fn dispatch(vm: &mut Vm, h: &Host, e: ObjRef, target: Value) -> JsResult<bool> {
    let ty = rstr(vm, &slot(vm, e, S_TYPE))?;
    // Event Timing §4.6: a trusted input event's processing start and end.
    let Some(begun) = crate::event_timing::begin(vm, h, e, &ty) else {
        return dispatch_inner(vm, h, e, target, ty);
    };
    let r = dispatch_inner(vm, h, e, target.clone(), ty);
    crate::event_timing::end(vm, h, e, &target, begun);
    r
}

fn dispatch_inner(vm: &mut Vm, h: &Host, e: ObjRef, target: Value, ty: String) -> JsResult<bool> {
    // Step 1.
    flag_on(vm, e, DISPATCH, true);
    let f0 = flags(vm, e);
    let bubbles = f0 & BUBBLES != 0;
    let composed = f0 & COMPOSED != 0;
    // Step 5.4: a click gets the activation behavior of its target (or the nearest inclusive
    // ancestor in its path with one).
    let is_activation = ty == "click"
        && matches!(vm.host_data(&Value::Object(e)), Some((c, _)) if class::implements(c, C::MouseEvent));
    let mut activation: Option<NodeRef> = None;
    let has_activation = |vm: &mut Vm, v: &Value| -> JsResult<Option<NodeRef>> {
        let Some(n) = node_of(vm, v) else { return Ok(None) };
        Ok(with_doc(vm, h, n.doc, |d| crate::activation::has_activation(d, n.id))?.then_some(n))
    };
    // Step 4.
    let original_related = get_field(vm, e, "relatedTarget").unwrap_or(Value::Null);
    let related = retarget(vm, h, &original_related, &target)?;
    let mut clear_targets = false;
    let mut flat: Vec<Value> = Vec::new();
    let mut push =
        |vm: &mut Vm, t: &Value, adjusted: Value, related: Value, slot_closed: bool| -> JsResult<()> {
            let (in_shadow, root_closed, _) = node_facts(vm, h, t)?;
            let mut fl = 0;
            if in_shadow {
                fl |= P_IN_SHADOW;
            }
            if root_closed {
                fl |= P_ROOT_CLOSED;
            }
            if slot_closed {
                fl |= P_SLOT_CLOSED;
            }
            flat.extend([t.clone(), adjusted, related, Value::Number(fl as f64)]);
            Ok(())
        };
    // Step 5.
    let same = |a: &Value, b: &Value| matches!((a, b), (Value::Object(x), Value::Object(y)) if x == y);
    if !same(&target, &related) || same(&target, &original_related) {
        // Step 2: a window's document stands for it as the event's target.
        let shown = match flags(vm, e) & TARGET_OVERRIDE != 0 {
            true => wrap(vm, h, NodeRef { doc: h.main(), id: bb_dom::Document::ROOT })?,
            false => target.clone(),
        };
        flag_on(vm, e, TARGET_OVERRIDE, false);
        push(vm, &target, shown, related.clone(), false)?;
        if is_activation {
            activation = has_activation(vm, &target)?;
        }
        let assigned = |vm: &mut Vm, v: &Value| -> JsResult<bool> {
            let Some(n) = node_of(vm, v) else { return Ok(false) };
            with_doc(vm, h, n.doc, |d| d.is_slottable(n.id) && d.find_slot(n.id, false).is_some())
        };
        let mut slottable = assigned(vm, &target)?.then(|| target.clone());
        let mut slot_in_closed_tree = false;
        let mut cur_target = target.clone();
        let mut parent = get_the_parent(vm, h, &target, &ty, composed, &target)?;
        while !matches!(parent, Value::Null) {
            let (_, _, target_root) = node_facts(vm, h, &cur_target)?;
            if slottable.is_some() {
                slottable = None;
                if let Some(p) = node_of(vm, &parent) {
                    slot_in_closed_tree = with_doc(vm, h, p.doc, |d| {
                        d.containing_shadow_root(p.id).and_then(|r| d.shadow_info(r)).is_some_and(|i| !i.open)
                    })?;
                }
            }
            if assigned(vm, &parent)? {
                slottable = Some(parent.clone());
            }
            let rel = retarget(vm, h, &original_related, &parent)?;
            let is_window = node_of(vm, &parent).is_none();
            let sees = match (node_of(vm, &parent), target_root) {
                (Some(p), Some(r)) if p.doc == r.doc => {
                    with_doc(vm, h, p.doc, |d| d.is_shadow_including_inclusive_ancestor(r.id, p.id))?
                }
                _ => false,
            };
            if is_window || sees {
                if is_activation && bubbles && activation.is_none() {
                    activation = has_activation(vm, &parent)?;
                }
                push(vm, &parent, Value::Null, rel, slot_in_closed_tree)?;
            } else if same(&parent, &rel) {
                parent = Value::Null;
            } else {
                cur_target = parent.clone();
                if is_activation && activation.is_none() {
                    activation = has_activation(vm, &cur_target)?;
                }
                push(vm, &parent, cur_target.clone(), rel, slot_in_closed_tree)?;
            }
            if !matches!(parent, Value::Null) {
                parent = get_the_parent(vm, h, &parent, &ty, composed, &target)?;
            }
            slot_in_closed_tree = false;
        }
        let arr = vm.new_array(flat);
        set_slot(vm, e, S_PATH, Value::Object(arr));
        let path = read_path(vm, e)?;
        // Steps 5.10–5.11.
        if let Some(last) = path.iter().rev().find(|p| p.adjusted.is_some()) {
            for v in [Value::Object(last.adjusted.unwrap_or(last.target)), last.related.clone()] {
                if node_facts(vm, h, &v)?.0 {
                    clear_targets = true;
                }
            }
        }
        // UI Events §3.4.2: a wheel event that nobody could cancel isn't cancelable.
        if f0 & TRUSTED != 0 && crate::wheel::is_wheel(&ty) && !cancels_wheel(h, &path) {
            flag_on(vm, e, CANCELABLE, false);
        }
        // Step 5.12: legacy-pre-activation behavior.
        let saved = match activation {
            Some(t) => Some((t, crate::activation::pre(vm, h, t)?)),
            None => None,
        };
        // Steps 5.13–5.14.
        for i in (0..path.len()).rev() {
            let phase = if path[i].adjusted.is_some() { 2 } else { 1 };
            invoke(vm, h, e, &path, i, &ty, phase, true)?;
        }
        for i in 0..path.len() {
            let phase = if path[i].adjusted.is_some() {
                2
            } else {
                if !bubbles {
                    continue;
                }
                3
            };
            invoke(vm, h, e, &path, i, &ty, phase, false)?;
        }
        finish(vm, h, e, clear_targets);
        // Steps 10–11.
        let f = flags(vm, e);
        if let Some((t, saved)) = saved {
            if f & CANCELED != 0 {
                crate::activation::canceled(vm, h, t, &saved)?;
            } else {
                let origin = node_of(vm, &target);
                crate::activation::activate(vm, h, t, &saved, origin, e)?;
            }
        }
        return Ok(f & CANCELED == 0);
    }
    finish(vm, h, e, clear_targets);
    Ok(flags(vm, e) & CANCELED == 0)
}

/// DOM §2.9 dispatch steps 6–9.
fn finish(vm: &mut Vm, h: &Host, e: ObjRef, clear_targets: bool) {
    set_slot(vm, e, S_PHASE, Value::Number(0.0));
    set_slot(vm, e, S_CURRENT, Value::Null);
    set_slot(vm, e, S_PATH, Value::Undefined);
    let f = flags(vm, e);
    set_flags(vm, e, f & !(DISPATCH | STOP | STOP_IMMEDIATE));
    if clear_targets {
        set_slot(vm, e, S_TARGET, Value::Null);
        if get_field(vm, e, "relatedTarget").is_some() {
            set_field(vm, e, "relatedTarget", Value::Null);
        }
    }
    let _ = h;
}

/// DOM §2.9 "composedPath()".
fn composed_path(vm: &mut Vm, e: ObjRef) -> JsResult<Vec<Value>> {
    let path = read_path(vm, e)?;
    let Value::Object(current) = slot(vm, e, S_CURRENT) else { return Ok(Vec::new()) };
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = std::collections::VecDeque::new();
    out.push_back(Value::Object(current));
    let mut current_index = 0usize;
    let mut level: i64 = 0;
    for (i, p) in path.iter().enumerate().rev() {
        if p.flags & P_ROOT_CLOSED != 0 {
            level += 1;
        }
        if p.target == current {
            current_index = i;
            break;
        }
        if p.flags & P_SLOT_CLOSED != 0 {
            level -= 1;
        }
    }
    let (mut cur, mut max) = (level, level);
    for p in path[..current_index].iter().rev() {
        if p.flags & P_ROOT_CLOSED != 0 {
            cur += 1;
        }
        if cur <= max {
            out.push_front(Value::Object(p.target));
        }
        if p.flags & P_SLOT_CLOSED != 0 {
            cur -= 1;
            max = max.min(cur);
        }
    }
    let (mut cur, mut max) = (level, level);
    for p in &path[current_index + 1..] {
        if p.flags & P_SLOT_CLOSED != 0 {
            cur += 1;
        }
        if cur <= max {
            out.push_back(Value::Object(p.target));
        }
        if p.flags & P_ROOT_CLOSED != 0 {
            cur -= 1;
            max = max.min(cur);
        }
    }
    Ok(out.into_iter().map(|v| crate::frames::expose(vm, v)).collect())
}

/// DOM §2.9 "invoke" path struct `i` for the capture or bubble pass, then §2.10 "inner
/// invoke" of its listeners.
#[allow(clippy::too_many_arguments)]
fn invoke(
    vm: &mut Vm,
    h: &Host,
    e: ObjRef,
    path: &[PathItem],
    i: usize,
    ty: &str,
    phase: u8,
    capture_pass: bool,
) -> JsResult<()> {
    set_slot(vm, e, S_PHASE, Value::Number(phase as f64));
    // Steps 1–2.
    if let Some(t) = path[..=i].iter().rev().find_map(|p| p.adjusted) {
        set_slot(vm, e, S_TARGET, Value::Object(t));
    }
    if get_field(vm, e, "relatedTarget").is_some() {
        set_field(vm, e, "relatedTarget", path[i].related.clone());
    }
    // Step 4.
    if flags(vm, e) & STOP != 0 {
        return Ok(());
    }
    let t = path[i].target;
    set_slot(vm, e, S_CURRENT, Value::Object(t));
    // HTML §7.2.2 window.event: the event, unless the listener is in a shadow tree.
    let in_shadow = path[i].flags & P_IN_SHADOW != 0;
    let saved = h.current_event.replace(if in_shadow { None } else { Some(e) });
    let mut r = inner_invoke(vm, h, e, t, ty, capture_pass);
    // Step 8: a trusted event that no listener here is for goes to those for its older name.
    if let (Ok(()), Some(old)) = (&r, legacy_type(ty)) {
        let any = |ty: &str| h.listeners.borrow().get(&t).is_some_and(|l| l.iter().any(|l| l.ty == ty));
        if flags(vm, e) & TRUSTED != 0 && !any(ty) && any(old) {
            set_slot(vm, e, S_TYPE, js(old));
            r = inner_invoke(vm, h, e, t, old, capture_pass);
            set_slot(vm, e, S_TYPE, js(ty));
        }
    }
    h.current_event.set(saved);
    r
}

/// The older name of a type of event (DOM §2.9 "invoke" step 8.2; the wheel's isn't specified:
/// w3c/uievents#331).
fn legacy_type(ty: &str) -> Option<&'static str> {
    Some(match ty {
        "animationend" => "webkitAnimationEnd",
        "animationiteration" => "webkitAnimationIteration",
        "animationstart" => "webkitAnimationStart",
        "transitionend" => "webkitTransitionEnd",
        "wheel" => "mousewheel",
        _ => return None,
    })
}

/// Whether a listener on `path` could cancel a wheel event.
fn cancels_wheel(h: &Host, path: &[PathItem]) -> bool {
    let ls = h.listeners.borrow();
    path.iter().any(|p| {
        let here = ls.get(&p.target).into_iter().flatten();
        here.into_iter().any(|l| !l.passive && crate::wheel::is_wheel(&l.ty))
    })
}

/// Whether `t`'s relevant global is a Window whose document isn't fully active (its frame was
/// removed or navigated away, or its window closed): DOM §2.10 "inner invoke" skips the
/// listeners of such a target (whatwg/dom#1084).
fn target_not_fully_active(vm: &Vm, h: &Host, t: ObjRef) -> bool {
    // A node's relevant global is its node document's: the realm the document belongs to
    // (an adopted node's wrapper can come from another window's realm).
    let realm = match crate::host::node_of(vm, &Value::Object(t)) {
        Some(n) => h.doc_realm.borrow().get(n.doc as usize).copied(),
        None => match &vm.heap.obj(t).kind {
            bb_js::vm::heap::Kind::Host(x) => Some(x.realm),
            _ => vm.global_realm(t),
        },
    };
    realm.and_then(|r| vm.realm_host::<Host>(r)).is_some_and(|w| {
        let f = w.frames.borrow();
        f.window_scope && f.destroyed
    })
}

fn inner_invoke(vm: &mut Vm, h: &Host, e: ObjRef, t: ObjRef, ty: &str, capture_pass: bool) -> JsResult<()> {
    if target_not_fully_active(vm, h, t) {
        return Ok(());
    }
    let snapshot: Vec<(Value, bool, bool, bool, Rc<Cell<bool>>)> = match h.listeners.borrow().get(&t) {
        Some(list) => list
            .iter()
            .filter(|l| l.ty == ty && l.capture == capture_pass)
            .map(|l| (l.callback.clone(), l.once, l.passive, l.handler, l.removed.clone()))
            .collect(),
        None => return Ok(()),
    };
    for (cb, once, passive, handler, removed) in snapshot {
        if removed.get() {
            continue;
        }
        // A listener can make the target's document stop being fully active (by removing
        // its iframe); the remaining listeners are then skipped too.
        if target_not_fully_active(vm, h, t) {
            return Ok(());
        }
        if once {
            removed.set(true);
            if let Some(list) = h.listeners.borrow_mut().get_mut(&t) {
                list.retain(|l| !Rc::ptr_eq(&l.removed, &removed));
            }
        }
        if passive {
            flag_on(vm, e, IN_PASSIVE, true);
        }
        let r = if handler { call_handler(vm, h, e, t, ty) } else { call_listener(vm, &cb, t, e) };
        if passive {
            flag_on(vm, e, IN_PASSIVE, false);
        }
        if let Err(err) = r {
            if vm.terminated {
                return Err(err);
            }
            // IndexedDB §5.7: a listener's exception aborts the request's transaction.
            h.listener_threw.set(true);
            // DOM §2.10 "inner invoke": reported for the global of the listener's callback
            // object's realm.
            let realm = match &cb {
                Value::Object(o) if !handler => vm.object_realm(*o),
                _ => None,
            };
            match realm.filter(|&r| r != vm.cur_realm) {
                Some(r) => {
                    let e = err.clone();
                    if vm.try_in_realm(r, |vm| report_exception(vm, e)).is_none() {
                        report_exception(vm, err);
                    }
                }
                None => report_exception(vm, err),
            }
        }
        // HTML §8.1.4.4 "clean up after running script" (WebIDL runs it after each callback):
        // with no script running (the event came from a task, not dispatchEvent), a
        // microtask checkpoint, which ends with "cleanup Indexed Database transactions".
        if vm.stack_empty() {
            vm.run_jobs();
            crate::idb::cleanup(h);
        }
        if flags(vm, e) & STOP_IMMEDIATE != 0 {
            break;
        }
    }
    Ok(())
}

/// WebIDL §3.11 "call a user object's operation" handleEvent.
fn call_listener(vm: &mut Vm, cb: &Value, t: ObjRef, e: ObjRef) -> JsResult<()> {
    if vm.is_callable(cb) {
        if cannot_run(vm, cb) {
            return Ok(());
        }
        let this = crate::frames::expose(vm, Value::Object(t));
        vm.call(cb, this, vec![Value::Object(e)])?;
        return Ok(());
    }
    let Value::Object(o) = cb else { return Ok(()) };
    let f = vm.get(*o, &PropKey::lit("handleEvent"))?;
    if !vm.is_callable(&f) {
        return vm.type_error("the listener has no handleEvent method");
    }
    if cannot_run(vm, &f) {
        return Ok(());
    }
    vm.call(&f, cb.clone(), vec![Value::Object(e)])?;
    Ok(())
}

/// HTML §8.1.4.4 "check if we can run script", for a callback: one whose global is a Window
/// whose document isn't fully active (its frame was removed or navigated away, or its
/// window closed), or has scripting disabled by its sandbox, isn't called.
fn cannot_run(vm: &mut Vm, f: &Value) -> bool {
    let Value::Object(o) = f else { return false };
    let Ok(realm) = vm.function_realm(*o) else { return false };
    vm.realm_host::<Host>(realm).is_some_and(|h| {
        let f = h.frames.borrow();
        f.window_scope && (f.destroyed || f.sandbox & crate::sandbox::SCRIPTS != 0)
    })
}

// ---- event handlers (HTML §8.1.8) ----

pub(crate) const HANDLERS: &[&str] = &[
    "onabort",
    "onauxclick",
    "onbeforeinput",
    "onbeforetoggle",
    "onblur",
    "oncancel",
    "oncanplay",
    "oncanplaythrough",
    "onchange",
    "onclick",
    "onclose",
    "oncommand",
    "oncontextmenu",
    "oncopy",
    "oncuechange",
    "oncut",
    "ondblclick",
    "ondrag",
    "ondragend",
    "ondragenter",
    "ondragleave",
    "ondragover",
    "ondragstart",
    "ondrop",
    "ondurationchange",
    "onemptied",
    "onended",
    "onerror",
    "onfocus",
    "onformdata",
    "oninput",
    "oninvalid",
    "onkeydown",
    "onkeypress",
    "onkeyup",
    "onload",
    "onloadeddata",
    "onloadedmetadata",
    "onloadstart",
    "onmousedown",
    "onmouseenter",
    "onmouseleave",
    "onmousemove",
    "onmouseout",
    "onmouseover",
    "onmouseup",
    "onpaste",
    "onpause",
    "onplay",
    "onplaying",
    "onprogress",
    "onratechange",
    "onreset",
    "onresize",
    "onscroll",
    "onscrollend",
    "onseeked",
    "onseeking",
    "onselect",
    "onslotchange",
    "onstalled",
    "onsubmit",
    "onsuspend",
    "ontimeupdate",
    "ontoggle",
    "onvolumechange",
    "onwaiting",
    "onwheel",
    "onpointerdown",
    "onpointerup",
    "onpointermove",
    "onpointerover",
    "onpointerout",
    "onpointerenter",
    "onpointerleave",
    "onpointercancel",
    "ongotpointercapture",
    "onlostpointercapture",
    "onanimationstart",
    "onanimationcancel",
    "onanimationend",
    "onanimationiteration",
    "ontransitionend",
    "ontransitionstart",
    "ontransitionrun",
    "ontransitioncancel",
    "onbeforematch",
    "oncontextlost",
    "oncontextrestored",
    "onsecuritypolicyviolation",
    "onwebkitanimationend",
    "onwebkitanimationiteration",
    "onwebkitanimationstart",
    "onwebkittransitionend",
];

/// WindowEventHandlers (HTML §8.1.8.2): on the window, and reflected by body/frameset.
pub(crate) const WINDOW_HANDLERS: &[&str] = &[
    "onafterprint",
    "onbeforeprint",
    "onbeforeunload",
    "onhashchange",
    "onlanguagechange",
    "onmessage",
    "onmessageerror",
    "onoffline",
    "ononline",
    "onpagehide",
    "onpageshow",
    "onpagereveal",
    "onpageswap",
    "onpopstate",
    "onrejectionhandled",
    "onstorage",
    "onunhandledrejection",
    "onunload",
];

/// Body/frameset handlers that are the window's (HTML §8.1.8.2 "Window-reflecting body
/// element event handler set").
pub(crate) const BODY_TO_WINDOW: &[&str] =
    &["onblur", "onerror", "onfocus", "onload", "onresize", "onscroll"];

/// Event handler IDL attributes `names` (e.g. XMLHttpRequest's `onload`).
pub fn setup_named_handlers(vm: &mut Vm, proto: ObjRef, names: &[&str]) {
    for &name in names {
        attr_with(vm, proto, name, handler_get, Some(handler_set), vec![js(name)]);
    }
}

/// [LegacyLenientThis] event handler attributes (WebIDL §3.3.8): with a `this` that isn't
/// an EventTarget their getter and setter return undefined instead of throwing.
pub fn setup_lenient_handlers(vm: &mut Vm, proto: ObjRef, names: &[&str]) {
    for &name in names {
        attr_with(vm, proto, name, handler_get, Some(handler_set), vec![js(name), Value::Bool(true)]);
    }
}

/// GlobalEventHandlers' [LegacyLenientThis] members (HTML §8.1.8.2).
const LENIENT_HANDLERS: &[&str] = &["onmouseenter", "onmouseleave"];

pub fn setup_event_handlers(vm: &mut Vm, proto: ObjRef) {
    for &name in HANDLERS {
        let lenient = Value::Bool(LENIENT_HANDLERS.contains(&name));
        attr_with(vm, proto, name, handler_get, Some(handler_set), vec![js(name), lenient]);
    }
    secure_handlers(vm, proto);
}

/// The GlobalEventHandlers that only secure contexts have (Pointer Events §7).
fn secure_handlers(vm: &mut Vm, proto: ObjRef) {
    if host(vm).is_ok_and(|h| crate::service_worker::secure_context(&h)) {
        setup_named_handlers(vm, proto, &["onpointerrawupdate"]);
    }
}

pub fn setup_window_handlers(vm: &mut Vm, proto: ObjRef) {
    for &name in HANDLERS.iter().chain(WINDOW_HANDLERS) {
        attr_with(vm, proto, name, handler_get, Some(handler_set), vec![js(name)]);
    }
    secure_handlers(vm, proto);
}

/// HTML §8.1.8.2: body/frameset implement WindowEventHandlers too. The shared
/// getter/setter routes these attributes to their document's Window.
pub fn setup_body_handlers(vm: &mut Vm, proto: ObjRef) {
    setup_named_handlers(vm, proto, WINDOW_HANDLERS);
}

/// HTML §8.1.8.2: the legacy handlers whose event types are camel-cased.
const CAMEL_HANDLERS: &[(&str, &str)] = &[
    ("onwebkitanimationend", "webkitAnimationEnd"),
    ("onwebkitanimationiteration", "webkitAnimationIteration"),
    ("onwebkitanimationstart", "webkitAnimationStart"),
    ("onwebkittransitionend", "webkitTransitionEnd"),
];

/// The event type event handler `name` listens for.
fn handler_event_type(name: &str) -> String {
    if let Some((_, ty)) = CAMEL_HANDLERS.iter().find(|(n, _)| *n == name) {
        return ty.to_string();
    }
    // Only the single "on" prefix goes: repeated trimming would turn ononline into "line".
    name.strip_prefix("on").unwrap_or(name).to_string()
}

/// The event handler for events of type `ty`.
fn handler_for_type(ty: &str) -> String {
    match CAMEL_HANDLERS.iter().find(|(_, t)| *t == ty) {
        Some((n, _)) => n.to_string(),
        None => format!("on{ty}"),
    }
}

/// The object a handler named `name` on `this` belongs to: a body or frameset element's
/// Window-reflecting handlers are its document's Window's (HTML §8.1.8.2), and None when
/// that document has no window.
fn handler_target(vm: &mut Vm, h: &Host, this: &Value, name: &str) -> JsResult<Option<ObjRef>> {
    let t = target_of(vm, h, this)?;
    if let Some(n) = node_of(vm, this) {
        let body = with_doc(vm, h, n.doc, |d| d.is_html(n.id, "body") || d.is_html(n.id, "frameset"))?;
        if body && (BODY_TO_WINDOW.contains(&name) || WINDOW_HANDLERS.contains(&name)) {
            let window = crate::frames::doc_window(h, n.doc).filter(|w| w.main() == n.doc);
            return Ok(window.and_then(|w| w.window.get()));
        }
    }
    Ok(Some(t))
}

fn handler_name(vm: &mut Vm, c: &NativeCall) -> JsResult<String> {
    match callee_slots(vm, c.callee).first() {
        Some(v) => rstr(vm, v),
        None => Ok(String::new()),
    }
}

/// Whether the handler attribute being run is [LegacyLenientThis] and `this` isn't an
/// EventTarget, so it returns undefined.
fn lenient_miss(vm: &mut Vm, c: &NativeCall) -> bool {
    matches!(callee_slots(vm, c.callee).get(1), Some(Value::Bool(true)))
        && !matches!(vm.host_data(&c.this), Some((cl, _)) if crate::class::implements(cl, C::EventTarget))
}

fn handler_get(vm: &mut Vm, c: NativeCall) -> R {
    if lenient_miss(vm, &c) {
        return Ok(Value::Undefined);
    }
    let name = handler_name(vm, &c)?;
    let h = host(vm)?;
    let Some(t) = handler_target(vm, &h, &c.this, &name)? else { return Ok(Value::Null) };
    current_handler(vm, &h, t, &name)
}

fn handler_set(vm: &mut Vm, c: NativeCall) -> R {
    if lenient_miss(vm, &c) {
        return Ok(Value::Undefined);
    }
    let name = handler_name(vm, &c)?;
    let h = host(vm)?;
    let Some(t) = handler_target(vm, &h, &c.this, &name)? else { return Ok(Value::Undefined) };
    // EventHandler is [LegacyTreatNonObjectAsNull]: any object is kept (and only called if
    // callable), anything else is null.
    let v = c.arg(0);
    let v = if matches!(v, Value::Object(_)) { v } else { Value::Null };
    set_handler(vm, &h, t, &name, v);
    Ok(Value::Undefined)
}

/// The value of event handler `name` of `t` (for interfaces with their own handler setters).
pub fn handler_value(vm: &mut Vm, h: &Host, t: ObjRef, name: &str) -> R {
    current_handler(vm, h, t, name)
}

/// Set event handler `name` of `t` to `v` (an object; anything else is null).
pub fn set_handler_value(vm: &mut Vm, h: &Host, t: ObjRef, name: &str, v: Value) {
    let v = if matches!(v, Value::Object(_)) { v } else { Value::Null };
    set_handler(vm, h, t, name, v);
}

/// Set handler `name` of `t` (a function, source text, or null), registering its listener
/// the first time (HTML §8.1.8.1 "activate an event handler").
fn set_handler(vm: &Vm, h: &Host, t: ObjRef, name: &str, v: Value) {
    h.handlers.borrow_mut().insert((t, name.to_string()), v);
    // HTML §8.1.8.1: the event type the handler listens for.
    let ty = handler_event_type(name);
    let passive = default_passive(vm, h, &ty, t);
    crate::wheel::listened(h, &ty, passive);
    crate::pointer::listened(h, &ty);
    let mut ls = h.listeners.borrow_mut();
    let list = ls.entry(t).or_default();
    if !list.iter().any(|l| l.handler && l.ty == ty) {
        list.push(Listener {
            ty,
            callback: Value::Undefined,
            capture: false,
            once: false,
            passive,
            removed: Rc::new(Cell::new(false)),
            handler: true,
            signal: None,
            realm: vm.host_realm(t).unwrap_or(vm.cur_realm),
        });
    }
}

/// HTML §8.1.8.1 "get the current value of the event handler": source text is compiled
/// (once) into a function with the element, its form and the document in scope.
fn current_handler(vm: &mut Vm, h: &Host, t: ObjRef, name: &str) -> R {
    let v = h.handlers.borrow().get(&(t, name.to_string())).cloned().unwrap_or(Value::Null);
    let Value::String(src) = &v else { return Ok(v) };
    // "If scripting is disabled for document, then return null."
    if !crate::sandbox::scripting(h) {
        return Ok(Value::Null);
    }
    let body = bb_js::vm::to_rust(src);
    let is_window = Some(t) == h.window.get();
    let params = if is_window && name == "onerror" { "event, source, lineno, colno, error" } else { "event" };
    let wrapper = format!(
        "(function(){{ with (arguments[0]) with (arguments[1]) with (arguments[2]) return function {name}({params}) {{\n{body}\n}}; }})"
    );
    let f = match vm.run_script(&wrapper) {
        Ok(maker) => {
            let empty = Value::Object(vm.new_object_with_proto(None));
            let (doc, form, el) = match node_of(vm, &Value::Object(t)) {
                Some(n) => {
                    let doc = wrap(vm, h, n.with(bb_dom::Document::ROOT))?;
                    let form = with_doc(vm, h, n.doc, |d| d.form_owner(n.id))?;
                    let form = match form {
                        Some(f) => wrap(vm, h, n.with(f))?,
                        None => empty.clone(),
                    };
                    (doc, form, Value::Object(t))
                }
                None => (empty.clone(), empty.clone(), empty),
            };
            match vm.call(&maker, Value::Undefined, vec![doc, form, el]) {
                Ok(f) => f,
                Err(e) => {
                    report_exception(vm, e);
                    Value::Null
                }
            }
        }
        Err(e) => {
            report_exception(vm, e);
            Value::Null
        }
    };
    h.handlers.borrow_mut().insert((t, name.to_string()), f.clone());
    Ok(f)
}

/// HTML §8.1.8.1 "the event handler processing algorithm".
fn call_handler(vm: &mut Vm, h: &Host, e: ObjRef, t: ObjRef, ty: &str) -> JsResult<()> {
    let name = handler_for_type(ty);
    let f = current_handler(vm, h, t, &name)?;
    if !vm.is_callable(&f) || cannot_run(vm, &f) {
        return Ok(());
    }
    let is_error_event =
        ty == "error" && vm.host_data(&Value::Object(e)).is_some_and(|(c, _)| c == C::ErrorEvent as u32);
    let ret = if is_error_event && Some(t) == h.window.get() {
        let args = ["message", "filename", "lineno", "colno", "error"]
            .iter()
            .map(|n| get_field(vm, e, n).unwrap_or_default())
            .collect();
        let this = crate::frames::expose(vm, Value::Object(t));
        vm.call(&f, this, args)?
    } else {
        let this = crate::frames::expose(vm, Value::Object(t));
        vm.call(&f, this, vec![Value::Object(e)])?
    };
    let cancel_it =
        if is_error_event { matches!(ret, Value::Bool(true)) } else { matches!(ret, Value::Bool(false)) };
    if cancel_it {
        cancel(vm, e);
    }
    Ok(())
}

/// A content attribute changed: `on…` attributes set the handler's source (HTML §8.1.8.1
/// "attribute change steps").
pub fn attribute_changed(vm: &mut Vm, h: &Host, n: NodeRef, name: &str) -> JsResult<()> {
    let name = name.to_ascii_lowercase();
    if !name.starts_with("on")
        || !(HANDLERS.contains(&name.as_str()) || WINDOW_HANDLERS.contains(&name.as_str()))
    {
        return Ok(());
    }
    let src = with_doc(vm, h, n.doc, |d| d.attr(n.id, &name).map(str::to_string))?;
    let el = wrap(vm, h, n)?;
    let Some(t) = handler_target(vm, h, &el, &name)? else { return Ok(()) };
    let v = match src {
        // HTML §8.1.8.1: a policy may refuse it.
        Some(s) if crate::violation::blocks_handler(vm, h, n, &name, &s) => return Ok(()),
        Some(s) => js(&s),
        None => Value::Null,
    };
    set_handler(vm, h, t, &name, v);
    Ok(())
}

/// Register the handlers of `on…` attributes an element got from the parser.
pub fn parsed_attributes(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let names: Vec<String> = with_doc(vm, h, n.doc, |d| {
        d.element(n.id)
            .map(|e| e.attrs.iter().filter(|a| a.name.starts_with("on")).map(|a| a.name.clone()).collect())
    })?
    .unwrap_or_default();
    for name in names {
        if !crate::violation::handler_seen(vm, h, n, &name)? {
            attribute_changed(vm, h, n, &name)?;
        }
    }
    Ok(())
}

// ---- firing ----

/// Fire an event named `ty` at `target` (HTML §8.1.7.1 "fire an event").
pub fn fire(
    vm: &mut Vm,
    h: &Host,
    target: Value,
    ty: &str,
    bubbles: bool,
    cancelable: bool,
) -> JsResult<bool> {
    let mut f = INITIALIZED | TRUSTED;
    if bubbles {
        f |= BUBBLES;
    }
    if cancelable {
        f |= CANCELABLE;
    }
    let e = new_event(vm, h, C::Event, None, ty, f);
    dispatch(vm, h, e, target)
}

/// HTML §7.2.6.4 "fire a page transition event" named `ty` at window `h`, whose page doesn't
/// come from or go to a back/forward cache (`persisted` is false).
pub fn fire_page_transition(vm: &mut Vm, h: &Host, ty: &str) {
    let e = trusted_event(vm, h, C::PageTransitionEvent, ty, true, true);
    dispatch_at_window(vm, h, e);
}

/// Fire an event named `ty` at window `h`, with the legacy target override flag set: its
/// `target` is the document (`load`, HTML §13.2.7 "the end", and `unload`, §7.5.9).
pub fn fire_at_window(vm: &mut Vm, h: &Host, ty: &str) {
    let e = new_event(vm, h, C::Event, None, ty, INITIALIZED | TRUSTED);
    dispatch_at_window(vm, h, e);
}

fn dispatch_at_window(vm: &mut Vm, h: &Host, e: ObjRef) {
    let Some(w) = h.window.get() else { return };
    flag_on(vm, e, TARGET_OVERRIDE, true);
    if let Err(err) = dispatch(vm, h, e, Value::Object(w)) {
        report_exception(vm, err);
    }
}

/// Fire an event named `ty` that bubbles and is composed (Fullscreen §2 "run the
/// fullscreen steps").
pub fn fire_composed(vm: &mut Vm, h: &Host, target: Value, ty: &str) -> JsResult<bool> {
    let e = new_event(vm, h, C::Event, None, ty, INITIALIZED | TRUSTED | BUBBLES | COMPOSED);
    dispatch(vm, h, e, target)
}

/// A trusted UI event (from real input) of interface `class`, with its init fields set to
/// their defaults and `view` to the window.
/// HTML "fire an event" without the composed flag (a trusted event that a shadow root's
/// boundary stops).
pub fn uncomposed(vm: &mut Vm, e: ObjRef) {
    flag_on(vm, e, COMPOSED, false);
}

pub fn trusted_event(vm: &mut Vm, h: &Host, class: C, ty: &str, bubbles: bool, cancelable: bool) -> ObjRef {
    let mut f = INITIALIZED | TRUSTED | COMPOSED;
    if bubbles {
        f |= BUBBLES;
    }
    if cancelable {
        f |= CANCELABLE;
    }
    let e = new_event(vm, h, class, None, ty, f);
    for (name, _, d) in init_fields(class) {
        set_field(vm, e, name, d);
    }
    if let Some(w) = h.window.get() {
        if class != C::Event {
            let view = crate::frames::expose(vm, Value::Object(w));
            set_field(vm, e, "view", view);
        }
    }
    e
}

/// Whether event `ty` of real input is a click on a disabled form control of window `h`'s
/// document, which isn't dispatched (HTML §4.10.19.5).
pub fn click_is_lost(h: &Host, ty: &str, target: Option<bb_dom::NodeId>) -> bool {
    let docs = h.docs.borrow();
    let doc = docs.get(h.main() as usize);
    ty == "click" && doc.zip(target).is_some_and(|(d, n)| crate::forms::is_disabled_control(d, n))
}

/// `__bbTestDriver(target, type, init)` (only when `Embedder::test_driver`): dispatch a
/// trusted event of the interface its type belongs to (UI Events, Pointer Events) at an
/// element, a document or a window, as real input would, with `init`'s fields; user
/// activation follows activation-triggering events (HTML §6.4.3). Returns whether no
/// listener canceled it.
pub fn test_driver_dispatch(vm: &mut Vm, c: NativeCall) -> R {
    let target = vm.unwrap_window_proxy(&c.arg(0));
    let ty = rstr(vm, &c.arg(1))?;
    let init = c.arg(2);
    if ty == "wheel" {
        let h = host(vm)?;
        return crate::wheel::driver(vm, &h, &init);
    }
    if ty == ":pointer" {
        let h = host(vm)?;
        return crate::pointer::driver(vm, &h, &init);
    }
    let class = match ty.as_str() {
        // (Of a key: the mouse's come from `pointer.rs`.)
        "click" => C::PointerEvent,
        "keydown" | "keyup" | "keypress" => C::KeyboardEvent,
        "input" | "beforeinput" => C::InputEvent,
        "focus" | "blur" | "focusin" | "focusout" => C::FocusEvent,
        _ => C::Event,
    };
    // The event belongs to the target's window (a same-origin frame's or popup's node can
    // be the target of the driver of another window).
    let own = match &target {
        Value::Object(o) => vm.host_realm(*o).or_else(|| vm.global_realm(*o)),
        _ => None,
    };
    if let Some(realm) = own.filter(|&r| r != vm.cur_realm) {
        return vm
            .try_in_realm(realm, |vm| test_driver_dispatch(vm, c))
            .unwrap_or_else(|| vm.type_error("the target's window is gone"));
    }
    let h = host(vm)?;
    // Input at a frame's container lands in the frame's document, as hit testing would send
    // it there: at its body (or root element).
    if let Some(n) = node_of(vm, &target) {
        let child = crate::frames::children(&h).into_iter().find(|(c, _)| n.doc == h.main() && *c == n.id);
        if let Some((_, child)) = child {
            let inner = {
                let docs = child.docs.borrow();
                let d = &docs[child.main() as usize];
                d.body().or_else(|| d.document_element()).unwrap_or(bb_dom::Document::ROOT)
            };
            let realm = child.frames.borrow().realm;
            return vm
                .try_in_realm(realm, |vm| {
                    let inner = wrap(vm, &child, NodeRef { doc: child.main(), id: inner })?;
                    let mut args = c.args.clone();
                    args[0] = inner;
                    test_driver_dispatch(vm, NativeCall { args, ..c })
                })
                .unwrap_or_else(|| vm.type_error("the frame's window is gone"));
        }
    }
    let flag = |vm: &mut Vm, name: &'static str| -> JsResult<bool> {
        let v = dict_get(vm, &init, name)?;
        Ok(vm.to_boolean(&v))
    };
    let (bubbles, cancelable) = (flag(vm, "bubbles")?, flag(vm, "cancelable")?);
    let mut fields = Vec::new();
    for (name, _, _) in init_fields(class) {
        let v = dict_get(vm, &init, name)?;
        if !v.is_undefined() {
            fields.push((name, v));
        }
    }
    let text = |vm: &mut Vm, name: &'static str| -> JsResult<Option<String>> {
        match dict_get(vm, &init, name)? {
            Value::String(s) => Ok(Some(bb_js::vm::to_rust(&s))),
            _ => Ok(None),
        }
    };
    let (key, pointer) = (text(vm, "key")?, text(vm, "pointerType")?);
    if crate::auxiliary::triggers_activation(&ty, key.as_deref(), pointer.as_deref()) {
        crate::auxiliary::notify(&h);
    }
    let e = trusted_event(vm, &h, class, &ty, bubbles, cancelable);
    for (name, v) in fields {
        set_field(vm, e, name, v);
    }
    let target_node = node_of(vm, &target).filter(|n| n.doc == h.main()).map(|n| n.id);
    crate::popover::pointer_event(vm, &h, &ty, target_node, e)?;
    if click_is_lost(&h, &ty, target_node) {
        return Ok(Value::Bool(false));
    }
    let r = dispatch(vm, &h, e, target)?;
    crate::popover::input_event(vm, &h, &ty, key.as_deref(), target_node, r)?;
    crate::fullscreen::key_event(vm, &h, &ty, key.as_deref())?;
    // The runner is the browser here: an uncanceled Tab moves focus (Shift+Tab backwards).
    if ty == "keydown" && key.as_deref() == Some("Tab") && r {
        let shift = flag(vm, "shiftKey")?;
        crate::focus::sequential_navigation(vm, &h, !shift)?;
    }
    Ok(Value::Bool(r))
}

/// The click `e` of a label is one of its control `n` as well (HTML §4.10.4), of the same pointer.
/// Returns whether that wasn't canceled.
pub fn forward_click(vm: &mut Vm, h: &Host, e: ObjRef, n: NodeRef) -> JsResult<bool> {
    let trust = flags(vm, e) & TRUSTED;
    let f = INITIALIZED | BUBBLES | CANCELABLE | COMPOSED | trust;
    let click = new_event(vm, h, C::PointerEvent, None, "click", f);
    // (A script's click can be a MouseEvent, which has fewer fields.)
    for (name, _, d) in init_fields(C::PointerEvent) {
        let v = get_field(vm, e, name).filter(|_| name != "relatedTarget").unwrap_or(match name {
            "pointerId" => Value::Number(-1.0),
            _ => d,
        });
        set_field(vm, click, name, v);
    }
    if let Some(w) = h.window.get() {
        let view = crate::frames::expose(vm, Value::Object(w));
        set_field(vm, click, "view", view);
    }
    let t = wrap(vm, h, n)?;
    dispatch(vm, h, click, t)
}

/// HTML §6.5.2 "fire a synthetic pointer event" `click` at `n`, of no pointer (Pointer Events
/// §4.2.12.1): `trusted` if it is the user who clicks, in another way than with a pointer.
pub fn fire_synthetic_click(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    trusted: bool,
    keys: crate::pointer::Keys,
) -> JsResult<()> {
    let trust = if trusted { TRUSTED } else { 0 };
    let f = INITIALIZED | BUBBLES | CANCELABLE | COMPOSED | trust;
    let e = new_event(vm, h, C::PointerEvent, None, "click", f);
    for (name, _, d) in init_fields(C::PointerEvent) {
        set_field(vm, e, name, d);
    }
    set_field(vm, e, "pointerId", Value::Number(-1.0));
    keys.tell(vm, e);
    if let Some(w) = h.window.get() {
        let view = crate::frames::expose(vm, Value::Object(w));
        set_field(vm, e, "view", view);
    }
    let t = wrap(vm, h, n)?;
    dispatch(vm, h, e, t)?;
    Ok(())
}

/// HTML §8.1.4.6 "report an exception": an ErrorEvent at the window; if nothing cancels
/// it, the error is logged.
pub fn report_exception(vm: &mut Vm, err: Value) {
    let msg = vm.describe(&err);
    let Ok(h) = host(vm) else { return };
    // HTML "report an exception" step 4: a global in error reporting mode (an exception
    // thrown by its own error handler) doesn't get the event again; the exception is not
    // handled, so a worker's goes on to its Worker object.
    let nested = h.reporting.get();
    if !nested {
        h.reporting.set(true);
    }
    let mut handled = false;
    if let Some(w) = h.window.get().filter(|_| !nested) {
        let e = new_event(vm, &h, C::ErrorEvent, None, "error", INITIALIZED | TRUSTED | CANCELABLE);
        set_error(vm, &h, e, &err);
        handled = matches!(dispatch(vm, &h, e, Value::Object(w)), Ok(false));
    }
    if !nested {
        h.reporting.set(false);
    }
    if !handled {
        log::info!("uncaught exception: {msg}");
        h.console.borrow_mut().push(format!("Uncaught {msg}"));
        // In a worker, an exception its own handlers didn't take goes to the Worker object.
        crate::worker::unhandled_error(&h, &msg);
        h.errors.borrow_mut().push(msg);
    }
}

// ---- unhandled promise rejections (HTML §8.1.4.7) ----

/// At most this many outstanding rejected promises are kept for `rejectionhandled`.
const MAX_OUTSTANDING_REJECTIONS: usize = 10_000;

/// HostPromiseRejectionTracker's calls since the last checkpoint, then "notify about
/// rejected promises": a task fires `unhandledrejection` for each newly rejected promise
/// that still has no handler.
pub fn track_rejections(vm: &mut Vm, h: &Rc<Host>) {
    let log = vm.promise_rejections.as_mut().map(std::mem::take).unwrap_or_default();
    for (p, rejected) in log {
        if rejected {
            h.rejections_pending.borrow_mut().push(p);
            continue;
        }
        // "handle": a promise not yet notified about is simply dropped from the list.
        let mut pending = h.rejections_pending.borrow_mut();
        if let Some(i) = pending.iter().position(|x| *x == p) {
            pending.remove(i);
            continue;
        }
        drop(pending);
        let mut outstanding = h.rejections_outstanding.borrow_mut();
        let Some(i) = outstanding.iter().position(|x| *x == p) else { continue };
        outstanding.remove(i);
        drop(outstanding);
        let f = bb_js::vm::realm::native_with(vm, "", 1, fire_rejection_handled, false, Vec::new());
        h.tasks.borrow_mut().push_back(crate::host::Task::Call(
            Value::Object(f),
            Value::Undefined,
            vec![Value::Object(p)],
        ));
    }
    let list = std::mem::take(&mut *h.rejections_pending.borrow_mut());
    if list.is_empty() {
        return;
    }
    let f = bb_js::vm::realm::native_with(vm, "", 1, notify_rejections, false, Vec::new());
    let promises = list.into_iter().map(Value::Object).collect();
    let arr = vm.new_array(promises);
    h.tasks.borrow_mut().push_back(crate::host::Task::Call(
        Value::Object(f),
        Value::Undefined,
        vec![Value::Object(arr)],
    ));
}

fn rejection_event(vm: &mut Vm, h: &Host, ty: &str, p: ObjRef, cancelable: bool) -> ObjRef {
    let flags = INITIALIZED | TRUSTED | if cancelable { CANCELABLE } else { 0 };
    let e = new_event(vm, h, C::PromiseRejectionEvent, None, ty, flags);
    let reason = match vm.promise_result(&Value::Object(p)) {
        Some(Err(r)) => r,
        _ => Value::Undefined,
    };
    set_field(vm, e, "promise", Value::Object(p));
    set_field(vm, e, "reason", reason);
    e
}

/// The task of "notify about rejected promises" (step 2).
fn notify_rejections(vm: &mut Vm, c: NativeCall) -> R {
    let h = host(vm)?;
    let Value::Object(arr) = c.arg(0) else { return Ok(Value::Undefined) };
    let promises = crate::host::sequence(vm, &Value::Object(arr))?;
    for p in promises {
        let Value::Object(p) = p else { continue };
        if vm.promise_is_handled(p) {
            continue;
        }
        let Some(g) = h.window.get() else { continue };
        let e = rejection_event(vm, &h, "unhandledrejection", p, true);
        let not_handled = !matches!(dispatch(vm, &h, e, Value::Object(g)), Ok(false));
        if not_handled {
            let reason = match vm.promise_result(&Value::Object(p)) {
                Some(Err(r)) => vm.describe(&r),
                _ => String::new(),
            };
            h.console.borrow_mut().push(format!("Uncaught (in promise) {reason}"));
        }
        if !vm.promise_is_handled(p) {
            let mut outstanding = h.rejections_outstanding.borrow_mut();
            if outstanding.len() >= MAX_OUTSTANDING_REJECTIONS {
                outstanding.pop_front();
            }
            outstanding.push_back(p);
        }
    }
    Ok(Value::Undefined)
}

/// The task the "handle" operation queues for an outstanding rejected promise.
fn fire_rejection_handled(vm: &mut Vm, c: NativeCall) -> R {
    let h = host(vm)?;
    let (Value::Object(p), Some(g)) = (c.arg(0), h.window.get()) else { return Ok(Value::Undefined) };
    let e = rejection_event(vm, &h, "rejectionhandled", p, false);
    let _ = dispatch(vm, &h, e, Value::Object(g));
    Ok(Value::Undefined)
}

pub fn setup_promise_rejection_event(vm: &mut Vm, proto: ObjRef) {
    define_fields(vm, proto, C::PromiseRejectionEvent, &[]);
}
