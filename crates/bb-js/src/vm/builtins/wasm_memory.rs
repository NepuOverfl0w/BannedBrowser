//! WebAssembly JS API §5.3 Memory objects: memory allocation, buffer snapshots and growth.
//! This module does not implement WebAssembly module compilation or instruction execution.
use super::super::heap::{Kind, NativeCall, ObjRef, Object, Prop};
use super::super::realm::{self, accessor, method, value};
use super::super::typed::{Buffer, SharedBlock, MAX_BUFFER};
use super::super::{JsResult, PropKey, Value, Vm};

const PAGE_SIZE: usize = 65536;
const MAX_PAGES: usize = 65536;

pub struct Memory {
    pub buffer: ObjRef,
    pages: usize,
    maximum: Option<usize>,
    shared: bool,
}

/// WebAssembly JS API §5.3 "AddressValueToU64" (i32): a non-wrapping unsigned long.
fn pages(vm: &mut Vm, value: &Value) -> JsResult<usize> {
    let number = vm.to_number(value)?;
    if !number.is_finite() || number.trunc() < 0.0 || number.trunc() > u32::MAX as f64 {
        return vm.type_error("memory size must be an unsigned 32-bit integer");
    }
    Ok(number.trunc() as usize)
}

fn memory_of(vm: &mut Vm, value: &Value) -> JsResult<ObjRef> {
    match value {
        Value::Object(o) if matches!(vm.heap.obj(*o).kind, Kind::WasmMemory(_)) => Ok(*o),
        _ => vm.type_error("not a WebAssembly.Memory"),
    }
}

