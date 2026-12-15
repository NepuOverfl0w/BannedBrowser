//! The Streams Standard: ReadableStream, WritableStream, TransformStream, their readers,
//! writers and controllers, the queuing strategies, and TextEncoderStream/TextDecoderStream.
//! They are written in JavaScript (`streams.js`, after the standard's own abstract
//! operations) and installed in a global's realm the first time a script touches one of
//! their names, so pages that never use streams don't pay for them. The host uses a few of
//! the script's helpers: streams over byte chunks (bodies, `Blob.stream()`) and reading a
//! whole stream (a body that streamed).

use bb_js::vm::heap::{NativeCall, ObjRef, Prop, Slot};
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};

use crate::host::*;

type R = JsResult<Value>;

const SOURCE: &str = include_str!("streams.js");
// Private host class, outside class::C and following the reserved frame classes.
const TEXT_STREAM_DECODER: u32 = 0xffff_0005;

/// The global names the script defines, in its `classes` object.
pub const NAMES: [&str; 15] = [
    "ReadableStream",
    "ReadableStreamDefaultReader",
    "ReadableStreamDefaultController",
    "ReadableStreamBYOBReader",
    "ReadableByteStreamController",
    "ReadableStreamBYOBRequest",
    "WritableStream",
    "WritableStreamDefaultWriter",
    "WritableStreamDefaultController",
    "TransformStream",
    "TransformStreamDefaultController",
    "ByteLengthQueuingStrategy",
    "CountQueuingStrategy",
    "TextEncoderStream",
    "TextDecoderStream",
];

/// Put lazy accessors for the stream interfaces on global `g`: the first read installs the
/// script and turns them into the ordinary interface-object properties.
pub fn setup(vm: &mut Vm, g: ObjRef) {
    for (i, name) in NAMES.iter().enumerate() {
        let get = realm::native_with(vm, name, 0, lazy_get, false, vec![Value::Number(i as f64)]);
        let set = realm::native_with(vm, name, 1, lazy_set, false, vec![Value::Number(i as f64)]);
        vm.heap.obj_mut(g).props.insert(
            PropKey::named(name),
            Prop {
                slot: Slot::Accessor(Some(get), Some(set)),
                writable: false,
                enumerable: false,
                configurable: true,
            },
        );
    }
}

fn index(vm: &mut Vm, c: &NativeCall) -> usize {
    match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as usize,
        _ => 0,
    }
}

fn lazy_get(vm: &mut Vm, c: NativeCall) -> R {
    let i = index(vm, &c);
    let exports = install(vm)?;
    let classes = vm.get(exports, &PropKey::lit("classes"))?;
    let Value::Object(classes) = classes else { return vm.type_error("streams didn't install") };
    vm.get(classes, &PropKey::named(NAMES[i]))
}

fn lazy_set(vm: &mut Vm, c: NativeCall) -> R {
    let i = index(vm, &c);
    let g = vm.realm.global;
    vm.heap.obj_mut(g).props.insert(PropKey::named(NAMES[i]), Prop::data(c.arg(0), true, false, true));
    Ok(Value::Undefined)
}

/// Run the script in the current realm (once), define the interface objects on the global,
/// and return the script's exports.
pub fn install(vm: &mut Vm) -> JsResult<ObjRef> {
    let h = host(vm)?;
    if let Some(o) = h.misc.borrow().get("streams") {
        return Ok(*o);
    }
    let f = vm.run_script_at(SOURCE, Some("bb:streams.js"))?;
    let g = vm.realm.global;
    // Host-internal byte completion is not JS thenable resolution. Keep this
    // capability in the implementation closure, never on the public global.
    let fulfill = realm::native(vm, "", 2, |vm, call| {
        let Value::Object(promise) = call.arg(0) else { return vm.type_error("not a promise") };
        if !vm.is_promise(&Value::Object(promise)) {
            return vm.type_error("not a promise");
        }
        vm.fulfill_promise(promise, call.arg(1));
        Ok(Value::Undefined)
    });
    let exports = vm.call(&f, Value::Undefined, vec![Value::Object(g), Value::Object(fulfill)])?;
    let Value::Object(exports) = exports else { return vm.type_error("streams didn't install") };
    h.misc.borrow_mut().insert("streams", exports);
    let classes = vm.get(exports, &PropKey::lit("classes"))?;
    if let Value::Object(classes) = classes {
        for name in NAMES {
            // A script may have replaced the property already; keep its value then.
            let lazy = matches!(
                vm.heap.obj(g).props.get(&PropKey::named(name)).map(|p| &p.slot),
                Some(Slot::Accessor(..))
            );
            if lazy {
                let v = vm.get(classes, &PropKey::named(name))?;
                vm.heap.obj_mut(g).props.insert(PropKey::named(name), Prop::data(v, true, false, true));
            }
        }
    }
    Ok(exports)
}

