//! Host fields participate in the same structured-clone graph as JS containers.
use bb_js::vm::clone::{HostSer, HostSerialization};
use bb_js::vm::heap::ObjRef;
use bb_js::{JsResult, Value, Vm};

fn serialize(vm: &mut Vm, object: ObjRef) -> Option<JsResult<HostSerialization>> {
    let host = vm.host_obj(object)?;
    Some(Ok(HostSerialization {
        data: HostSer { class: host.class, ..Default::default() },
        fields: host.slots.clone(),
    }))
}
fn allocate(vm: &mut Vm, data: &HostSer) -> JsResult<Value> {
    Ok(Value::Object(vm.new_host_object(None, data.class, 0, false)))
}
fn fields(vm: &mut Vm, object: ObjRef, values: Vec<Value>) -> JsResult<()> {
    vm.host_obj_mut(object).unwrap().slots = values;
    Ok(())
}

#[test]
fn host_cycles_and_aliases_use_the_containing_graphs_memory_map() {
    let mut source = Vm::new();
    source.host_serialize = Some(serialize);
    let host = source.new_host_object(None, 91, 0, false);
    let array = source.new_array(vec![Value::Object(host), Value::Object(host)]);
    source.host_obj_mut(host).unwrap().slots = vec![Value::Object(host), Value::Object(array)];
    let serialized = source.structured_serialize(&Value::Object(array), &[]).unwrap();
    let mut target = Vm::new();
    target.host_deserialize = Some(allocate);
    target.host_deserialize_fields = Some(fields);
    let Value::Object(copy) = target.structured_deserialize(serialized).unwrap() else {
        panic!("not an array")
    };
    let first = target.get(copy, &bb_js::vm::PropKey::Index(0)).unwrap();
    let second = target.get(copy, &bb_js::vm::PropKey::Index(1)).unwrap();
    let Value::Object(host) = first else { panic!("not a platform object") };
    assert!(matches!(second,Value::Object(object) if object==host));
    let slots = &target.host_obj(host).unwrap().slots;
    assert!(matches!(slots[0],Value::Object(object) if object==host));
    assert!(matches!(slots[1],Value::Object(object) if object==copy));
}
