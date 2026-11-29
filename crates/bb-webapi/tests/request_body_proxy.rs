//! A copied Request owns a new stream, not a used-bit imitation of transfer.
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

fn run(window: &mut Window, source: &str) {
    if let Err(error) = window.vm.run_script(source) {
        panic!("{}", window.vm.describe(&error));
    }
    window.vm.run_jobs();
    window.run_tasks();
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn copying_preserves_source_stream_identity_and_transfers_actual_bytes() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var request=new Request('/',{method:'POST',body:'copied bytes'});
        var original=request.body,copy=new Request(request),result;
        var transferred=request.body===original && copy.body!==original &&
          request.bodyUsed && original.locked && !copy.bodyUsed;
        copy.text().then(function(value){result=value});
    "#,
    );
    check(&mut window, "transferred && result==='copied bytes' && copy.bodyUsed && request.body===original");
}

#[test]
fn replacing_a_used_body_does_not_reuse_or_reconsume_the_original() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var request=new Request('/',{method:'POST',body:'original'}),result,rejected=0;
        request.text();
        for(var init of [{},{body:null}]){
          try{new Request(request,init)}catch(error){if(error instanceof TypeError)rejected++}
        }
        var replacement=new Request(request,{body:'replacement'});
        replacement.text().then(function(value){result=value});
    "#,
    );
    check(&mut window, "rejected===2 && result==='replacement' && request.bodyUsed");
}

#[test]
fn a_proxy_retains_backpressure_and_propagates_cancellation() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var pulls=0,cancelled,readerResult,cancelResult;
        var source=new ReadableStream({
          pull(controller){pulls++;controller.enqueue(new Uint8Array([pulls]))},
          cancel(reason){cancelled=reason}
        },{highWaterMark:0});
        var request=new Request('/',{method:'POST',body:source,duplex:'half'});
        var copy=new Request(request),untouched=pulls===0 && source.locked && request.bodyUsed;
    "#,
    );
    // The identity transform prefetches one chunk, not the entire source.
    check(&mut window, "untouched && pulls===1");
    run(
        &mut window,
        r#"
        var reader=copy.body.getReader();
        reader.read().then(function(value){readerResult=value.value[0]});
    "#,
    );
    check(&mut window, "pulls===2 && readerResult===1");
    run(&mut window, "reader.cancel('stop').then(function(){cancelResult=true});");
    check(&mut window, "cancelled==='stop' && cancelResult && pulls===2 && !source.locked");
}

#[test]
fn cancelling_a_proxy_with_a_pending_read_closes_the_reader_without_an_extra_error() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var source=new ReadableStream({}, {highWaterMark:0}),readClosed=false,cancelled=false;
        var copy=new Request(new Request('/',{method:'POST',body:source,duplex:'half'}));
        var reader=copy.body.getReader();
        reader.read().then(function(result){readClosed=result.done});
        reader.cancel('pending').then(function(){cancelled=true});
    "#,
    );
    check(&mut window, "readClosed && cancelled && !source.locked");
}

#[test]
fn proxy_errors_reject_consumption_with_the_original_reason() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var reason={message:'source error'},caught;
        var source=new ReadableStream({pull(controller){controller.error(reason)}},{highWaterMark:0});
        var request=new Request('/',{method:'POST',body:source,duplex:'half'}),copy=new Request(request);
        copy.text().catch(function(error){caught=error});
    "#,
    );
    check(&mut window, "caught===reason && request.bodyUsed && !source.locked");
}

#[test]
fn third_realm_streams_are_branded_by_internal_slots_and_proxy_into_the_constructor_realm() {
    let mut window = window();
    window.load_html("<!doctype html><iframe id=left></iframe><iframe id=right></iframe>");
    window.settle_frames();
    run(
        &mut window,
        r#"
        var left=document.getElementById('left').contentWindow;
        var right=document.getElementById('right').contentWindow;
        var stream=new left.ReadableStream({start(controller){
          controller.enqueue(new Uint8Array([65,66]));controller.close();
        }});
        var original=new Request('/',{method:'POST',body:stream,duplex:'half'});
        var copy=new right.Request(original),result;
        var identity=original.body===stream && copy.body instanceof right.ReadableStream &&
          original.bodyUsed && stream.locked && !copy.bodyUsed;
        copy.text().then(function(text){result=text});
    "#,
    );
    window.vm.collect_garbage();
    check(&mut window, "identity && result==='AB' && copy.bodyUsed");
}

#[test]
fn proxy_creation_does_not_call_public_stream_methods_or_accept_prototype_impostors() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var source=new ReadableStream({start(controller){
          controller.enqueue(new Uint8Array([65]));controller.close();
        }});
        var request=new Request('/',{method:'POST',body:source,duplex:'half'});
        for(var method of ['getReader','pipeTo','pipeThrough','tee']){
          ReadableStream.prototype[method]=function(){throw new Error('public method was called')};
        }
        globalThis.TransformStream=function(){throw new Error('public constructor was called')};
        var copy=new Request(request),text;
        copy.text().then(function(value){text=value});
        var fake=Object.create(ReadableStream.prototype),fakeText;
        new Request('/',{method:'POST',body:fake}).text().then(function(value){fakeText=value});
    "#,
    );
    check(&mut window, "text==='A' && fakeText==='[object ReadableStream]'");
}

#[test]
fn unconsumed_proxies_keep_the_source_and_private_reader_alive_across_gc() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var copy=(function(){
          var request=new Request('/',{method:'POST',body:'survives GC'});
          return new Request(request);
        })();
        var result;
    "#,
    );
    window.vm.collect_garbage();
    run(&mut window, "copy.text().then(function(text){result=text});");
    check(&mut window, "result==='survives GC' && copy.bodyUsed");
}

#[test]
fn exposing_or_proxying_a_byte_body_does_not_turn_it_into_a_sourceless_no_cors_body() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var original=new Request('/',{method:'POST',mode:'no-cors',body:'byte source'});
        var stream=original.body;
        var copy=new Request(original),copyAgain=new Request(copy).clone(),result;
        copyAgain.text().then(function(text){result=text});
    "#,
    );
    check(
        &mut window,
        "result==='byte source' && original.body===stream && original.bodyUsed && copy.bodyUsed",
    );
}
