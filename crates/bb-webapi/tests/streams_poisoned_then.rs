//! Internal body byte completions must not consult author-controlled thenables.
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
    Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline))
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn internal_byte_arrays_neither_call_nor_read_object_prototype_then() {
    let mut window = window();
    window
        .vm
        .run_script(
            r#"
        var text, error, intercepted=0;
        var stream=new ReadableStream({start(controller){
          controller.enqueue(new TextEncoder().encode('actual bytes'));controller.close();
        }});
        var response=new Response(stream);
        Object.defineProperty(Object.prototype,'then',{configurable:true,get(){
          intercepted++;throw new Error('internal bytes exposed to thenable resolution');
        }});
        response.text().then(function(value){text=value},function(reason){error=reason});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    check(
        &mut window,
        "delete Object.prototype.then; text==='actual bytes' && error===undefined && intercepted===0",
    );
}

#[test]
fn foreign_receiver_internal_bytes_do_not_assimilate_its_prototypes_then() {
    let mut window = window();
    window.load_html("<!doctype html><body><iframe id=child></iframe></body>");
    window.settle_frames();
    window.vm.run_script(r#"
        var child=document.getElementById('child').contentWindow, text, error, intercepted=0;
        var response=new child.Response('foreign bytes'), stream=response.body;
        child.Object.defineProperty(child.Object.prototype,'then',{configurable:true,get(){
          intercepted++;throw new Error('foreign internal bytes were exposed');
        }});
        Response.prototype.text.call(response).then(function(value){text=value},function(reason){error=reason});
    "#).unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    check(
        &mut window,
        "delete child.Object.prototype.then; text==='foreign bytes' && error===undefined && intercepted===0",
    );
}

#[test]
fn author_javascript_promise_resolution_still_assimilates_inherited_thenables() {
    let mut window = window();
    window
        .vm
        .run_script(
            r#"
        var reads=0, calls=0, result;
        var prototype={get then(){reads++;return function(resolve){calls++;resolve('author value')}}};
        Promise.resolve(Object.create(prototype)).then(function(value){result=value});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    check(&mut window, "reads===1 && calls===1 && result==='author value'");
}
