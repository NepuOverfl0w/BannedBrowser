//! Fetch §5.5: constructor and static json() share response initialization.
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
fn check(source: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn constructor_and_json_reject_invalid_reason_phrases_and_non_byte_text() {
    check(
        r#"
        var bad=['\r','\n','\0','\x01','\x7f','\u0100','\ud800'];
        var rejected=bad.every(function(statusText){
          return [function(){new Response(null,{statusText})},function(){Response.json(null,{statusText})}].every(function(f){
            try{f();return false}catch(error){return error instanceof TypeError}
          });
        });
        rejected && new Response(null,{statusText:' \tOK\xff '}).statusText===' \tOK\xff ' &&
          Response.json(1,{statusText:' \tOK\xff '}).statusText===' \tOK\xff '
    "#,
    );
}

#[test]
fn static_json_respects_init_fields_and_only_supplies_an_absent_content_type() {
    check(
        r#"
        var response=Response.json({ready:true},{status:201,statusText:'Created',headers:{
          'content-type':'application/custom+json','x-extra':'kept','set-cookie':'hidden=1'
        }});
        response.status===201 && response.statusText==='Created' &&
          response.headers.get('content-type')==='application/custom+json' &&
          response.headers.get('x-extra')==='kept' && !response.headers.has('set-cookie') &&
          Response.json(null).headers.get('content-type')==='application/json'
    "#,
    );
}

#[test]
fn null_body_status_checks_include_streams_and_static_json() {
    check(
        r#"
        [204,205,304].every(function(status){
          var nullResponse=new Response(null,{status});
          return nullResponse.body===null && [
            function(){new Response('',{status})},
            function(){new Response(new ReadableStream(),{status})},
            function(){Response.json(null,{status})}
          ].every(function(f){try{f();return false}catch(error){return error instanceof TypeError}});
        })
    "#,
    );
}

#[test]
fn responseinit_converts_members_before_serialization_and_validation() {
    check(
        r#"
        var log=[];
        var init={
          get headers(){log.push('headers');return {get x(){log.push('header value');return 'ok'}}},
          get status(){log.push('status');return {valueOf(){log.push('status value');return 99}}},
          get statusText(){log.push('statusText');return {toString(){log.push('statusText value');return 'ok'}}}
        };
        var range=false;
        try{Response.json({toJSON(){log.push('serialize');return 1}},init)}
        catch(error){range=error instanceof RangeError}
        range && log.join(',')==='headers,header value,status,status value,statusText,statusText value,serialize'
    "#,
    );
}

#[test]
fn invalid_headersinit_bytestring_keys_throw_before_other_dictionary_members() {
    check(
        r#"
        var read=false, rejected=false;
        try{Response.json(null,{headers:{'\u0100':'invalid'},get status(){read=true;return 200}})}
        catch(error){rejected=error instanceof TypeError}
        rejected && !read
    "#,
    );
}

#[test]
fn dictionary_conversion_precedes_unusable_stream_body_validation() {
    check(
        r#"
        var stream=new ReadableStream(), reader=stream.getReader(), converted=false, rejected=false;
        try{new Response(stream,{get statusText(){converted=true;return 'ok'}})}
        catch(error){rejected=error instanceof TypeError}
        reader.releaseLock();
        converted && rejected
    "#,
    );
}
