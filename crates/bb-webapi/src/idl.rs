//! Defining WebIDL members (WebIDL §3.7.4–3.7.6): operations, attributes and constants
//! are all enumerable, unlike ECMAScript built-ins.

use bb_js::vm::heap::{NativeCall, NativeFn, ObjRef, Prop, Slot};
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};

/// A regular operation: writable, enumerable, configurable.
pub fn op(vm: &mut Vm, on: ObjRef, name: &str, len: u32, f: NativeFn) -> ObjRef {
    let m = realm::native(vm, name, len, f);
    // WebIDL §3.7.6: `len` is the shortest overload's argument count; fewer is a TypeError
    // (a promise-returning operation rejects with it instead, so those check for themselves).
    if crate::promise_ops::PROMISE_OPS.binary_search(&name).is_err() {
        realm::set_min_args(vm, m, len);
    }
    vm.heap.obj_mut(on).props.insert(
        PropKey::named(name),
        Prop { slot: Slot::Data(Value::Object(m)), writable: true, enumerable: true, configurable: true },
    );
    m
}

/// WebIDL's overload resolution algorithm: an operation called with fewer arguments than
/// its shortest overload takes throws a TypeError (before converting any of them).
/// WebIDL §3.7.6 for an operation returning a promise: a `this` of the wrong type gives a
/// promise rejected with a TypeError rather than a thrown one.
pub fn rejected_this(vm: &mut Vm, iface: &str) -> JsResult<Value> {
    let p = vm.new_promise(None);
    let (_, reject) = vm.create_resolving_functions(p);
    let e = vm.error(bb_js::vm::ErrorKind::Type, &format!("Illegal invocation: not a {iface}"));
    vm.call(&reject, Value::Undefined, vec![e])?;
    Ok(Value::Object(p))
}

pub fn require(vm: &mut Vm, c: &NativeCall, n: usize) -> JsResult<()> {
    if c.args.len() < n {
        let s = if n == 1 { "" } else { "s" };
        return vm.type_error(&format!("{n} argument{s} required, but only {} present", c.args.len()));
    }
    Ok(())
}

/// WebIDL §3.7.7 default toJSON: `name` as an enumerable data property of the result
/// (CreateDataProperty).
pub fn json_field(vm: &mut Vm, o: ObjRef, name: &str, v: Value) -> JsResult<()> {
    vm.create_data_property_or_throw(o, PropKey::named(name), v)
}

/// WebIDL §3.7 [Unscopable]: a null-prototype object of enumerable boolean entries.
pub fn unscopable(vm: &mut Vm, on: ObjRef, name: &str) {
    let key = PropKey::Sym(vm.realm.sym_unscopables.clone());
    let object = match vm.heap.obj(on).props.get(&key).map(|prop| &prop.slot) {
        Some(Slot::Data(Value::Object(object))) => *object,
        _ => {
            let object = vm.new_object_with_proto(None);
            vm.heap.obj_mut(on).props.insert(key, Prop::data(Value::Object(object), false, false, true));
            object
        }
    };
    vm.heap
        .obj_mut(object)
        .props
        .insert(PropKey::named(name), Prop::data(Value::Bool(true), true, true, true));
}

/// An attribute with a getter and an optional setter (read-only without one).
pub fn attr(vm: &mut Vm, on: ObjRef, name: &str, get: NativeFn, set: Option<NativeFn>) {
    let g = realm::native(vm, &format!("get {name}"), 0, get);
    let s = set.map(|f| realm::native(vm, &format!("set {name}"), 1, f));
    vm.heap.obj_mut(on).props.insert(
        PropKey::named(name),
        Prop { slot: Slot::Accessor(Some(g), s), writable: false, enumerable: true, configurable: true },
    );
}

/// An attribute whose getter and setter carry `data` in their slots (reflected attributes).
pub fn attr_with(
    vm: &mut Vm,
    on: ObjRef,
    name: &str,
    get: NativeFn,
    set: Option<NativeFn>,
    data: Vec<Value>,
) {
    let g = realm::native_with(vm, &format!("get {name}"), 0, get, false, data.clone());
    let s = set.map(|f| realm::native_with(vm, &format!("set {name}"), 1, f, false, data));
    vm.heap.obj_mut(on).props.insert(
        PropKey::named(name),
        Prop { slot: Slot::Accessor(Some(g), s), writable: false, enumerable: true, configurable: true },
    );
}

/// A constant: read-only, enumerable, not configurable.
pub fn constant(vm: &mut Vm, on: ObjRef, name: &str, v: Value) {
    vm.heap.obj_mut(on).props.insert(
        PropKey::named(name),
        Prop { slot: Slot::Data(v), writable: false, enumerable: true, configurable: false },
    );
}

/// The data slots of the native function being called.
pub fn callee_slots(vm: &Vm, callee: ObjRef) -> Vec<Value> {
    match &vm.heap.obj(callee).kind {
        bb_js::vm::heap::Kind::Native(n) => n.slots.clone(),
        _ => Vec::new(),
    }
}
