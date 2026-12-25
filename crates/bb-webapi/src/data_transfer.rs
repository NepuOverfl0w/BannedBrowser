//! HTML §6.11.3: script-constructed read/write drag data stores.
//! Native drag lifecycle/protected modes and drag images are not wired yet.
use std::cell::RefCell;
use std::rc::Rc;

use crate::class::C;
use crate::host::*;
use crate::idl::{attr, attr_with, callee_slots, op};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::object::PropDesc;
use bb_js::vm::{JsString, PropKey};
use bb_js::{JsResult, Value, Vm};

type R = JsResult<Value>;
const ITEMS: usize = 0;
const FILES: usize = 1;
const TYPES: usize = 2;
const DROP: usize = 3;
const EFFECT: usize = 4;
// Item slots: owner, kind, type, actual string/File, present-in-store flag.
const KIND: usize = 1;
const TYPE: usize = 2;
const DATA: usize = 3;
const ACTIVE: usize = 4;

fn slot(vm: &Vm, object: ObjRef, index: usize) -> Value {
    vm.host_obj(object).and_then(|object| object.slots.get(index).cloned()).unwrap_or_default()
}
fn put(vm: &mut Vm, object: ObjRef, index: usize, value: Value) {
    if let Some(object) = vm.host_obj_mut(object) {
        if object.slots.len() <= index {
            object.slots.resize(index + 1, Value::Undefined);
        }
        object.slots[index] = value;
    }
}
fn brand(vm: &mut Vm, value: &Value, class: C) -> JsResult<ObjRef> {
    match value {
        Value::Object(object) if vm.host_obj(*object).is_some_and(|object| object.class == class as u32) => {
            Ok(*object)
        }
        _ => vm.type_error("incompatible data transfer receiver"),
    }
}
fn reference(vm: &mut Vm, object: ObjRef, index: usize) -> JsResult<ObjRef> {
    match slot(vm, object, index) {
        Value::Object(object) => Ok(object),
        _ => vm.type_error("missing data transfer state"),
    }
}
fn in_owner<T>(vm: &mut Vm, object: ObjRef, operation: impl FnOnce(&mut Vm) -> JsResult<T>) -> JsResult<T> {
    let Some(realm) = vm.host_realm(object) else { return vm.type_error("missing data transfer realm") };
    vm.try_in_realm(realm, operation).unwrap_or_else(|| vm.type_error("the data transfer realm is gone"))
}
pub(crate) fn list_len(vm: &Vm, list: ObjRef) -> usize {
    vm.host_obj(list).map_or(0, |object| object.slots.len().saturating_sub(1))
}
pub(crate) fn list_at(vm: &Vm, list: ObjRef, index: u32) -> Option<Value> {
    vm.host_obj(list)?.slots.get(index as usize + 1).cloned()
}
fn items(vm: &Vm, list: ObjRef) -> Vec<ObjRef> {
    vm.host_obj(list)
        .map(|object| {
            object
                .slots
                .iter()
                .skip(1)
                .filter_map(|value| match value {
                    Value::Object(item) => Some(*item),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}
fn is_file(vm: &Vm, item: ObjRef) -> bool {
    matches!(slot(vm,item,KIND),Value::String(text) if text.as_ref()==['f' as u16,'i' as u16,'l' as u16,'e' as u16])
}
fn active(vm: &Vm, item: ObjRef) -> bool {
    matches!(slot(vm, item, ACTIVE), Value::Bool(true))
}
fn disable(vm: &mut Vm, item: ObjRef) {
    put(vm, item, ACTIVE, Value::Bool(false));
    // Disabled items expose no data or store association. Retaining one must
    // not keep discarded file bytes or the rest of the drag store alive.
    put(vm, item, DATA, Value::Undefined);
    put(vm, item, 0, Value::Undefined);
}
fn same_text(value: &Value, text: &JsString) -> bool {
    matches!(value,Value::String(value) if value==text)
}

// HTML format matching is ASCII-case-insensitive, not Unicode lowercasing.
// Preserve DOMString lone surrogates in both type names and string data.
fn format(vm: &mut Vm, value: &Value, aliases: bool) -> JsResult<JsString> {
    let text = vm.to_string(value)?;
    let mut text: Vec<u16> =
        text.iter().map(|&unit| if (65..=90).contains(&unit) { unit + 32 } else { unit }).collect();
    if aliases {
        if text == [116, 101, 120, 116] {
            text = "text/plain".encode_utf16().collect();
        } else if text == [117, 114, 108] {
            text = "text/uri-list".encode_utf16().collect();
        }
    }
    Ok(text.into())
}
// RFC 2483 §5: URI-list lines are separated by CR/LF, with '#' comments.
fn first_uri(text: &[u16]) -> &[u16] {
    text.split(|unit| *unit == 13 || *unit == 10)
        .find(|line| !line.is_empty() && line[0] != 35)
        .unwrap_or(&[])
}
fn frozen_array(vm: &mut Vm, values: Vec<Value>) -> JsResult<Value> {
    let array = vm.new_array(values);
    for key in vm.own_property_keys(array)? {
        vm.define_own_property_or_throw(
            array,
            key,
            PropDesc { writable: Some(false), configurable: Some(false), ..Default::default() },
        )?;
    }
    vm.prevent_extensions(array)?;
    Ok(Value::Object(array))
}

/// HTML §6.11.3: publish a store mutation to types, the live FileList and native
/// input selections, without consulting author-replaced getters/prototypes.
fn publish(vm: &mut Vm, owner: ObjRef) -> JsResult<()> {
    in_owner(vm, owner, |vm| publish_in_owner(vm, owner))
}
fn publish_in_owner(vm: &mut Vm, owner: ObjRef) -> JsResult<()> {
    let list = reference(vm, owner, ITEMS)?;
    let mut types = Vec::new();
    let mut files = Vec::new();
    for item in items(vm, list) {
        if is_file(vm, item) {
            files.push(slot(vm, item, DATA));
        } else {
            types.push(slot(vm, item, TYPE));
        }
    }
    if !files.is_empty() {
        types.push(js("Files"));
    }
    let types = frozen_array(vm, types)?;
    put(vm, owner, TYPES, types);
    let file_list = reference(vm, owner, FILES)?;
    crate::file_list::replace(vm, file_list, files)?;
    let selection = crate::file_list::selection(vm, file_list);
    if let Some(selection) = selection {
        let host = host(vm)?;
        for host in crate::frames::family(&host) {
            let mut changed = false;
            for document in host.docs.borrow_mut().iter_mut() {
                changed |= document.touch_file_selection(&selection);
            }
            if changed {
                host.dirty.set(true);
            }
        }
    }
    Ok(())
}
fn append(vm: &mut Vm, owner: ObjRef, kind: &str, ty: Value, data: Value) -> JsResult<ObjRef> {
    in_owner(vm, owner, |vm| append_in_owner(vm, owner, kind, ty, data))
}
fn append_in_owner(vm: &mut Vm, owner: ObjRef, kind: &str, ty: Value, data: Value) -> JsResult<ObjRef> {
    let host = host(vm)?;
    let item =
        vm.new_host_object(Some(host.proto(C::DataTransferItem)), C::DataTransferItem as u32, 0, false);
    if let Some(object) = vm.host_obj_mut(item) {
        object.slots = vec![Value::Object(owner), js(kind), ty, data, Value::Bool(true)];
    }
    let list = reference(vm, owner, ITEMS)?;
    if let Some(object) = vm.host_obj_mut(list) {
        object.slots.push(Value::Object(item));
    }
    publish(vm, owner)?;
    Ok(item)
}
fn remove_matching(vm: &mut Vm, owner: ObjRef, ty: Option<&JsString>) -> JsResult<bool> {
    let list = reference(vm, owner, ITEMS)?;
    let mut remaining = vec![Value::Object(owner)];
    let mut changed = false;
    for item in items(vm, list) {
        if !is_file(vm, item) && ty.is_none_or(|ty| same_text(&slot(vm, item, TYPE), ty)) {
            disable(vm, item);
            changed = true;
        } else {
            remaining.push(Value::Object(item));
        }
    }
    if changed {
        if let Some(object) = vm.host_obj_mut(list) {
            object.slots = remaining;
        }
    }
    Ok(changed)
}

pub fn ctor(vm: &mut Vm, call: NativeCall) -> R {
    let Some(new_target) = call.new_target else { return vm.type_error("DataTransfer requires 'new'") };
    let host = host(vm)?;
    let proto = match vm.get(new_target, &PropKey::lit("prototype"))? {
        Value::Object(proto) => proto,
        _ => host.proto(C::DataTransfer),
    };
    let owner = vm.new_host_object(Some(proto), C::DataTransfer as u32, 0, false);
    let list = vm.new_host_object(
        Some(host.proto(C::DataTransferItemList)),
        C::DataTransferItemList as u32,
        0,
        true,
    );
    put(vm, list, 0, Value::Object(owner));
    let selection = Rc::new(RefCell::new(bb_dom::SelectedFiles::default()));
    let files = crate::file_list::new_list(vm, &host, vec![], selection);
    let types = frozen_array(vm, vec![])?;
    if let Some(object) = vm.host_obj_mut(owner) {
        object.slots = vec![Value::Object(list), Value::Object(files), types, js("none"), js("none")];
    }
    Ok(Value::Object(owner))
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    for (name, index) in [("items", ITEMS), ("files", FILES), ("types", TYPES)] {
        attr_with(
            vm,
            proto,
            name,
            |vm, call| {
                let owner = brand(vm, &call.this, C::DataTransfer)?;
                let index = match callee_slots(vm, call.callee).first() {
                    Some(Value::Number(index)) => *index as usize,
                    _ => 0,
                };
                Ok(slot(vm, owner, index))
            },
            None,
            vec![Value::Number(index as f64)],
        );
    }
    for (name, index) in [("dropEffect", DROP), ("effectAllowed", EFFECT)] {
        attr_with(
            vm,
            proto,
            name,
            |vm, call| {
                let owner = brand(vm, &call.this, C::DataTransfer)?;
                let index = match callee_slots(vm, call.callee).first() {
                    Some(Value::Number(index)) => *index as usize,
                    _ => DROP,
                };
                Ok(slot(vm, owner, index))
            },
            Some(|vm, call| {
                let owner = brand(vm, &call.this, C::DataTransfer)?;
                let value = rstr(vm, &call.arg(0))?;
                let index = match callee_slots(vm, call.callee).first() {
                    Some(Value::Number(index)) => *index as usize,
                    _ => DROP,
                };
                let valid = if index == DROP {
                    matches!(value.as_str(), "none" | "copy" | "link" | "move")
                } else {
                    matches!(
                        value.as_str(),
                        "none"
                            | "copy"
                            | "copyLink"
                            | "copyMove"
                            | "link"
                            | "linkMove"
                            | "move"
                            | "all"
                            | "uninitialized"
                    )
                };
                if valid {
                    put(vm, owner, index, js(&value));
                }
                Ok(Value::Undefined)
            }),
            vec![Value::Number(index as f64)],
        );
    }
    op(vm, proto, "setData", 2, |vm, call| {
        let owner = brand(vm, &call.this, C::DataTransfer)?;
        if call.args.len() < 2 {
            return vm.type_error("setData requires format and data");
        }
        let ty = format(vm, &call.arg(0), true)?;
        let data = Value::String(vm.to_string(&call.arg(1))?);
        remove_matching(vm, owner, Some(&ty))?;
        append(vm, owner, "string", Value::String(ty), data)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "getData", 1, |vm, call| {
        let owner = brand(vm, &call.this, C::DataTransfer)?;
        if call.args.is_empty() {
            return vm.type_error("getData requires a format");
        }
        let original = format(vm, &call.arg(0), false)?;
        let url = original.as_ref() == [117, 114, 108];
        let ty = if url {
            "text/uri-list".encode_utf16().collect::<Vec<_>>().into()
        } else if original.as_ref() == [116, 101, 120, 116] {
            "text/plain".encode_utf16().collect::<Vec<_>>().into()
        } else {
            original
        };
        let list = reference(vm, owner, ITEMS)?;
        for item in items(vm, list) {
            if !is_file(vm, item) && same_text(&slot(vm, item, TYPE), &ty) {
                let data = slot(vm, item, DATA);
                if !url {
                    return Ok(data);
                }
                // RFC 2483 §5: first nonempty, non-comment URI-list line.
                if let Value::String(text) = data {
                    return Ok(Value::String(first_uri(&text).to_vec().into()));
                }
            }
        }
        Ok(js(""))
    });
    op(vm, proto, "clearData", 0, |vm, call| {
        let owner = brand(vm, &call.this, C::DataTransfer)?;
        let ty = if call.args.is_empty() { None } else { Some(format(vm, &call.arg(0), true)?) };
        if remove_matching(vm, owner, ty.as_ref())? {
            publish(vm, owner)?
        }
        Ok(Value::Undefined)
    });
    // HTML §6.12.3 setDragImage(): only a drag's own DataTransfer has a drag data store to
    // set the image of, and there are no drags here yet.
    op(vm, proto, "setDragImage", 3, |vm, call| {
        brand(vm, &call.this, C::DataTransfer)?;
        if node_of(vm, &call.arg(0)).is_none() {
            return vm.type_error("setDragImage needs an element");
        }
        vm.to_int32(&call.arg(1))?;
        vm.to_int32(&call.arg(2))?;
        Ok(Value::Undefined)
    });
}

pub fn setup_list(vm: &mut Vm, proto: ObjRef) {
    crate::collections::array_iterable(vm, proto, false);
    attr(
        vm,
        proto,
        "length",
        |vm, call| {
            let list = brand(vm, &call.this, C::DataTransferItemList)?;
            Ok(Value::Number(list_len(vm, list) as f64))
        },
        None,
    );
    op(vm, proto, "add", 1, |vm, call| {
        let list = brand(vm, &call.this, C::DataTransferItemList)?;
        if call.args.is_empty() {
            return vm.type_error("add requires data");
        }
        let owner = reference(vm, list, 0)?;
        if call.args.len() == 1 {
            let file = brand(vm, &call.arg(0), C::File)?;
            let ty = format(vm, &slot(vm, file, 1), false)?;
            return append(vm, owner, "file", Value::String(ty), Value::Object(file)).map(Value::Object);
        }
        let data = Value::String(vm.to_string(&call.arg(0))?);
        let ty = format(vm, &call.arg(1), false)?;
        if items(vm, list).iter().any(|item| !is_file(vm, *item) && same_text(&slot(vm, *item, TYPE), &ty)) {
            return crate::exception::throw(
                vm,
                "NotSupportedError",
                "a text item with this type already exists",
            );
        }
        append(vm, owner, "string", Value::String(ty), data).map(Value::Object)
    });
    op(vm, proto, "remove", 1, |vm, call| {
        let list = brand(vm, &call.this, C::DataTransferItemList)?;
        if call.args.is_empty() {
            return vm.type_error("remove requires an index");
        }
        let index = vm.to_uint32(&call.arg(0))? as usize;
        let owner = reference(vm, list, 0)?;
        if index < list_len(vm, list) {
            let value = vm.host_obj_mut(list).and_then(|object| object.slots.get(index + 1).cloned());
            if let Some(Value::Object(item)) = value {
                if let Some(object) = vm.host_obj_mut(list) {
                    object.slots.remove(index + 1);
                }
                disable(vm, item);
                publish(vm, owner)?;
            }
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "clear", 0, |vm, call| {
        let list = brand(vm, &call.this, C::DataTransferItemList)?;
        let owner = reference(vm, list, 0)?;
        if list_len(vm, list) > 0 {
            for item in items(vm, list) {
                disable(vm, item);
            }
            if let Some(object) = vm.host_obj_mut(list) {
                object.slots.truncate(1);
            }
            publish(vm, owner)?;
        }
        Ok(Value::Undefined)
    });
}

pub fn setup_item(vm: &mut Vm, proto: ObjRef) {
    for (name, index) in [("kind", KIND), ("type", TYPE)] {
        attr_with(
            vm,
            proto,
            name,
            |vm, call| {
                let item = brand(vm, &call.this, C::DataTransferItem)?;
                let index = match callee_slots(vm, call.callee).first() {
                    Some(Value::Number(index)) => *index as usize,
                    _ => KIND,
                };
                Ok(if active(vm, item) { slot(vm, item, index) } else { js("") })
            },
            None,
            vec![Value::Number(index as f64)],
        );
    }
    op(vm, proto, "getAsFile", 0, |vm, call| {
        let item = brand(vm, &call.this, C::DataTransferItem)?;
        if !active(vm, item) || !is_file(vm, item) {
            return Ok(Value::Null);
        }
        let Some(file) = crate::blob::selected_file(vm, &slot(vm, item, DATA)) else {
            return vm.type_error("missing item File");
        };
        in_owner(vm, item, |vm| {
            let host = host(vm)?;
            Ok(Value::Object(crate::blob::new_blob(
                vm,
                &host,
                file.bytes,
                &file.content_type,
                Some((&file.name, file.last_modified)),
                None,
            )))
        })
    });
    op(vm, proto, "getAsString", 1, |vm, call| {
        let item = brand(vm, &call.this, C::DataTransferItem)?;
        if call.args.is_empty() {
            return vm.type_error("getAsString requires a nullable callback");
        }
        let callback = call.arg(0);
        if callback.is_nullish() {
            return Ok(Value::Undefined);
        }
        if !vm.is_callable(&callback) {
            return vm.type_error("the callback must be callable");
        }
        if active(vm, item) && !is_file(vm, item) {
            in_owner(vm, item, |vm| {
                host(vm)?.tasks.borrow_mut().push_back(Task::Call(
                    callback,
                    Value::Undefined,
                    vec![slot(vm, item, DATA)],
                ));
                Ok(())
            })?;
        }
        Ok(Value::Undefined)
    });
}

#[cfg(test)]
mod tests {
    use super::first_uri;

    #[test]
    fn uri_lists_keep_utf16_and_skip_only_empty_lines_and_comments() {
        let text: Vec<u16> =
            "#comment\r\n\r\nhttps://example.test/one\nhttps://example.test/two".encode_utf16().collect();
        assert_eq!(first_uri(&text), "https://example.test/one".encode_utf16().collect::<Vec<_>>());
        assert_eq!(first_uri(&[35, 0xd800, 13, 10, 0xdfff, 120, 10, 121]), [0xdfff, 120]);
        assert!(first_uri(&[35, 120, 13, 10]).is_empty());
    }

    #[test]
    fn randomized_utf16_uri_lists_never_panic_or_invent_data() {
        let mut seed = 4719u64;
        for len in 0..1000 {
            let text: Vec<u16> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    match seed % 12 {
                        0 => 13,
                        1 => 10,
                        2 => 35,
                        _ => seed as u16,
                    }
                })
                .collect();
            let result = first_uri(&text);
            assert!(result.is_empty() || (result[0] != 35 && !result.contains(&13) && !result.contains(&10)));
            assert!(result.is_empty() || text.windows(result.len()).any(|window| window == result));
        }
    }
}
