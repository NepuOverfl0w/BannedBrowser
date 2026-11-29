//! Blob URL records retain resolved entries; revocation only affects new parses.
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

fn check(setup: &str, assertion: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><iframe id=child></iframe>");
    window.settle_frames();
    window.vm.run_script(setup).unwrap();
    window.vm.collect_garbage();
    window.vm.run_jobs();
    window.run_tasks();
    let result = window.vm.run_script(assertion);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn requests_and_clones_keep_blob_entries_after_revocation_and_gc() {
    check(
        r#"
        var values=[], rejected=false;
        var url=URL.createObjectURL(new Blob(['retained'],{type:'text/custom'}));
        var request=new Request(url);
        URL.revokeObjectURL(url);
        var copied=new Request(request), cloned=request.clone();
        for(var input of [request,copied,cloned]){
          fetch(input).then(function(response){
            if(response.headers.get('content-type')!=='text/custom')throw 'lost type';
            return response.text();
          }).then(function(text){values.push(text)});
        }
        fetch(url).catch(function(error){rejected=error instanceof TypeError});
        request=copied=cloned=null;
    "#,
        "rejected && values.length===3 && values.every(function(value){return value==='retained'})",
    );
}

#[test]
fn fetch_resolves_blob_before_returning_to_author_script() {
    check(
        r#"
        var result, rejected=false;
        var url=URL.createObjectURL(new Blob(['captured at fetch']));
        fetch(url).then(function(response){return response.text()}).then(function(text){result=text});
        URL.revokeObjectURL(url);
        fetch(url).catch(function(error){rejected=error instanceof TypeError});
    "#,
        "result==='captured at fetch' && rejected",
    );
}

#[test]
fn xhr_open_captures_entries_for_sync_and_async_reads() {
    check(r#"
        var url=URL.createObjectURL(new Blob(['opened']));
        var sync=new XMLHttpRequest(), async=new XMLHttpRequest();
        sync.open('GET',url,false);async.open('GET',url);
        URL.revokeObjectURL(url);
        sync.send();async.send();
    "#,"sync.status===200 && sync.responseText==='opened' && async.status===200 && async.responseText==='opened'");
}

#[test]
fn fragments_resolve_but_do_not_revoke_and_query_changes_do_not_match() {
    check(
        r#"
        var result, rejected=0;
        var url=URL.createObjectURL(new Blob(['fragment']));
        URL.revokeObjectURL(url+'#suffix');
        fetch(url+'#suffix').then(function(response){return response.text()}).then(function(text){result=text});
        for(var input of [url+'?different',url+'/different']){
          fetch(input).catch(function(error){if(error instanceof TypeError)rejected++});
        }
    "#,
        "result==='fragment' && rejected===2",
    );
}

#[test]
fn foreign_request_construction_preserves_the_resolved_entry() {
    check(
        r#"
        var result;
        var url=URL.createObjectURL(new Blob(['cross-realm entry']));
        var request=new Request(url);
        URL.revokeObjectURL(url);
        var child=document.getElementById('child').contentWindow;
        var foreign=new child.Request(request).clone();
        fetch(foreign).then(function(response){return response.text()}).then(function(text){result=text});
    "#,
        "result==='cross-realm entry'",
    );
}

#[test]
fn request_url_resolution_precedes_init_getters_that_revoke_it() {
    check(
        r#"
        var result;
        var url=URL.createObjectURL(new Blob(['before options']));
        var request=new Request(url,{get mode(){URL.revokeObjectURL(url);return 'cors'}});
        fetch(request).then(function(response){return response.text()}).then(function(text){result=text});
    "#,
        "result==='before options'",
    );
}
