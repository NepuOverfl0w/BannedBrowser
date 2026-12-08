//! Integrity metadata must verify actual response bytes before exposing them.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

struct Network;
impl Embedder for Network {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        Ok(HttpResponse {
            status: if request.url.pathname() == "/redirect" { 302 } else { 200 },
            url: request.url,
            status_text: "OK".into(),
            headers: vec![("location".into(), "https://other.test/destination".into())],
            body: b"abc".to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

fn window() -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Network));
    window
        .vm
        .run_script(
            r#"
        var good='sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=';
        var bad='sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=';
        var empty='sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=';
    "#,
        )
        .unwrap();
    window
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
fn integrity_metadata_is_converted_copied_cloned_and_overridden() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var request=new Request('/',{integrity:{toString(){return good}}}),threw=false;
        try{new Request('/',{integrity:Symbol()})}catch(error){threw=error instanceof TypeError}
        threw && request.integrity===good && request.clone().integrity===good &&
          new Request(request).integrity===good && new Request(request,{integrity:bad}).integrity===bad &&
          new Request('/').integrity==='' && new Request('/',{integrity:null}).integrity==='null'
    "#,
    );
}

#[test]
fn matching_bytes_are_exposed_and_mismatches_reject_without_exposing_a_response() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var text,rejected=false,exposed=false;
        fetch('/resource',{integrity:good}).then(function(response){return response.text()})
          .then(function(value){text=value});
        fetch('/resource',{integrity:bad}).then(function(){exposed=true},function(error){
          rejected=error instanceof TypeError;
        });
    "#,
    );
    check(&mut window, "text==='abc' && rejected && !exposed");
}

#[test]
fn strongest_algorithm_and_unknown_metadata_rules_are_enforced() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var unknown=false,strongerRejected=false,alternative=false;
        fetch('/resource',{integrity:'unknown-value'}).then(function(){unknown=true});
        fetch('/resource',{integrity:good+' sha512-invalid'}).catch(function(error){
          strongerRejected=error instanceof TypeError;
        });
        fetch('/resource',{integrity:bad+' '+good+'?future-option'}).then(function(){alternative=true});
    "#,
    );
    check(&mut window, "unknown && strongerRejected && alternative");
}

#[test]
fn opaque_and_manual_redirect_responses_cannot_satisfy_nonempty_integrity() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var rejected=0,opaque;
        for(var integrity of [good,'unknown-value']){
          fetch('https://other.test/resource',{mode:'no-cors',integrity})
            .catch(function(error){if(error instanceof TypeError)rejected++});
        }
        fetch('/redirect',{redirect:'manual',integrity:good})
          .catch(function(error){if(error instanceof TypeError)rejected++});
        fetch('https://other.test/resource',{mode:'no-cors',integrity:''})
          .then(function(response){opaque=response.type});
    "#,
    );
    check(&mut window, "rejected===3 && opaque==='opaque'");
}

#[test]
fn streamed_uploads_and_request_body_proxies_keep_response_integrity_requirements() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var passed=false,rejected=false;
        for(var integrity of [good,bad]){
          var stream=new ReadableStream({start(controller){
            controller.enqueue(new Uint8Array([7,8]));controller.close();
          }});
          var request=new Request('/upload',{method:'POST',body:stream,duplex:'half',integrity});
          fetch(new Request(request)).then(function(){passed=true},function(error){
            rejected=error instanceof TypeError;
          });
        }
    "#,
    );
    check(&mut window, "passed && rejected");
}

#[test]
fn foreign_request_slots_and_borrowed_integrity_getters_do_not_skip_verification() {
    let mut window = window();
    window.load_html("<!doctype html><iframe id=child></iframe>");
    window.settle_frames();
    run(
        &mut window,
        r#"
        var child=document.getElementById('child').contentWindow;
        var request=new child.Request(new Request('/resource',{integrity:bad})).clone(),rejected=false;
        var getter=Object.getOwnPropertyDescriptor(Request.prototype,'integrity').get;
        var metadata=getter.call(request);
        fetch(request).catch(function(error){rejected=error instanceof TypeError});
    "#,
    );
    check(&mut window, "metadata===bad && rejected");
}

#[test]
fn blob_url_bytes_are_verified_even_after_revocation() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var url=URL.createObjectURL(new Blob(['abc']));
        var request=new Request(url,{integrity:good}),text,rejected=false;
        URL.revokeObjectURL(url);
        fetch(request).then(function(response){return response.text()}).then(function(value){text=value});
        fetch(new Request(request,{integrity:bad})).catch(function(error){rejected=error instanceof TypeError});
    "#,
    );
    check(&mut window, "text==='abc' && rejected");
}

#[test]
fn head_verifies_the_null_body_not_embedder_supplied_representation_bytes() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var passed=false,rejected=false;
        fetch('/resource',{method:'HEAD',integrity:empty})
          .then(function(response){passed=response.body===null});
        fetch('/resource',{method:'HEAD',integrity:good})
          .catch(function(error){rejected=error instanceof TypeError});
    "#,
    );
    check(&mut window, "passed && rejected");
}