/// One of the script's exported helpers.
pub fn helper(vm: &mut Vm, name: &'static str) -> R {
    let exports = install(vm)?;
    vm.get(exports, &PropKey::lit(name))
}

/// A ReadableStream of the given byte chunks (Uint8Arrays).
pub fn from_chunks(vm: &mut Vm, chunks: Vec<Vec<u8>>) -> R {
    let f = helper(vm, "fromChunks")?;
    let mut arrs = Vec::with_capacity(chunks.len());
    for c in chunks {
        arrs.push(crate::net::uint8_array(vm, c)?);
    }
    let list = vm.new_array(arrs);
    vm.call(&f, Value::Undefined, vec![Value::Object(list)])
}

/// A ReadableStream of `bytes` that then errors with a TypeError (a body that failed after
/// the response's head arrived).
pub fn erroring(vm: &mut Vm, bytes: Vec<u8>, message: &str) -> R {
    let f = helper(vm, "erroringChunks")?;
    let chunk = crate::net::uint8_array(vm, bytes)?;
    let list = vm.new_array(vec![chunk]);
    vm.call(&f, Value::Undefined, vec![Value::Object(list), crate::host::js(message)])
}

/// File API §3.3.5: a default stream of UTF-8 text, decoded on pull rather than
/// materializing the full text up front. Native decoder state carries partial
/// sequences/BOMs between chunks and is traced through the private callback.
pub fn text_from_chunks(vm: &mut Vm, chunks: Vec<Vec<u8>>) -> R {
    let function = helper(vm, "fromTextChunks")?;
    let mut arrays = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        arrays.push(crate::net::uint8_array(vm, chunk)?);
    }
    let chunks = vm.new_array(arrays);
    // A private, non-exotic host object; never returned to author code. The
    // decoder owns no managed values, so its native state needs no GC tracing.
    let state = vm.new_host_object(None, TEXT_STREAM_DECODER, 0, false);
    if let Some(object) = vm.host_obj_mut(state) {
        object.native = Some(Box::new(encoding_rs::UTF_8.new_decoder_with_bom_removal()));
    }
    let decode = realm::native_with(
        vm,
        "",
        2,
        |vm, call| {
            let bytes = match call.arg(0) {
                Value::Undefined => Vec::new(),
                value => match vm.buffer_source_bytes(&value) {
                    Some(bytes) => bytes,
                    None => return vm.type_error("invalid internal text-stream bytes"),
                },
            };
            let last = vm.to_boolean(&call.arg(1));
            let Some(Value::Object(state)) = crate::idl::callee_slots(vm, call.callee).first().cloned()
            else {
                return vm.type_error("missing internal text-stream decoder");
            };
            let Some(decoder) = vm
                .host_obj_mut(state)
                .and_then(|object| object.native.as_mut())
                .and_then(|state| state.downcast_mut::<encoding_rs::Decoder>())
            else {
                return vm.type_error("invalid internal text-stream decoder");
            };
            let Some(capacity) = decoder.max_utf8_buffer_length(bytes.len()) else {
                return vm.range_error("the decoded text-stream chunk is too large");
            };
            let mut text = String::with_capacity(capacity);
            let _ = decoder.decode_to_string(&bytes, &mut text, last);
            Ok(js(&text))
        },
        false,
        vec![Value::Object(state)],
    );
    vm.call(&function, Value::Undefined, vec![Value::Object(chunks), Value::Object(decode)])
}

