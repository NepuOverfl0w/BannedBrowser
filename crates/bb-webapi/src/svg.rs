//! SVG 2's `a` element (§16.2) and the animated strings its attributes are, and MathML
//! Core's `a` (§2.2.2): the links of the two embedded languages.

use bb_dom::Namespace;
use bb_js::vm::heap::ObjRef;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::{host, js, rstr, this_node, this_of, with_doc, Host, NodeRef};
use crate::html::{reflect, Reflect};
use crate::idl::{attr, attr_with, callee_slots};
use crate::trusted_types::Input;

/// An attribute that is an SVGAnimatedString: the same object each time.
fn animated(vm: &mut Vm, proto: ObjRef, name: &'static str) {
    attr_with(
        vm,
        proto,
        name,
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::SVGElement)?;
            let name = match callee_slots(vm, c.callee).first() {
                Some(v) => rstr(vm, v)?,
                None => String::new(),
            };
            let key = (n.pack(), name);
            if let Some(&o) = h.internals.borrow().animated.get(&key) {
                return Ok(Value::Object(o));
            }
            let o = vm.new_host_object(
                Some(h.proto(C::SVGAnimatedString)),
                C::SVGAnimatedString as u32,
                key.0,
                false,
            );
            if let Some(ho) = vm.host_obj_mut(o) {
                ho.slots = vec![js(&key.1)];
            }
            h.internals.borrow_mut().animated.insert(key, o);
            Ok(Value::Object(o))
        },
        None,
        vec![js(name)],
    );
}

/// The content attribute an SVGAnimatedString stands for: `href`'s is `xlink:href` when
/// that is there and `href` isn't (SVG 2 §16.1.2).
fn attribute(vm: &mut Vm, this: &Value) -> JsResult<(std::rc::Rc<Host>, NodeRef, String, Namespace)> {
    let (_, id) = this_of(vm, this, C::SVGAnimatedString)?;
    let n = NodeRef::unpack(id);
    let name = match this {
        Value::Object(o) => vm.host_obj_mut(*o).and_then(|h| h.slots.first().cloned()),
        _ => None,
    }
    .unwrap_or_default();
    let name = rstr(vm, &name)?;
    let h = host(vm)?;
    let ns = with_doc(vm, &h, n.doc, |d| {
        let has = |ns| d.element(n.id).is_some_and(|e| e.attr_ns(ns, &name).is_some());
        let xlink = name == "href" && !has(Namespace::None) && has(Namespace::XLink);
        if xlink {
            Namespace::XLink
        } else {
            Namespace::None
        }
    })?;
    Ok((h, n, name, ns))
}

/// SVGAnimatedString (SVG 2 §4.6.1). Nothing animates, so `animVal` is `baseVal`.
pub fn setup_animated_string(vm: &mut Vm, proto: ObjRef) {
    let get: bb_js::vm::heap::NativeFn = |vm, c| {
        let (h, n, name, ns) = attribute(vm, &c.this)?;
        let v = with_doc(vm, &h, n.doc, |d| {
            d.element(n.id).and_then(|e| e.attr_ns(ns, &name)).unwrap_or_default().to_string()
        })?;
        Ok(js(&v))
    };
    attr(
        vm,
        proto,
        "baseVal",
        get,
        Some(|vm, c| {
            let v = Input::from(vm, &c.arg(0))?;
            let (h, n, name, ns) = attribute(vm, &c.this)?;
            let v = crate::trusted_types::compliant_attribute(vm, &h, n, ns, &name, &v)?;
            crate::mutation::set_attr(vm, &h, n, ns, None, &name, &v)?;
            Ok(Value::Undefined)
        }),
    );
    attr(vm, proto, "animVal", get, None);
}

/// SVGAElement.
pub fn setup_a(vm: &mut Vm, proto: ObjRef) {
    animated(vm, proto, "href");
    animated(vm, proto, "target");
    crate::html::setup_hyperlink_utils(vm, proto);
    crate::collections::setup_rel_list(vm, proto);
    for (idl, content) in [("download", "download"), ("ping", "ping"), ("rel", "rel")] {
        reflect(vm, proto, idl, content, Reflect::Str);
    }
    let policy = Reflect::Enum(crate::html::enums::REFERRER_POLICY);
    reflect(vm, proto, "referrerPolicy", "referrerpolicy", policy);
}

/// MathMLAnchorElement.
pub fn setup_math_a(vm: &mut Vm, proto: ObjRef) {
    crate::html::setup_href(vm, proto);
    crate::html::setup_hyperlink_utils(vm, proto);
    reflect(vm, proto, "target", "target", Reflect::Str);
}