fn zeroed(vm: &mut Vm, len: usize) -> JsResult<Vec<u8>> {
    if len > MAX_BUFFER {
        return vm.range_error("memory allocation exceeds the implementation limit");
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(len).is_err() {
        return vm.range_error("memory allocation failed");
    }
    bytes.resize(len, 0);
    Ok(bytes)
}

/// WebAssembly JS API §5.3: allocate a memory and its fixed-length ArrayBuffer.
fn construct(vm: &mut Vm, call: NativeCall) -> JsResult<Value> {
    let Some(new_target) = call.new_target else {
        return vm.type_error("WebAssembly.Memory requires 'new'");
    };
    let Value::Object(descriptor) = call.arg(0) else {
        return vm.type_error("a memory descriptor is required");
    };
    let initial = vm.get(descriptor, &PropKey::lit("initial"))?;
    if initial.is_undefined() {
        return vm.type_error("memory.initial is required");
    }
    let initial = pages(vm, &initial)?;
    let address = vm.get(descriptor, &PropKey::lit("address"))?;
    if !address.is_undefined() {
        let address = vm.to_string(&address)?;
        if super::super::to_rust(&address) != "i32" {
            return vm.type_error("only 32-bit WebAssembly memory is supported");
        }
    }
    let maximum = vm.get(descriptor, &PropKey::lit("maximum"))?;
    let maximum = if maximum.is_undefined() { None } else { Some(pages(vm, &maximum)?) };
    let shared = vm.get(descriptor, &PropKey::lit("shared"))?;
    let shared = vm.to_boolean(&shared);
    if initial > MAX_PAGES || maximum.is_some_and(|max| max > MAX_PAGES || initial > max) {
        return vm.range_error("invalid memory limits");
    }
    if shared && maximum.is_none() {
        return vm.type_error("shared memory requires a maximum");
    }
    let prototype = vm.prototype_from_ctor(new_target, |realm| realm.wasm_memory_proto)?;
    let length = initial * PAGE_SIZE;
    let buffer = if shared {
        let capacity = maximum.unwrap_or(initial) * PAGE_SIZE;
        if capacity > MAX_BUFFER {
            return vm.range_error("shared memory exceeds the implementation limit");
        }
        let Ok(block) = SharedBlock::new(length, capacity) else {
            return vm.range_error("shared memory allocation failed");
        };
        Buffer {
            bytes: None,
            block: Some(block),
            max: None,
            shared: true,
            immutable: false,
            wasm_len: Some(length),
        }
    } else {
        Buffer {
            bytes: Some(zeroed(vm, length)?),
            block: None,
            max: None,
            shared: false,
            immutable: false,
            wasm_len: Some(length),
        }
    };
    let prototype_buffer =
        if shared { vm.realm.shared_array_buffer_proto } else { vm.realm.array_buffer_proto };
    let buffer = vm.heap.alloc(Object::new(Some(prototype_buffer), Kind::ArrayBuffer(Box::new(buffer))));
    let memory = Memory { buffer, pages: initial, maximum, shared };
    Ok(Value::Object(vm.heap.alloc(Object::new(Some(prototype), Kind::WasmMemory(Box::new(memory))))))
}

/// WebAssembly JS API §5.3: grow without copying shared data, or detach and replace a
/// non-shared buffer. Zero-page growth also replaces/detaches the current buffer.
fn grow(vm: &mut Vm, call: NativeCall) -> JsResult<Value> {
    let memory = memory_of(vm, &call.this)?;
    let delta = pages(vm, &call.arg(0))?;
    let (old, maximum, shared, buffer) = match &vm.heap.obj(memory).kind {
        Kind::WasmMemory(m) => (m.pages, m.maximum, m.shared, m.buffer),
        _ => unreachable!("validated above"),
    };
    let Some(next) = old.checked_add(delta).filter(|&n| n <= maximum.unwrap_or(MAX_PAGES) && n <= MAX_PAGES)
    else {
        return vm.range_error("memory growth exceeds the maximum");
    };
    let length = next * PAGE_SIZE;
    if length > MAX_BUFFER {
        return vm.range_error("memory growth exceeds the implementation limit");
    }
    let next_buffer = if shared {
        let block = vm.shared_block(&Value::Object(buffer)).expect("shared memory has a shared block");
        if !block.grow(length) {
            return vm.range_error("shared memory growth failed");
        }
        Buffer {
            bytes: None,
            block: Some(block),
            max: None,
            shared: true,
            immutable: false,
            wasm_len: Some(length),
        }
    } else {
        let mut bytes = zeroed(vm, length)?;
        if let Some(old_bytes) = vm.buffer_bytes(buffer) {
            bytes[..old_bytes.len()].copy_from_slice(old_bytes);
        }
        if let Kind::ArrayBuffer(old_buffer) = &mut vm.heap.obj_mut(buffer).kind {
            old_buffer.bytes = None;
        }
        Buffer {
            bytes: Some(bytes),
            block: None,
            max: None,
            shared: false,
            immutable: false,
            wasm_len: Some(length),
        }
    };
    let proto = if shared { vm.realm.shared_array_buffer_proto } else { vm.realm.array_buffer_proto };
    let next_buffer = vm.heap.alloc(Object::new(Some(proto), Kind::ArrayBuffer(Box::new(next_buffer))));
    if let Kind::WasmMemory(m) = &mut vm.heap.obj_mut(memory).kind {
        m.pages = next;
        m.buffer = next_buffer;
    }
    Ok(Value::Number(old as f64))
}

pub(super) fn install(vm: &mut Vm) {
    let namespace = vm.new_object();
    let prototype = vm.new_object();
    vm.realm.wasm_memory_proto = prototype;
    let ctor = realm::native_with(vm, "Memory", 1, construct, true, Vec::new());
    vm.heap
        .obj_mut(ctor)
        .props
        .insert(PropKey::lit("prototype"), Prop::data(Value::Object(prototype), false, false, false));
    value(vm, prototype, "constructor", Value::Object(ctor));
    value(vm, namespace, "Memory", Value::Object(ctor));
    realm::to_string_tag(vm, namespace, "WebAssembly");
    realm::to_string_tag(vm, prototype, "WebAssembly.Memory");
    accessor(
        vm,
        prototype,
        PropKey::lit("buffer"),
        Some(|vm, call| {
            let o = memory_of(vm, &call.this)?;
            match &vm.heap.obj(o).kind {
                Kind::WasmMemory(m) => Ok(Value::Object(m.buffer)),
                _ => unreachable!("validated above"),
            }
        }),
        None,
    );
    method(vm, prototype, "grow", 1, grow);
    let global = vm.realm.global;
    value(vm, global, "WebAssembly", Value::Object(namespace));
}