/// A private helper from the realm owning this stream's actual internal slots.
/// Prototype inheritance alone does not establish a Streams interface brand.
fn stream_helper(vm: &mut Vm, stream: &Value, name: &str) -> JsResult<Option<Value>> {
    let h = host(vm)?;
    if !matches!(stream, Value::Object(_)) {
        return Ok(None);
    }
    let local = h.misc.borrow().get("streams").copied();
    let mut exports = Vec::new();
    if let Some(local) = local {
        exports.push(local);
    }
    for owner in crate::frames::family(&h) {
        if let Some(other) = owner.misc.borrow().get("streams").copied() {
            if Some(other) != local {
                exports.push(other);
            }
        }
    }
    for exports in exports {
        let check = vm.get(exports, &PropKey::lit("isStream"))?;
        let branded = vm.call(&check, Value::Undefined, vec![stream.clone()])?;
        if vm.to_boolean(&branded) {
            return vm.get(exports, &PropKey::named(name)).map(Some);
        }
    }
    Ok(None)
}

/// Whether `v` is a genuine ReadableStream in any live realm of this page
/// (without installing streams in realms that have not used them).
pub fn is_stream(vm: &mut Vm, v: &Value) -> JsResult<bool> {
    Ok(stream_helper(vm, v, "isStream")?.is_some())
}

fn required_stream_helper(vm: &mut Vm, stream: &Value, name: &str) -> JsResult<Value> {
    match stream_helper(vm, stream, name)? {
        Some(helper) => Ok(helper),
        None => vm.type_error("not a ReadableStream"),
    }
}

/// Whether a stream is locked or disturbed (a body that can no longer be read).
pub fn unusable(vm: &mut Vm, stream: &Value) -> JsResult<bool> {
    let f = required_stream_helper(vm, stream, "unusable")?;
    let r = vm.call(&f, Value::Undefined, vec![stream.clone()])?;
    Ok(vm.to_boolean(&r))
}

/// Whether a stream was read from (or canceled).
pub fn disturbed(vm: &mut Vm, stream: &Value) -> JsResult<bool> {
    let f = required_stream_helper(vm, stream, "disturbed")?;
    let r = vm.call(&f, Value::Undefined, vec![stream.clone()])?;
    Ok(vm.to_boolean(&r))
}

/// Fetch §5.1 "clone a body": the stream teed, as (this body's new stream, the clone's).
pub fn tee_body(vm: &mut Vm, stream: &Value) -> JsResult<(Value, Value)> {
    let f = required_stream_helper(vm, stream, "teeBody")?;
    let pair = vm.call(&f, Value::Undefined, vec![stream.clone()])?;
    let Value::Object(pair) = pair else { return vm.type_error("tee failed") };
    Ok((vm.get(pair, &PropKey::Index(0))?, vm.get(pair, &PropKey::Index(1))?))
}

/// A promise of the whole stream as one Uint8Array.
pub fn read_all(vm: &mut Vm, stream: &Value) -> R {
    let f = required_stream_helper(vm, stream, "readAll")?;
    vm.call(&f, Value::Undefined, vec![stream.clone()])
}

/// Fetch §5.4 / Streams "create a proxy": lock/disturb the source while a new
/// stream in the current realm forwards its chunks, errors and cancellation.
pub fn proxy_body(vm: &mut Vm, stream: &Value) -> R {
    let make_source = required_stream_helper(vm, stream, "bodyProxySource")?;
    // Install the destination helpers before acquiring ownership of the source.
    let proxy = helper(vm, "proxyBody")?;
    let source = vm.call(&make_source, Value::Undefined, vec![stream.clone()])?;
    vm.call(&proxy, Value::Undefined, vec![source])
}

// ---- Transferable streams (Streams §4.2, §5.2, §6.2 transfer steps) ----

/// A stream in transit: its kind and the transferred ports of its cross-realm transforms.
struct StreamTransfer {
    kind: String,
    ports: Vec<Box<dyn std::any::Any + Send>>,
}

/// Whether `v` is a ReadableStream, WritableStream or TransformStream of a live realm of
/// this page.
pub fn transferable(vm: &mut Vm, v: &Value) -> bool {
    stream_helper_where(vm, v, "transferableStream", "transferableStream").ok().flatten().is_some()
}

