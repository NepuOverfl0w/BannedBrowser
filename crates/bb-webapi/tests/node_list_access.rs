//! NodeList snapshot access must not bypass ordinary properties or adoption.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn check(window: &mut Window, script: &str) {
    let result = window.vm.run_script(script);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

fn window() -> Window {
    Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline))
}

#[test]
fn static_lists_keep_snapshot_members_and_wrappers_after_mutation_and_gc() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var root=document.createElement('div');
        root.innerHTML='<span>A</span><span>B</span>';
        var list=root.querySelectorAll('span'), first=list[0], second=list[1];
        first.remove();root.append(document.createElement('span'));
        list.length===2 && list[0]===first && list.item(1)===second && list[2]===undefined &&
          list.item(2)===null && list[Symbol.iterator]().next().value===first
    "#,
    );
    window.vm.collect_garbage();
    check(&mut window, "list[0]===first && list[1]===second && list.length===2");
}

#[test]
fn ordinary_length_overrides_affect_array_iteration_not_internal_item_access() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var root=document.createElement('div');
        root.innerHTML='<span>A</span><span>B</span>';
        var list=root.querySelectorAll('span'), second=list[1], calls=0;
        Object.defineProperty(list,'length',{get(){calls++;return 1},configurable:true});
        var values=Array.from(list);
        var overridden=values.length===1 && values[0]===list[0] && calls>0 &&
          list.item(1)===second && list[1]===second;
        delete list.length;
        var descriptor=Object.getOwnPropertyDescriptor(list,'1');
        overridden && list.length===2 && descriptor.value===second &&
          !descriptor.writable && descriptor.enumerable && descriptor.configurable &&
          !Reflect.deleteProperty(list,'1') && Reflect.deleteProperty(list,'2')
    "#,
    );
}

#[test]
fn live_node_lists_still_observe_each_tree_mutation() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var root=document.createElement('div'), list=root.childNodes;
        var first=document.createTextNode('A'), second=document.createElement('span');
        root.append(first,second);
        var before=list.length===2 && list[0]===first && list.item(1)===second;
        first.remove();
        before && list.length===1 && list[0]===second && list.item(1)===null &&
          list[1]===undefined && Object.keys(list).join(',')==='0'
    "#,
    );
}

#[test]
fn snapshots_follow_adopted_nodes_without_changing_object_identity() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var root=document.createElement('div');
        root.innerHTML='<span>A</span><span>B</span>';
        var list=root.querySelectorAll('span'), first=list[0], second=list[1];
        var target=document.implementation.createHTMLDocument();
        target.adoptNode(root);
        list.length===2 && list[0]===first && list.item(1)===second &&
          first.ownerDocument===target && second.ownerDocument===target
    "#,
    );
}
