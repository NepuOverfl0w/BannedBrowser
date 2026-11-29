//! File API §5 FileList and HTML §4.10.5.1.17 file-upload state.
use bb_js::vm::heap::ObjRef;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::*;
use crate::idl::{attr, op};

fn object(vm: &mut Vm, value: &Value) -> JsResult<ObjRef> {
    match value {
        Value::Object(object)
            if vm.host_obj(*object).is_some_and(|object| object.class == C::FileList as u32) =>
        {
            Ok(*object)
        }
        _ => vm.type_error("the receiver is not a FileList"),
    }
}

pub(crate) fn len(vm: &Vm, object: ObjRef) -> usize {
    vm.host_obj(object).map_or(0, |object| object.slots.len())
}

pub(crate) fn at(vm: &Vm, object: ObjRef, index: u32) -> Option<Value> {
    vm.host_obj(object)?.slots.get(index as usize).cloned()
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, call| {
            let object = object(vm, &call.this)?;
            Ok(Value::Number(len(vm, object) as f64))
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, call| {
        let object = object(vm, &call.this)?;
        if call.args.is_empty() {
            return vm.type_error("FileList.item requires an index");
        }
        let index = vm.to_uint32(&call.arg(0))?;
        Ok(at(vm, object, index).unwrap_or(Value::Null))
    });
    // WebIDL §3.7.11: implicit iteration for an indexed getter.
    crate::collections::array_iterable(vm, proto, false);
}

pub fn input_get(vm: &mut Vm, call: bb_js::vm::heap::NativeCall) -> JsResult<Value> {
    let (host, node) = this_node(vm, &call.this, C::HTMLInputElement)?;
    for_input(vm, &host, node)
}

pub(crate) fn for_input(vm: &mut Vm, host: &Host, node: NodeRef) -> JsResult<Value> {
    // HTML §4.10.5.4 files getter: retain the object until selection changes.
    let revision = with_doc(vm, host, node.doc, |document| {
        (document.input_type(node.id) == bb_dom::InputType::File)
            .then(|| document.selected_files_revision(node.id))
    })?;
    let Some(revision) = revision else { return Ok(Value::Null) };
    if let Some((cached_revision, object)) = host.input_files.borrow().get(&node.pack()) {
        if *cached_revision == revision {
            return Ok(Value::Object(*object));
        }
    }
    let files = with_doc(vm, host, node.doc, |document| document.selected_files(node.id).to_vec())?;
    let list = vm.new_host_object(Some(host.proto(C::FileList)), C::FileList as u32, 0, true);
    let mut values = Vec::with_capacity(files.len());
    for file in files {
        let object = crate::blob::new_blob(
            vm,
            host,
            file.bytes,
            &file.content_type,
            Some((&file.name, file.last_modified)),
            None,
        );
        values.push(Value::Object(object));
    }
    if let Some(object) = vm.host_obj_mut(list) {
        object.slots = values
    }
    host.input_files.borrow_mut().insert(node.pack(), (revision, list));
    Ok(Value::Object(list))
}

pub fn input_set(vm: &mut Vm, call: bb_js::vm::heap::NativeCall) -> JsResult<Value> {
    let (host, node) = this_node(vm, &call.this, C::HTMLInputElement)?;
    let value = call.arg(0);
    // Nullable FileList conversion precedes HTML's applicability/no-op checks.
    let list = if value.is_nullish() { None } else { Some(object(vm, &value)?) };
    let Some(list) = list else { return Ok(Value::Undefined) };
    if !with_doc(vm, &host, node.doc, |document| document.input_type(node.id) == bb_dom::InputType::File)? {
        return Ok(Value::Undefined);
    }
    let values = vm.host_obj(list).map(|object| object.slots.clone()).unwrap_or_default();
    let mut files = Vec::with_capacity(values.len());
    for value in values {
        let Some(file) = crate::blob::selected_file(vm, &value) else {
            return vm.type_error("invalid file in FileList");
        };
        files.push(file);
    }
    let revision = with_doc_mut(vm, &host, node.doc, |document| {
        document.set_selected_files(node.id, files);
        document.selected_files_revision(node.id)
    })?;
    // The files setter shares the given FileList, not an array or a recreated
    // wrapper. Its Files retain identity, metadata and actual immutable bytes.
    host.input_files.borrow_mut().insert(node.pack(), (revision, list));
    Ok(Value::Undefined)
}
