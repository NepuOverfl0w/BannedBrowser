//! DOMException (WebIDL §3.14.1): a platform object whose slots hold its name and message;
//! and QuotaExceededError (WebIDL §3.14.3), which derives from it, with its quota and
//! requested values after them.

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::{host, js, rstr, this_of};
use crate::idl;

/// The legacy codes (WebIDL §3.14.2 table).
const CODES: &[(&str, u16, &str)] = &[
    ("IndexSizeError", 1, "INDEX_SIZE_ERR"),
    ("", 2, "DOMSTRING_SIZE_ERR"),
    ("HierarchyRequestError", 3, "HIERARCHY_REQUEST_ERR"),
    ("WrongDocumentError", 4, "WRONG_DOCUMENT_ERR"),
    ("InvalidCharacterError", 5, "INVALID_CHARACTER_ERR"),
    ("", 6, "NO_DATA_ALLOWED_ERR"),
    ("NoModificationAllowedError", 7, "NO_MODIFICATION_ALLOWED_ERR"),
    ("NotFoundError", 8, "NOT_FOUND_ERR"),
    ("NotSupportedError", 9, "NOT_SUPPORTED_ERR"),
    ("InUseAttributeError", 10, "INUSE_ATTRIBUTE_ERR"),
    ("InvalidStateError", 11, "INVALID_STATE_ERR"),
    ("SyntaxError", 12, "SYNTAX_ERR"),
    ("InvalidModificationError", 13, "INVALID_MODIFICATION_ERR"),
    ("NamespaceError", 14, "NAMESPACE_ERR"),
    ("InvalidAccessError", 15, "INVALID_ACCESS_ERR"),
    ("", 16, "VALIDATION_ERR"),
    ("TypeMismatchError", 17, "TYPE_MISMATCH_ERR"),
    ("SecurityError", 18, "SECURITY_ERR"),
    ("NetworkError", 19, "NETWORK_ERR"),
    ("AbortError", 20, "ABORT_ERR"),
    ("URLMismatchError", 21, "URL_MISMATCH_ERR"),
    ("QuotaExceededError", 22, "QUOTA_EXCEEDED_ERR"),
    ("TimeoutError", 23, "TIMEOUT_ERR"),
    ("InvalidNodeTypeError", 24, "INVALID_NODE_TYPE_ERR"),
    ("DataCloneError", 25, "DATA_CLONE_ERR"),
];

/// A new DOMException (a QuotaExceededError for that name).
pub fn make(vm: &mut Vm, name: &str, msg: &str) -> Value {
    if name == "QuotaExceededError" {
        return make_quota(vm, msg, None, None);
    }
    let proto = match host(vm) {
        Ok(h) => h.proto(C::DOMException),
        Err(_) => return Value::str(msg),
    };
    let o = vm.new_host_object(Some(proto), C::DOMException as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js(name), js(msg)];
    }
    capture_stack(vm, o);
    Value::Object(o)
}

/// A new QuotaExceededError.
pub fn make_quota(vm: &mut Vm, msg: &str, quota: Option<f64>, requested: Option<f64>) -> Value {
    match host(vm) {
        Ok(h) => new_quota(vm, h.proto(C::QuotaExceededError), msg, quota, requested),
        Err(_) => Value::str(msg),
    }
}

fn new_quota(vm: &mut Vm, proto: ObjRef, msg: &str, quota: Option<f64>, requested: Option<f64>) -> Value {
    let o = vm.new_host_object(Some(proto), C::QuotaExceededError as u32, 0, false);
    let number = |n: Option<f64>| n.map_or(Value::Null, Value::Number);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js("QuotaExceededError"), js(msg), number(quota), number(requested)];
    }
    capture_stack(vm, o);
    Value::Object(o)
}

