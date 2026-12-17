//! WebIDL implicit indexed iteration for NamedNodeMap and HTMLSelectElement.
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

fn check(script: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    let result = window.vm.run_script(script);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn default_iterator_is_array_values_without_extra_iterable_methods() {
    check(
        r#"
        [NamedNodeMap.prototype,HTMLSelectElement.prototype].every(function(prototype){
          var descriptor=Object.getOwnPropertyDescriptor(prototype,Symbol.iterator);
          return descriptor.value===Array.prototype.values && descriptor.writable &&
            descriptor.configurable && !descriptor.enumerable &&
            !prototype.hasOwnProperty('values') && !prototype.hasOwnProperty('entries');
        })
    "#,
    );
}

#[test]
fn named_node_map_iterator_observes_later_mutations_and_then_stays_done() {
    check(
        r#"
        var element=document.createElement('div');
        element.setAttribute('first','1');
        var iterator=element.attributes[Symbol.iterator]();
        var first=iterator.next().value;
        element.setAttribute('second','2');
        var second=iterator.next().value, done=iterator.next().done;
        element.setAttribute('third','3');
        first===element.getAttributeNode('first') && second===element.getAttributeNode('second') &&
          done && iterator.next().done
    "#,
    );
}

#[test]
fn select_iterator_observes_option_insertions_and_removals() {
    check(
        r#"
        var select=document.createElement('select');
        select.innerHTML='<option>A</option><option>B</option>';
        var iterator=select[Symbol.iterator](), first=iterator.next().value;
        select.removeChild(first);
        var option=document.createElement('option');option.textContent='C';select.appendChild(option);
        first.textContent==='A' && iterator.next().value===option && iterator.next().done &&
          Array.from(select).map(function(value){return value.textContent}).join(',')==='B,C'
    "#,
    );
}

#[test]
fn select_index_setters_replace_pad_and_remove_options_in_the_actual_tree() {
    check(
        r#"
        var select=document.createElement('select');
        select.innerHTML='<optgroup><option id=first>A</option><option>B</option></optgroup>';
        var replacement=document.createElement('option');replacement.textContent='R';
        select[0]=replacement;
        var appended=document.createElement('option');appended.id='last';appended.textContent='L';
        select[4]=appended;
        var replaced=select[0]===replacement && replacement.parentNode.localName==='optgroup';
        select[1]=null;
        var descriptor=Object.getOwnPropertyDescriptor(select,'0');
        replaced && select.length===4 && select[3]===appended && select.namedItem('last')===appended && select.last===undefined &&
          select[1].textContent==='' && descriptor.writable && descriptor.enumerable &&
          descriptor.configurable && Reflect.deleteProperty(select,'0')===false &&
          Array.from(select).map(function(option){return option.textContent}).join(',')==='R,,,L'
    "#,
    );
}

#[test]
fn select_define_property_uses_index_setter_and_rejects_accessors() {
    check(
        r#"
        var select=document.createElement('select'), option=document.createElement('option'), rejected=false;
        Object.defineProperty(select,'0',{value:option});
        try{select[0]=document.createElement('div')}catch(error){rejected=error instanceof TypeError}
        var refusesAccessor=Reflect.defineProperty(select,'0',{get(){return 1}})===false;
        select[0]===option && select.length===1 && rejected && refusesAccessor
    "#,
    );
}

#[test]
fn select_index_rejects_cycles_before_generating_padding() {
    check(
        r#"
        var option=document.createElement('option'), select=document.createElement('select'), rejected=false;
        option.appendChild(select);
        try{select[3]=option}catch(error){rejected=error.name==='HierarchyRequestError'}
        rejected && select.length===0 && select.parentNode===option && option.childNodes.length===1
    "#,
    );
}

#[test]
fn hostile_select_padding_is_bounded_without_mutating_the_tree() {
    check(
        r#"
        var select=document.createElement('select'), option=document.createElement('option'), rejected=false;
        try{select[1000000]=option}catch(error){rejected=error.name==='QuotaExceededError'}
        rejected && select.length===0 && option.parentNode===null
    "#,
    );
}
