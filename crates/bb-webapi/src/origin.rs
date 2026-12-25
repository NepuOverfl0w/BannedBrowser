//! The Origin interface (HTML §7.1.1.2): an origin as an object, opaque ones too, which can
//! be compared but not serialized. `Origin.from()` takes one out of a URL string or an object
//! that has one ("extract an origin").

use bb_js::vm::heap::{Kind, NativeCall, ObjRef};
use bb_js::vm::{to_rust, PropKey};
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::frames::FrameOrigin;
use crate::host::{host, js, node_of, this_of, with_doc, Host};
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// The name of the event field with a MessageEvent's origin (scripts can't read it: a
/// constructed event has none).
pub const EVENT_ORIGIN: &str = "\0origin";

fn new_origin(vm: &mut Vm, h: &Host, proto: Option<ObjRef>, origin: &FrameOrigin) -> Value {
    let proto = proto.unwrap_or_else(|| h.proto(C::Origin));
    let o = vm.new_host_object(Some(proto), C::Origin as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js(&origin.unique())];
    }
    Value::Object(o)
}

/// new Origin(): a unique opaque origin.
pub fn ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Origin requires 'new'") };
    let h = host(vm)?;
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => Some(p),
        _ => None,
    };
    Ok(new_origin(vm, &h, proto, &FrameOrigin::opaque()))
}

/// The origin of Origin object `v` (whose brand is checked).
fn this_origin(vm: &mut Vm, v: &Value) -> JsResult<FrameOrigin> {
    this_of(vm, v, C::Origin)?;
    let slot = match v {
        Value::Object(o) => vm.host_obj_mut(*o).and_then(|h| h.slots.first().cloned()),
        _ => None,
    };
    match slot {
        Some(Value::String(s)) => {
            Ok(FrameOrigin::from_unique(&to_rust(&s)).unwrap_or_else(FrameOrigin::opaque))
        }
        _ => Ok(FrameOrigin::opaque()),
    }
}

/// "Extract an origin" from a platform object, if it has one this realm may see.
fn extract(vm: &mut Vm, h: &Host, v: &Value) -> JsResult<Option<FrameOrigin>> {
    let Value::Object(o) = v else { return Ok(None) };
    if let Some((class, _)) = vm.host_data(v) {
        if class == C::Origin as u32 {
            return this_origin(vm, v).map(Some);
        }
        if class == C::URL as u32 {
            return Ok(Some(FrameOrigin::of_url(&crate::url::url_of(vm, *o)?)));
        }
        if class == C::MessageEvent as u32 || class == C::ExtendableMessageEvent as u32 {
            return Ok(match crate::events::get_field(vm, *o, EVENT_ORIGIN) {
                Some(Value::String(s)) => FrameOrigin::from_unique(&to_rust(&s)),
                _ => None,
            });
        }
        if let Some(n) = node_of(vm, v) {
            let links = with_doc(vm, h, n.doc, |d| crate::html::is_hyperlink(d, n.id))?;
            let url = if links { crate::html::link_url(vm, h, n)?.0 } else { None };
            return Ok(url.map(|u| FrameOrigin::of_url(&u)));
        }
    }
    // A Window or a worker's global object, same origin with this one.
    let window = match &vm.heap.obj(*o).kind {
        Kind::Proxy(d) => d.window.and_then(crate::frames::window_of_nav),
        _ => vm.global_realm(*o).and_then(|r| vm.realm_host::<Host>(r)),
    };
    let origin = window.map(|w| crate::frames::origin(&w));
    Ok(origin.filter(|o| o.same(&crate::frames::origin(h))))
}

fn from(vm: &mut Vm, c: NativeCall) -> R {
    let h = host(vm)?;
    let v = c.arg(0);
    let origin = match &v {
        Value::String(s) => Url::parse(&to_rust(s)).ok().map(|u| FrameOrigin::of_url(&u)),
        _ => extract(vm, &h, &v)?,
    };
    match origin {
        Some(o) => Ok(new_origin(vm, &h, None, &o)),
        None => vm.type_error("the value has no origin"),
    }
}

/// This and the argument's origins.
fn both(vm: &mut Vm, c: &NativeCall) -> JsResult<(FrameOrigin, FrameOrigin)> {
    let a = this_origin(vm, &c.this)?;
    let b = this_origin(vm, &c.arg(0))?;
    Ok((a, b))
}

pub fn setup(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    op(vm, ctor, "from", 1, from);
    attr(
        vm,
        proto,
        "opaque",
        |vm, c| Ok(Value::Bool(matches!(this_origin(vm, &c.this)?, FrameOrigin::Opaque(_)))),
        None,
    );
    op(vm, proto, "isSameOrigin", 1, |vm, c| {
        let (a, b) = both(vm, &c)?;
        Ok(Value::Bool(a.same(&b)))
    });
    // HTML §7.1.1 "same site": schemeful, by registrable domain.
    op(vm, proto, "isSameSite", 1, |vm, c| {
        let (a, b) = both(vm, &c)?;
        let same = match (&a, &b) {
            (FrameOrigin::Tuple(x), FrameOrigin::Tuple(y)) => {
                let url = |o: &bb_url::Origin| Url::parse(&o.serialize()).ok();
                a.same(&b)
                    || match (url(x), url(y)) {
                        (Some(x), Some(y)) => host(vm)?.embedder.same_site(&x, &y),
                        _ => false,
                    }
            }
            _ => a.same(&b),
        };
        Ok(Value::Bool(same))
    });
}
