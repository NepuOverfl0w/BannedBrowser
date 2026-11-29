//! WebAssembly JS API Memory allocation/growth (module execution is separate).
use bb_js::{Value, Vm};

fn check(source: &str) {
    let mut vm = Vm::new();
    let result = vm.run_script(source);
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn ordinary_memory_growth_preserves_bytes_and_detaches_old_buffers() {
    check(
        r#"
        var m=new WebAssembly.Memory({initial:1,maximum:2});
        var a=m.buffer;new Uint8Array(a)[0]=42;
        var n=m.grow(1), b=m.buffer;
        n===1 && a.byteLength===0 && b.byteLength===131072 &&
          new Uint8Array(b)[0]===42 && new Uint8Array(b)[65536]===0
    "#,
    );
}

#[test]
fn shared_growth_keeps_old_fixed_length_views_and_the_same_data() {
    check(
        r#"
        var m=new WebAssembly.Memory({initial:1,maximum:2,shared:true});
        var a=m.buffer;new Uint8Array(a)[0]=42;
        var n=m.grow(1), b=m.buffer;
        new Uint8Array(b)[0]=43;
        n===1 && a.byteLength===65536 && b.byteLength===131072 &&
          a!==b && new Uint8Array(a)[0]===43 &&
          a.constructor===SharedArrayBuffer && b.constructor===SharedArrayBuffer
    "#,
    );
}

#[test]
fn zero_growth_detaches_and_failed_growth_keeps_the_buffer() {
    check(
        r#"
        var m=new WebAssembly.Memory({initial:0,maximum:0}), a=m.buffer;
        var n=m.grow(0), b=m.buffer, failed=false, detached=false;
        try { new Uint8Array(a) } catch(e) { detached=e instanceof TypeError }
        try { m.grow(1) } catch(e) { failed=e instanceof RangeError }
        detached && failed && n===0 && a!==b && m.buffer===b
    "#,
    );
}

#[test]
fn a_memory_buffer_cannot_be_transferred_by_script() {
    check(
        r#"
        var m=new WebAssembly.Memory({initial:1}), b=m.buffer, failed=false;
        try { b.transfer() } catch(e) { failed=e instanceof TypeError }
        failed && m.buffer===b && b.byteLength===65536
    "#,
    );
}

#[test]
fn memory_limits_and_receivers_are_validated() {
    check(
        r#"
        var rejected=[
          function(){return WebAssembly.Memory({initial:0})},
          function(){return new WebAssembly.Memory({})},
          function(){return new WebAssembly.Memory({initial:-1})},
          function(){return new WebAssembly.Memory({initial:65537})},
          function(){return new WebAssembly.Memory({initial:2,maximum:1})},
          function(){return new WebAssembly.Memory({initial:0,shared:true})},
          function(){return WebAssembly.Memory.prototype.grow.call({},0)}
        ].every(function(f){try{f();return false}catch(e){return true}});
        rejected && Object.prototype.toString.call(new WebAssembly.Memory({initial:0}))==='[object WebAssembly.Memory]'
    "#,
    );
}

#[test]
fn memory_keeps_its_buffer_alive_through_collection() {
    let mut vm = Vm::new();
    vm.run_script("var m=new WebAssembly.Memory({initial:1,maximum:2}); new Uint8Array(m.buffer)[0]=37")
        .unwrap();
    vm.collect_garbage();
    let result = vm.run_script("m.grow(1)===1 && new Uint8Array(m.buffer)[0]===37");
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn cloning_a_shared_buffer_preserves_its_length_snapshot_and_data_alias() {
    let mut vm = Vm::new();
    let source =
        vm.run_script("var m=new WebAssembly.Memory({initial:1,maximum:2,shared:true}); m.buffer").unwrap();
    let serialized = vm.structured_serialize(&source, &[]).unwrap();
    vm.run_script("m.grow(1); new Uint8Array(m.buffer)[0]=53").unwrap();
    let Value::Object(copy) = vm.structured_deserialize(serialized).unwrap() else { panic!("not an object") };
    assert_eq!(vm.buffer_len(copy), Some(65536));
    assert_eq!(vm.buffer_read(copy, 0, 1), Some(vec![53]));
    assert_eq!(vm.buffer_read(copy, 65536, 1), None);
    assert!(!vm.buffer_write(copy, 65536, &[1]));
    assert!(vm.buffer_write(copy, 0, &[54]));
    assert!(matches!(vm.run_script("new Uint8Array(m.buffer)[0]===54"), Ok(Value::Bool(true))));
}

#[test]
fn structured_transfer_rejects_a_memory_buffer_without_detaching_it() {
    let mut vm = Vm::new();
    let source = vm.run_script("var m=new WebAssembly.Memory({initial:1}); m.buffer").unwrap();
    let Value::Object(buffer) = source else { panic!("not an object") };
    assert!(vm.structured_serialize(&source, &[buffer]).is_err());
    assert_eq!(vm.buffer_len(buffer), Some(65536));
}
