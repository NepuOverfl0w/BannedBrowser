//! WebIDL conversion precedes Fetch validation and byte extraction.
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
fn implemented_members_are_read_once_in_lexicographic_order_with_immediate_conversion() {
    check(
        r#"
        var log=[],init={};
        var names=['body','cache','credentials','duplex','headers','integrity','keepalive','method','mode',
          'priority','redirect','referrer','referrerPolicy','signal','window'];
        var values={body:{toString(){log.push('body string');return 'payload'}},
          cache:'default',credentials:'omit',duplex:'half',
          headers:{'x-test':{toString(){log.push('header string');return 'value'}}},
          integrity:{toString(){log.push('integrity string');return ''}},keepalive:false,
          method:{toString(){log.push('method string');return 'POST'}},
          mode:'same-origin',priority:'low',redirect:'error',referrer:'',referrerPolicy:'origin',
          signal:null,window:null};
        for(let name of names)Object.defineProperty(init,name,{get(){log.push(name);return values[name]}});
        var request=new Request('/',init);
        log.join('|')==='body|body string|cache|credentials|duplex|headers|header string|integrity|integrity string|keepalive|method|method string|mode|priority|redirect|referrer|referrerPolicy|signal|window' &&
          request.method==='POST' && request.headers.get('x-test')==='value'
    "#,
    );
}

#[test]
fn body_string_conversion_precedes_enum_validation_and_propagates_the_original_error() {
    check(
        r#"
        var reason={},caught=false,later=false;
        try{new Request('/',{body:{toString(){throw reason}},
          get cache(){later=true;return 'invalid'}})}catch(error){caught=error===reason}
        caught && !later
    "#,
    );
}

#[test]
fn enum_conversion_stops_at_the_first_invalid_member_but_method_syntax_waits() {
    check(
        r#"
        var modeRead=false,windowRead=false,badMode=false,badMethod=false;
        try{new Request('/',{cache:'invalid',get mode(){modeRead=true}})}
          catch(error){badMode=error instanceof TypeError}
        try{new Request('/',{method:'not a method',get window(){windowRead=true;return null}})}
          catch(error){badMethod=error instanceof TypeError}
        var byteString=false,afterByteString=false;
        try{new Request('/',{method:'\u0100',get mode(){afterByteString=true}})}
          catch(error){byteString=error instanceof TypeError}
        badMode && !modeRead && badMethod && windowRead && byteString && !afterByteString
    "#,
    );
}

#[test]
fn navigate_mode_and_get_body_validation_wait_for_later_dictionary_getters() {
    check(
        r#"
        var visited=0,rejected=0;
        for(var init of [
          {mode:'navigate',get redirect(){visited++;return 'follow'}},
          {body:'body',method:'GET',get signal(){visited++;return null}}
        ]){
          try{new Request('/',init)}catch(error){if(error instanceof TypeError)rejected++}
        }
        visited===2 && rejected===2
    "#,
    );
}

#[test]
fn header_conversion_snapshots_strings_before_later_getters_but_buffer_bytes_are_extracted_afterward() {
    check(
        r#"
        var headers={'x-test':'before'},bytes=new Uint8Array([1]),request;
        request=new Request('/',{method:'POST',body:bytes,headers,
          get integrity(){headers['x-test']='after';bytes[0]=9;return ''}});
        var result;
        request.arrayBuffer().then(function(buffer){result=new Uint8Array(buffer)[0]});
        request.headers.get('x-test')==='before'
    "#,
    );
    // A separate asynchronous check below verifies the bytes, not just headers.
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window
        .vm
        .run_script(
            r#"
        var bytes=new Uint8Array([1]),result;
        var request=new Request('/',{method:'POST',body:bytes,get integrity(){bytes[0]=9;return ''}});
        request.arrayBuffer().then(function(buffer){result=new Uint8Array(buffer)[0]});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    assert!(matches!(window.vm.run_script("result===9"), Ok(Value::Bool(true))));
}

#[test]
fn dictionary_type_signal_brand_and_window_constraints_are_enforced() {
    check(
        r#"
        var rejected=[false,true,0,'',Symbol()].every(function(init){
          try{new Request('/',init);return false}catch(error){return error instanceof TypeError}
        });
        var signals=[false,1,{},new Proxy(new AbortController().signal,{})].every(function(signal){
          var later=false,threw=false;
          try{new Request('/',{signal,get window(){later=true;return null}})}
            catch(error){threw=error instanceof TypeError}
          return threw && !later;
        });
        var windows=[0,false,{},''].every(function(window){
          try{new Request('/',{window});return false}catch(error){return error instanceof TypeError}
        });
        var child=document.getElementById('child').contentWindow,foreign=new child.AbortController();
        rejected && signals && windows && !new Request('/',{signal:foreign.signal}).signal.aborted &&
          new Request('/',null).method==='GET' && new Request('/',undefined).method==='GET'
    "#,
    );
}

#[test]
fn priority_and_window_members_participate_in_nonempty_init_referrer_reset() {
    check(
        r#"
        var request=new Request('/',{referrer:'/original',referrerPolicy:'origin'});
        var invalid=false;
        try{new Request('/',{priority:'invalid'})}catch(error){invalid=error instanceof TypeError}
        invalid && [ {priority:'low'}, {window:null} ].every(function(init){
          var copy=new Request(request,init);
          return copy.referrer==='about:client' && copy.referrerPolicy==='';
        }) && [{priority:undefined},{window:undefined},{unknown:true}].every(function(init){
          return new Request(request,init).referrer===request.referrer;
        })
    "#,
    );
}

#[test]
fn conversion_failure_leaves_an_input_stream_unlocked_and_undisturbed() {
    check(
        r#"
        var source=new ReadableStream(),request=new Request('/',{
          method:'POST',body:source,duplex:'half'
        }),reason={},caught=false;
        try{new Request(request,{get headers(){throw reason}})}catch(error){caught=error===reason}
        caught && !source.locked && !request.bodyUsed && request.body===source
    "#,
    );
}

#[test]
fn input_live_headers_are_copied_after_init_conversion_and_failures_do_not_consume_its_body() {
    check(
        r#"
        var request=new Request('/',{method:'POST',body:'payload',headers:{'x-test':'before'}});
        var stream,copy=new Request(request,{get integrity(){
          request.headers.set('x-test','after');
          stream=request.body;
          return '';
        }});
        copy.headers.get('x-test')==='after' && request.body===stream && stream.locked && request.bodyUsed
    "#,
    );
}

#[test]
fn integrity_dom_string_keeps_lone_surrogates_while_referrer_uses_a_usv_string() {
    check(
        r#"
        var text='sha256-invalid-\ud800',request=new Request('/',{integrity:text});
        request.integrity===text && request.clone().integrity===text &&
          new Request(request).integrity===text &&
          new Request('/',{referrer:'/\ud800'}).referrer==='https://example.test/%EF%BF%BD'
    "#,
    );
}
