//! Blob.textStream decodes incrementally with private UTF-8 stream machinery.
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

fn check(setup: &str, assertion: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.vm.run_script(setup).unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    let result = window.vm.run_script(assertion);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn text_stream_preserves_split_utf8_and_flushes_incomplete_sequences() {
    check(
        r#"
        var result, error, chunks=[];
        var bytes=new Uint8Array(65540);bytes.fill(97);
        bytes.set([0xe2,0x82,0xac,0xe2,0x82],65535);
        var stream=new Blob([bytes]).textStream(), reader=stream.getReader();
        async function consume(){
          while(true){var item=await reader.read();if(item.done)break;chunks.push(item.value)}
          result=chunks.join('');
        }
        consume().catch(function(value){error=value});
    "#,
        r#"error===undefined && result==='a'.repeat(65535)+'\u20ac\ufffd' && chunks.length>1"#,
    );
}

#[test]
fn text_stream_uses_utf8_and_strips_only_one_leading_utf8_bom() {
    check(
        r#"
        var results=[];
        async function read(blob){var text='';for await(var chunk of blob.textStream())text+=chunk;return text}
        read(new Blob([new Uint8Array([239,187,191,239,187,191,97])])).then(function(value){results[0]=value});
        read(new Blob([new Uint8Array([255,254,97,0])],{type:'text/plain;charset=utf-16le'}))
          .then(function(value){results[1]=value});
    "#,
        r#"results[0]==='\ufeffa' && results[1]==='\ufffd\ufffda\0'"#,
    );
}

#[test]
fn empty_streams_finish_and_cancelled_streams_do_not_produce_more_chunks() {
    check(
        r#"
        var emptyDone=false, cancelDone=false, doneAfterCancel=false;
        new Blob().textStream().getReader().read().then(function(item){emptyDone=item.done});
        var stream=new Blob(['x'.repeat(200000)]).textStream();
        stream.cancel('stop').then(function(){cancelDone=true});
        stream.getReader().read().then(function(item){doneAfterCancel=item.done});
    "#,
        "emptyDone && cancelDone && doneAfterCancel",
    );
}

#[test]
fn text_stream_does_not_call_replaced_global_constructors_or_public_stream_methods() {
    check(
        r#"
        var read, error, blob=new Blob(['unmodified']);
        var NativeStream=ReadableStream;
        globalThis.ReadableStream=function(){throw 'replaced stream'};
        globalThis.TextDecoder=function(){throw 'replaced decoder'};
        globalThis.TextDecoderStream=function(){throw 'replaced transform'};
        NativeStream.prototype.pipeThrough=function(){throw 'replaced pipeThrough'};
        blob.stream=function(){throw 'replaced Blob stream'};
        var stream=blob.textStream();
        var rejected=0;
        for(var receiver of [{},Object.create(Blob.prototype),new Proxy(blob,{})]){
          try{Blob.prototype.textStream.call(receiver)}
          catch(reason){if(reason instanceof TypeError)rejected++}
        }
        stream.getReader().read().then(function(item){read=item.value},function(value){error=value});
    "#,
        "read==='unmodified' && error===undefined && rejected===3 && stream instanceof NativeStream",
    );
}
