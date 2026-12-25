//! Realms a host drops (a browser frame that went away), and platform objects tied to the
//! realm they were made in.

use bb_js::{Value, Vm};

#[test]
fn dropped_realms_no_longer_run() {
    let mut vm = Vm::new();
    let id = vm.create_realm();
    let f = vm.in_realm(id, |vm| vm.run_script("(function () { return 41 + 1 })")).unwrap();
    let parse_int = vm.in_realm(id, |vm| vm.run_script("parseInt")).unwrap();
    // Kept alive across collections like a host's values.
    vm.roots.push(f.clone());
    vm.roots.push(parse_int.clone());
    assert!(matches!(vm.call(&f, Value::Undefined, vec![]), Ok(Value::Number(n)) if n == 42.0));
    vm.drop_realm(id);
    assert!(vm.realm_dropped(id));
    // Neither its closures nor its built-ins run, now or after a collection.
    assert!(vm.call(&f, Value::Undefined, vec![]).is_err());
    assert!(vm.call(&parse_int, Value::Undefined, vec![Value::str("7")]).is_err());
    vm.collect_garbage();
    assert!(!vm.realm_alive(id));
    assert!(vm.call(&f, Value::Undefined, vec![]).is_err());
    assert!(vm.try_in_realm(id, |_| ()).is_none());
    // The first realm can't be dropped.
    vm.drop_realm(0);
    assert!(matches!(vm.run_script("1 + 1"), Ok(Value::Number(n)) if n == 2.0));
}

#[test]
fn platform_objects_belong_to_their_realm() {
    let mut vm = Vm::new();
    let id = vm.create_realm();
    let o = vm.in_realm(id, |vm| vm.new_host_object(None, 7, 99, false));
    let v = Value::Object(o);
    assert_eq!(vm.host_data(&v), None, "another realm's platform object");
    assert_eq!(vm.host_realm(o), Some(id));
    assert_eq!(vm.in_realm(id, |vm| vm.host_data(&v)), Some((7, 99)));
}

#[test]
fn detached_realms_keep_referenced_closures_and_intrinsics_but_collect_internal_cycles() {
    let mut vm = Vm::new();
    let id = vm.create_realm();
    let function = vm
        .in_realm(id, |vm| vm.run_script("var retained=41;function saved(){return retained+1}saved"))
        .unwrap();
    let parse = vm.in_realm(id, |vm| vm.run_script("parseInt")).unwrap();
    vm.roots.extend([function.clone(), parse.clone()]);
    vm.detach_realm(id);
    assert!(!vm.realm_dropped(id), "detachment must not invalidate functions");
    vm.collect_garbage();
    assert!(vm.realm_alive(id));
    assert!(matches!(vm.call(&function, Value::Undefined, vec![]), Ok(Value::Number(42.0))));
    assert!(matches!(vm.call(&parse, Value::Undefined, vec![Value::str("7")]), Ok(Value::Number(7.0))));
    vm.roots.clear();
    vm.collect_garbage();
    assert!(!vm.realm_alive(id), "the realm's own saved-function cycle is not an external root");
}

#[test]
fn a_referenced_detached_global_keeps_its_realm_even_without_prototype_or_properties() {
    let mut vm = Vm::new();
    let id = vm.create_realm();
    let global = vm.in_realm(id, |vm| vm.realm.global);
    vm.heap.obj_mut(global).props = Default::default();
    vm.heap.obj_mut(global).proto = None;
    vm.roots.push(Value::Object(global));
    vm.detach_realm(id);
    vm.collect_garbage();
    assert!(vm.realm_alive(id));
    vm.roots.clear();
    vm.collect_garbage();
    assert!(!vm.realm_alive(id));
}

#[test]
fn detached_platform_references_retain_and_trace_the_host_until_the_last_reference_is_gone() {
    use std::cell::Cell;
    use std::rc::Rc;
    struct State {
        cached: bb_js::vm::heap::ObjRef,
        dropped: Rc<Cell<bool>>,
    }
    impl Drop for State {
        fn drop(&mut self) {
            self.dropped.set(true)
        }
    }
    let mut vm = Vm::new();
    vm.host_trace_realm = Some(|host, out| {
        if let Some(host) = host.downcast_ref::<State>() {
            out.push(host.cached)
        }
    });
    let id = vm.create_realm();
    let cached = vm.in_realm(id, |vm| vm.new_array(vec![Value::Number(123.0)]));
    let dropped = Rc::new(Cell::new(false));
    let state = Rc::new(State { cached, dropped: dropped.clone() });
    let weak = Rc::downgrade(&state);
    let erased: Rc<dyn std::any::Any> = state;
    let object = vm.in_realm(id, |vm| {
        vm.set_realm_host(Rc::downgrade(&erased));
        vm.new_host_object(None, 91, 0, false)
    });
    vm.roots.push(Value::Object(object));
    vm.detach_realm(id);
    drop(erased);
    vm.collect_garbage();
    assert!(!dropped.get());
    let host = vm.realm_host::<State>(id).unwrap();
    assert!(matches!(vm.get(host.cached, &bb_js::vm::PropKey::Index(0)), Ok(Value::Number(123.0))));
    drop(host);
    vm.roots.clear();
    vm.collect_garbage();
    assert!(!vm.realm_alive(id));
    assert!(dropped.get());
    assert!(weak.upgrade().is_none());
}

