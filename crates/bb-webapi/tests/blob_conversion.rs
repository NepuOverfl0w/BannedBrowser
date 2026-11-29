//! Blob/File WebIDL conversion and File API processing are distinct phases.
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
    fn nested_browsing(&self) -> bool {
        true
    }
}

fn check(source: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><iframe id=child></iframe>");
    window.settle_frames();
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn string_conversion_can_change_the_unconsumed_sequence() {
    check(
        r#"
        var parts=[{toString(){parts.pop();return 'kept'}},{toString(){throw 'removed item read'}}];
        new Blob(parts).size===4 && parts.length===1
    "#,
    );
}

#[test]
fn failing_part_conversion_closes_iterator_before_options_are_read() {
    check(
        r#"
        var iteratorClosed=false, optionsRead=false, reason={}, caught;
        var parts={[Symbol.iterator](){return {
          next(){return {done:false,value:{toString(){throw reason}}}},
          return(){iteratorClosed=true;throw new Error('must preserve original exception')}
        }}};
        try{new Blob(parts,{get type(){optionsRead=true;return ''}})}catch(error){caught=error}
        iteratorClosed && !optionsRead && caught===reason
    "#,
    );
}

#[test]
fn file_converts_parts_then_name_then_options_and_accepts_foreign_blobs() {
    check(
        r#"
        var log=[], bytes=new Uint8Array([1,2]);
        var file=new File([{toString(){log.push('part');return 'x'}},bytes],
          {toString(){log.push('name');return 'file'}},
          {get endings(){log.push('endings');return 'transparent'},
           get type(){log.push('type');bytes[0]=9;return 'APPLICATION/BINARY'},
           get lastModified(){log.push('modified');return 3}});
        var foreign=document.getElementById('child').contentWindow;
        var blob=new foreign.Blob([bytes]);
        new Blob([blob]).size===2 && file.size===3 && file.name==='file' &&
          file.type==='application/binary' && file.lastModified===3 &&
          log.join(',')==='part,name,endings,type,modified'
    "#,
    );
}

#[test]
fn buffer_bytes_are_copied_after_options_but_not_shared_with_the_result() {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window
        .vm
        .run_script(
            r#"
        var bytes=new Uint8Array([1,2]), result;
        var blob=new Blob([bytes],{get type(){bytes[0]=9;return ''}});
        bytes[0]=7;
        blob.bytes().then(function(value){result=value.join(',')});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    assert!(matches!(window.vm.run_script("result==='9,2'"), Ok(Value::Bool(true))));
}

#[test]
fn slice_clamps_with_ties_to_even_instead_of_truncating() {
    check(
        r#"
        var blob=new Blob(['abcd']);
        blob.slice(1.5).size===2 && blob.slice(2.5).size===2 &&
          blob.slice(3.5).size===0 && blob.slice(0,1.5).size===2 &&
          blob.slice(-1.5).size===2 && blob.slice(-2.5).size===2 &&
          blob.slice(Infinity).size===0 && blob.slice(-Infinity).size===4 &&
          blob.slice(NaN).size===4
    "#,
    );
}

#[test]
fn file_requires_an_actual_sequence_even_when_bits_is_undefined() {
    check(
        r#"
        var rejected=false;
        try{new File(undefined,'name')}catch(error){rejected=error instanceof TypeError}
        rejected && new Blob(undefined).size===0
    "#,
    );
}

#[test]
fn file_last_modified_uses_signed_modulo_not_clamp() {
    check(
        r#"
        new File([],'x',{lastModified:2**63}).lastModified===-(2**63) &&
          new File([],'x',{lastModified:2**64}).lastModified===0 &&
          new File([],'x',{lastModified:-(2**64)}).lastModified===0 &&
          new File([],'x',{lastModified:-1.9}).lastModified===-1 &&
          new File([],'x',{lastModified:Infinity}).lastModified===0
    "#,
    );
}
