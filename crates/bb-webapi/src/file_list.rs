//! File API §5 FileList and HTML §4.10.5.1.17 file-upload state.
use bb_js::vm::heap::ObjRef;
use bb_js::{JsResult, Value, Vm};
use std::cell::RefCell;
use std::rc::Rc;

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

pub(crate) fn selection(vm: &Vm, list: ObjRef) -> Option<bb_dom::FileSelection> {
    vm.host_obj(list)?.native.as_ref()?.downcast_ref::<bb_dom::FileSelection>().cloned()
}

pub(crate) fn new_list(
    vm: &mut Vm,
    host: &Host,
    values: Vec<Value>,
    selection: bb_dom::FileSelection,
) -> ObjRef {
    let list = vm.new_host_object(
        Some(host.proto(C::FileList)),
        C::FileList as u32,
        selection.borrow().revision(),
        true,
    );
    if let Some(object) = vm.host_obj_mut(list) {
        object.slots = values;
        // Native selection owns no managed references; Files are traced slots.
        object.native = Some(Box::new(selection));
    }
    list
}

fn values_for_selection(vm: &mut Vm, host: &Host, selection: &bb_dom::FileSelection) -> Vec<Value> {
    let files = selection.borrow().files().to_vec();
    files
        .into_iter()
        .map(|file| {
            Value::Object(crate::blob::new_blob(
                vm,
                host,
                file.bytes,
                &file.content_type,
                Some((&file.name, file.last_modified)),
                None,
            ))
        })
        .collect()
}

/// HTML §6.11.3: mutations of a drag data store update its live FileList and the
/// same native selection seen by any input that was assigned that list.
pub(crate) fn replace(vm: &mut Vm, list: ObjRef, values: Vec<Value>) -> JsResult<()> {
    let Some(selection) = selection(vm, list) else { return vm.type_error("missing file selection") };
    let mut files = Vec::with_capacity(values.len());
    for value in &values {
        let Some(file) = crate::blob::selected_file(vm, value) else {
            return vm.type_error("invalid selected File");
        };
        files.push(file);
    }
    selection.borrow_mut().replace(files);
    let revision = selection.borrow().revision();
    if let Some(object) = vm.host_obj_mut(list) {
        object.slots = values;
        object.id = revision;
    }
    Ok(())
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
    let selected = with_doc(vm, host, node.doc, |document| {
        (document.input_type(node.id) == bb_dom::InputType::File)
            .then(|| document.selected_file_store(node.id))
    })?;
    let Some(selected) = selected else { return Ok(Value::Null) };
    let cached = host.input_files.borrow().get(&node.pack()).cloned();
    if let Some((previous, object)) = cached {
        let same = match (&previous, &selected) {
            (None, None) => true,
            (Some(previous), Some(selected)) => Rc::ptr_eq(previous, selected),
            _ => false,
        };
        if same {
            if let Some(selection) = selected.as_ref() {
                let revision = selection.borrow().revision();
                if vm.host_obj(object).is_some_and(|object| object.id != revision) {
                    let values = values_for_selection(vm, host, selection);
                    if let Some(object) = vm.host_obj_mut(object) {
                        object.slots = values;
                        object.id = revision;
                    }
                }
            }
            return Ok(Value::Object(object));
        }
    }
    let state = selected.clone().unwrap_or_else(|| Rc::new(RefCell::new(bb_dom::SelectedFiles::default())));
    let values = values_for_selection(vm, host, &state);
    let list = new_list(vm, host, values, state);
    host.input_files.borrow_mut().insert(node.pack(), (selected, list));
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
    let Some(selection) = selection(vm, list) else {
        return vm.type_error("missing native FileList selection");
    };
    with_doc_mut(vm, &host, node.doc, |document| {
        document.share_selected_files(node.id, selection.clone());
    })?;
    // The files setter shares the given FileList, not an array or a recreated
    // wrapper. Its Files retain identity, metadata and actual immutable bytes.
    host.input_files.borrow_mut().insert(node.pack(), (Some(selection), list));
    Ok(Value::Undefined)
}