#[test]
fn detached_realms_retain_each_other_only_while_their_graph_is_externally_reachable() {
    let mut vm = Vm::new();
    let first = vm.create_realm();
    let second = vm.create_realm();
    let a = vm.in_realm(first, |vm| vm.realm.global);
    let b = vm.in_realm(second, |vm| vm.realm.global);
    vm.create_data_property(a, bb_js::vm::PropKey::lit("peer"), Value::Object(b)).unwrap();
    vm.create_data_property(b, bb_js::vm::PropKey::lit("peer"), Value::Object(a)).unwrap();
    vm.roots.push(Value::Object(a));
    vm.detach_realm(first);
    vm.detach_realm(second);
    vm.collect_garbage();
    assert!(vm.realm_alive(first) && vm.realm_alive(second));
    vm.roots.clear();
    vm.collect_garbage();
    assert!(!vm.realm_alive(first) && !vm.realm_alive(second));
}

#[test]
fn a_suspended_generator_keeps_its_realm_when_resumed_through_another_realms_method() {
    let mut vm = Vm::new();
    let next = vm.run_script("(function*(){}()).next").unwrap();
    let id = vm.create_realm();
    let generator = vm
        .in_realm(id, |vm| {
            vm.run_script(
                "var gen=(function*(){yield new Array(1,2);return 9})();Object.setPrototypeOf(gen,null);gen",
            )
        })
        .unwrap();
    vm.roots.extend([next.clone(), generator.clone()]);
    vm.detach_realm(id);
    vm.collect_garbage();
    assert!(vm.realm_alive(id));
    let Value::Object(result) = vm.call(&next, generator, vec![]).unwrap() else {
        panic!("not an iterator result")
    };
    let Value::Object(value) = vm.get(result, &bb_js::vm::PropKey::lit("value")).unwrap() else {
        panic!("not an array")
    };
    let prototype = vm.in_realm(id, |vm| vm.realm.array_proto);
    assert_eq!(vm.heap.obj(value).proto, Some(prototype));
    vm.roots.clear();
    vm.collect_garbage();
    assert!(!vm.realm_alive(id));
}

/// A loader of one module, `m`, which exports a function counting its own calls.
fn load_counter(vm: &mut Vm) {
    vm.loader = Some(Box::new(|_, specifier, _| {
        Ok((
            specifier.to_string(),
            b"let n = 0; export const count = () => ++n; export let value = 7;".to_vec(),
        ))
    }));
}

/// The namespace `import('m')` gives in realm `id`.
fn import_in(vm: &mut Vm, id: u32) -> Value {
    let promise = vm.in_realm(id, |vm| vm.run_script("import('m')")).unwrap();
    vm.run_jobs();
    vm.promise_result(&promise).expect("settled").expect("loaded")
}

#[test]
fn every_realm_has_its_own_module_map() {
    // HTML §8.1.3.1: a module map belongs to an environment settings object.
    let mut vm = Vm::new();
    load_counter(&mut vm);
    let (a, b) = (vm.create_realm(), vm.create_realm());
    let count = |vm: &mut Vm, id: u32| {
        let p = vm.in_realm(id, |vm| vm.run_script("import('m').then(m => m.count())")).unwrap();
        vm.run_jobs();
        vm.promise_result(&p).expect("settled").expect("loaded")
    };
    assert!(matches!(count(&mut vm, a), Value::Number(1.0)));
    assert!(matches!(count(&mut vm, a), Value::Number(2.0)), "one instance per realm");
    assert!(matches!(count(&mut vm, b), Value::Number(1.0)), "the other realm evaluates its own");
}

#[test]
fn a_detached_realms_modules_live_while_a_namespace_is_referenced() {
    let mut vm = Vm::new();
    load_counter(&mut vm);
    let id = vm.create_realm();
    let ns = import_in(&mut vm, id);
    vm.roots.push(ns.clone());
    vm.detach_realm(id);
    vm.collect_garbage();
    assert!(vm.realm_alive(id), "the namespace retains its module's realm");
    let o = ns.as_object().expect("a namespace");
    assert!(matches!(vm.get(o, &bb_js::vm::value::PropKey::lit("value")), Ok(Value::Number(7.0))));
    vm.roots.clear();
    vm.collect_garbage();
    assert!(!vm.realm_alive(id), "the module map alone doesn't retain the realm");
    // Collecting again finds nothing of the released module.
    vm.collect_garbage();
    let other = vm.create_realm();
    let ns = import_in(&mut vm, other);
    let o = ns.as_object().expect("a namespace");
    assert!(matches!(vm.get(o, &bb_js::vm::value::PropKey::lit("value")), Ok(Value::Number(7.0))));
}
