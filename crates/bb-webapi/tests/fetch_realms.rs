//! WebIDL brands on Fetch objects do not depend on the realm of a borrowed method.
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

fn window() -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><body><iframe id=child></iframe></body>");
    window.settle_frames();
    window.vm.run_script("var child=document.getElementById('child').contentWindow;").unwrap();
    window
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn borrowed_headers_methods_and_iterators_use_the_receivers_slots() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var foreign=new child.Headers({'x':'foreign'});
        Headers.prototype.append.call(foreign,'x','parent');
        child.Headers.prototype.set.call(foreign,'y','child');
        var iterator=Headers.prototype.entries.call(foreign);
        var values=[...iterator];
        var copied=new Headers(foreign);
        values.length===2 && values[0].join(':')==='x:foreign, parent' &&
          values[1].join(':')==='y:child' && copied.get('x')==='foreign, parent' &&
          Headers.prototype.get.call(foreign,'y')==='child'
    "#,
    );
}

#[test]
fn request_construction_and_borrowed_cloning_preserve_foreign_request_state() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var source=new child.Request('https://example.test/resource',{mode:'no-cors',headers:{accept:'text/plain'}});
        var copied=new Request(source), cloned=Request.prototype.clone.call(source);
        copied.url===source.url && copied.method==='GET' && copied.mode==='no-cors' &&
          copied.headers.get('accept')==='text/plain' && cloned instanceof child.Request && !(cloned instanceof Request) &&
          cloned.mode==='no-cors' && cloned.headers!==source.headers
    "#,
    );
}

#[test]
fn borrowed_response_body_methods_allocate_results_in_the_receivers_realm() {
    let mut window = window();
    window.vm.run_script(r#"
        var buffer,bytes,otherBuffer,cloned,cloneText;
        var response=new child.Response('payload');
        Response.prototype.arrayBuffer.call(response).then(function(value){buffer=value});
        Response.prototype.bytes.call(new child.Response('bytes')).then(function(value){bytes=value});
        child.Response.prototype.arrayBuffer.call(new Response('other')).then(function(value){otherBuffer=value});
        cloned=Response.prototype.clone.call(new child.Response('copy'));
        cloned.text().then(function(value){cloneText=value});
    "#).unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    check(
        &mut window,
        r#"
        buffer instanceof child.ArrayBuffer && !(buffer instanceof ArrayBuffer) && buffer.byteLength===7 &&
          bytes instanceof child.Uint8Array && !(bytes instanceof Uint8Array) && bytes.length===5 &&
          otherBuffer instanceof ArrayBuffer && !(otherBuffer instanceof child.ArrayBuffer) &&
          cloned instanceof child.Response && !(cloned instanceof Response) && cloneText==='copy'
    "#,
    );
}

#[test]
fn prototype_impostors_and_proxies_do_not_pass_fetch_interface_brands() {
    let mut window = window();
    check(
        &mut window,
        r#"
        [Object.create(child.Headers.prototype),new Proxy(new child.Headers(),{})].every(function(value){
          try{Headers.prototype.get.call(value,'x');return false}catch(error){return error instanceof TypeError}
        }) && [Object.create(child.Response.prototype),new Proxy(new child.Response('x'),{})].every(function(value){
          try{Response.prototype.clone.call(value);return false}catch(error){return error instanceof TypeError}
        })
    "#,
    );
}

#[test]
fn cross_realm_consumption_of_a_receivers_stream_does_not_lose_its_bytes() {
    let mut window = window();
    window
        .vm
        .run_script(
            r#"
        var response=new child.Response('streamed'), body=response.body, result, used, methodPromise;
        var getter=Object.getOwnPropertyDescriptor(Response.prototype,'bodyUsed').get;
        methodPromise=Response.prototype.arrayBuffer.call(response);
        methodPromise.then(function(value){result=value;used=getter.call(response)});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    check(
        &mut window,
        r#"
        methodPromise instanceof Promise && !(methodPromise instanceof child.Promise) &&
          body instanceof child.ReadableStream && result instanceof child.ArrayBuffer &&
          new Uint8Array(result).join(',')==='115,116,114,101,97,109,101,100' && used
    "#,
    );
}

#[test]
fn borrowed_response_clone_tees_a_receivers_stream_and_keeps_its_realm() {
    let mut window = window();
    window
        .vm
        .run_script(
            r#"
        var original=new child.Response('both branches'), stream=original.body;
        var cloned=Response.prototype.clone.call(original), first, second;
        Response.prototype.text.call(original).then(function(value){first=value});
        Response.prototype.text.call(cloned).then(function(value){second=value});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    check(
        &mut window,
        r#"
        stream instanceof child.ReadableStream && cloned instanceof child.Response &&
          first==='both branches' && second==='both branches'
    "#,
    );
}