/// The transfer steps: the stream is piped through a cross-realm transform over a new
/// MessageChannel (in its own realm's streams), whose other ports are transferred.
pub fn transfer(vm: &mut Vm, v: &Value) -> Option<JsResult<Box<dyn std::any::Any + Send>>> {
    let f = stream_helper_where(vm, v, "transferableStream", "transferStream").ok().flatten()?;
    Some((|| {
        let r = vm.call(&f, Value::Undefined, vec![v.clone()])?;
        let Value::Object(r) = r else { return vm.type_error("transfer failed") };
        let kind = vm.get(r, &PropKey::Index(0))?;
        let kind = crate::host::rstr(vm, &kind)?;
        let ports = vm.get(r, &PropKey::Index(1))?;
        let mut moved = Vec::new();
        for p in crate::host::sequence(vm, &ports)? {
            let Value::Object(p) = p else { continue };
            // A port is transferred in its own realm (whose host keeps its state).
            let realm = vm.host_realm(p).unwrap_or(vm.cur_realm);
            match vm.try_in_realm(realm, |vm| crate::port::transfer(vm, p)) {
                Some(r) => moved.push(r?),
                None => return vm.type_error("the stream's port is gone"),
            }
        }
        Ok(Box::new(StreamTransfer { kind, ports: moved }) as Box<dyn std::any::Any + Send>)
    })())
}

/// The transfer-receiving steps: the stream over the received ports, in this realm.
pub fn receive(
    vm: &mut Vm,
    b: Box<dyn std::any::Any + Send>,
) -> Result<JsResult<Value>, Box<dyn std::any::Any + Send>> {
    let t = b.downcast::<StreamTransfer>()?;
    let t = *t;
    Ok((|| {
        let mut ports = Vec::new();
        for p in t.ports {
            ports.push(crate::port::receive(vm, p)?);
        }
        let f = helper(vm, "receiveStream")?;
        let ports = Value::Object(vm.new_array(ports));
        vm.call(&f, Value::Undefined, vec![crate::host::js(&t.kind), ports])
    })())
}

/// `stream_helper` with another brand check: the helper `name` of the realm whose
/// `check` accepts `v`.
fn stream_helper_where(vm: &mut Vm, v: &Value, check: &str, name: &str) -> JsResult<Option<Value>> {
    let h = host(vm)?;
    if !matches!(v, Value::Object(_)) {
        return Ok(None);
    }
    let local = h.misc.borrow().get("streams").copied();
    let mut exports = Vec::new();
    if let Some(local) = local {
        exports.push(local);
    }
    for owner in crate::frames::family(&h) {
        if let Some(other) = owner.misc.borrow().get("streams").copied() {
            if Some(other) != local {
                exports.push(other);
            }
        }
    }
    for exports in exports {
        let f = vm.get(exports, &PropKey::named(check))?;
        let branded = vm.call(&f, Value::Undefined, vec![v.clone()])?;
        if vm.to_boolean(&branded) {
            return vm.get(exports, &PropKey::named(name)).map(Some);
        }
    }
    Ok(None)
}

/// Whether ordinary object `o` is a ReadableStream, WritableStream or TransformStream
/// (platform objects implemented in script). Cheap for other objects: only one whose
/// prototype is a stream class's prototype of a realm with streams is checked further.
pub fn platform_object(vm: &mut Vm, o: ObjRef) -> bool {
    let Some(proto) = vm.heap.obj(o).proto else { return false };
    // The common case: a plain object.
    if proto == vm.realm.object_proto {
        return false;
    }
    let Ok(h) = host(vm) else { return false };
    let mut exports: Vec<ObjRef> = h.misc.borrow().get("streams").copied().into_iter().collect();
    for owner in crate::frames::family(&h) {
        if let Some(other) = owner.misc.borrow().get("streams").copied() {
            if !exports.contains(&other) {
                exports.push(other);
            }
        }
    }
    if exports.is_empty() {
        return false;
    }
    for e in exports {
        let Ok(Value::Object(classes)) = vm.get(e, &PropKey::lit("classes")) else { continue };
        for name in ["ReadableStream", "WritableStream", "TransformStream"] {
            let Ok(Value::Object(class)) = vm.get(classes, &PropKey::named(name)) else { continue };
            if let Ok(Value::Object(p)) = vm.get(class, &PropKey::lit("prototype")) {
                if p == proto {
                    return transferable(vm, &Value::Object(o));
                }
            }
        }
    }
    false
}
