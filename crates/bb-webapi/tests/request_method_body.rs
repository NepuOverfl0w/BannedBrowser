//! Request method conversion and body rejection must not silently change intent.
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
fn primitive_method_values_are_converted_instead_of_ignored() {
    check(
        r#"
        [[null,'null'],[false,'false'],[true,'true'],[0,'0'],[42,'42'],[42n,'42']]
          .every(function(pair){return new Request('/',{method:pair[0]}).method===pair[1]}) &&
          new Request('/',{method:undefined}).method==='GET' &&
          new Request('/',{method:{toString(){return 'pOsT'}}}).method==='POST'
    "#,
    );
}

#[test]
fn invalid_converted_methods_throw_without_changing_input_state() {
    check(
        r#"
        var request=new Request('/',{method:'POST',body:'body'});
        var rejected=['',Symbol(),{toString(){return 'CONNECT'}},{toString(){return '\u0100'}}]
          .every(function(method){
            try{new Request(request,{method});return false}catch(error){return error instanceof TypeError}
          });
        rejected && !request.bodyUsed && request.method==='POST'
    "#,
    );
}

#[test]
fn inherited_byte_bodies_prevent_get_and_head_even_with_null_init_body() {
    check(
        r#"
        var request=new Request('/',{method:'POST',body:'body'});
        ['GET','HEAD'].every(function(method){
          return [undefined,null].every(function(body){
            try{new Request(request,{method,body});return false}catch(error){
              return error instanceof TypeError && !request.bodyUsed;
            }
          });
        }) && request.method==='POST'
    "#,
    );
}

#[test]
fn inherited_streams_are_not_locked_or_disturbed_by_failed_body_validation() {
    check(
        r#"
        var stream=new ReadableStream({start(controller){
          controller.enqueue(new Uint8Array([1,2]));controller.close();
        }});
        var request=new Request('/',{method:'POST',body:stream,duplex:'half'});
        var rejected=['GET','HEAD'].every(function(method){
          try{new Request(request,{method});return false}catch(error){
            return error instanceof TypeError && !request.bodyUsed && !stream.locked;
          }
        });
        rejected && request.body===stream && !request.bodyUsed && !stream.locked
    "#,
    );
}