/// `new QuotaExceededError(message, { quota, requested })`.
pub fn quota_ctor(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let Some(nt) = c.new_target else { return vm.type_error("QuotaExceededError requires 'new'") };
    let msg = match c.arg(0) {
        Value::Undefined => String::new(),
        v => rstr(vm, &v)?,
    };
    let options = match c.arg(1) {
        Value::Object(o) => Some(o),
        v if v.is_nullish() => None,
        _ => return vm.type_error("the options must be an object"),
    };
    let mut values = [None, None];
    for (value, key) in values.iter_mut().zip(["quota", "requested"]) {
        let Some(o) = options else { break };
        let v = vm.get(o, &PropKey::lit(key))?;
        if matches!(v, Value::Undefined) {
            continue;
        }
        let n = vm.to_number(&v)?;
        if !n.is_finite() {
            return vm.type_error(&format!("{key} must be a finite number"));
        }
        if n < 0.0 {
            return Err(vm.error(bb_js::vm::ErrorKind::Range, &format!("{key} can't be negative")));
        }
        *value = Some(n);
    }
    let [quota, requested] = values;
    if let (Some(q), Some(r)) = (quota, requested) {
        if r < q {
            return Err(vm.error(bb_js::vm::ErrorKind::Range, "requested can't be less than quota"));
        }
    }
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => host(vm)?.proto(C::QuotaExceededError),
    };
    Ok(new_quota(vm, proto, &msg, quota, requested))
}

pub fn setup_quota(vm: &mut Vm, proto: ObjRef) {
    idl::attr(vm, proto, "quota", |vm, c| quota_slot(vm, &c.this, 2), None);
    idl::attr(vm, proto, "requested", |vm, c| quota_slot(vm, &c.this, 3), None);
}

fn quota_slot(vm: &mut Vm, this: &Value, i: usize) -> JsResult<Value> {
    this_of(vm, this, C::QuotaExceededError)?;
    slot(vm, this, i)
}

/// DOMExceptions carry a `stack` like errors (an own data property, as engines do).
fn capture_stack(vm: &mut Vm, o: ObjRef) {
    let e = vm.error(bb_js::vm::ErrorKind::Error, "");
    if let Value::Object(eo) = e {
        if let Ok(s) = vm.get(eo, &PropKey::lit("stack")) {
            realm::value(vm, o, "stack", s);
        }
    }
}

/// Throw a DOMException named `name`.
pub fn throw<T>(vm: &mut Vm, name: &str, msg: &str) -> JsResult<T> {
    Err(make(vm, name, msg))
}

pub fn ctor(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let Some(nt) = c.new_target else { return vm.type_error("DOMException requires 'new'") };
    let msg = match c.arg(0) {
        Value::Undefined => String::new(),
        v => rstr(vm, &v)?,
    };
    let name = match c.arg(1) {
        Value::Undefined => "Error".to_string(),
        v => rstr(vm, &v)?,
    };
    let h = host(vm)?;
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::DOMException),
    };
    let o = vm.new_host_object(Some(proto), C::DOMException as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js(&name), js(&msg)];
    }
    capture_stack(vm, o);
    Ok(Value::Object(o))
}

fn slot(vm: &mut Vm, this: &Value, i: usize) -> JsResult<Value> {
    this_of(vm, this, C::DOMException)?;
    let Value::Object(o) = this else { return vm.type_error("not a DOMException") };
    Ok(vm.host_obj(*o).and_then(|h| h.slots.get(i).cloned()).unwrap_or_default())
}

pub fn setup(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    idl::attr(vm, proto, "name", |vm, c| slot(vm, &c.this, 0), None);
    idl::attr(vm, proto, "message", |vm, c| slot(vm, &c.this, 1), None);
    idl::attr(
        vm,
        proto,
        "code",
        |vm, c| {
            let n = slot(vm, &c.this, 0)?;
            let n = rstr(vm, &n)?;
            let code = CODES.iter().find(|x| !x.0.is_empty() && x.0 == n).map_or(0, |x| x.1);
            Ok(Value::Number(code as f64))
        },
        None,
    );
    for &(_, code, cname) in CODES {
        idl::constant(vm, ctor, cname, Value::Number(code as f64));
        idl::constant(vm, proto, cname, Value::Number(code as f64));
    }
}
