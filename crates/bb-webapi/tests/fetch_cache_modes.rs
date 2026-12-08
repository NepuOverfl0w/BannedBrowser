//! Request.cache state and effective transport policy survive copies and uploads.
use std::cell::RefCell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{CacheMode, HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

#[derive(Default)]
struct Network(RefCell<Vec<HttpRequest>>);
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
        let response = HttpResponse {
            url: request.url.clone(),
            status: 200,
            status_text: "OK".into(),
            headers: vec![],
            body: b"response".to_vec(),
            body_error: None,
            timing: None,
        };
        self.0.borrow_mut().push(request);
        Ok(response)
    }
}

fn window() -> (Window, Rc<Network>) {
    let network = Rc::new(Network::default());
    (Window::new(Url::parse("https://example.test/").unwrap(), network.clone()), network)
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn cache_modes_are_validated_copied_cloned_and_overridden() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
        var modes=['default','no-store','reload','no-cache','force-cache','only-if-cached'];
        var copies=modes.every(function(cache){
          var request=new Request('/',{cache,mode:'same-origin'});
          return request.cache===cache && request.clone().cache===cache &&
            new Request(request).cache===cache && new Request(request,{cache:'reload'}).cache==='reload';
        });
        var invalid=['','invalid',null,0].every(function(cache){
          try{new Request('/',{cache});return false}catch(error){return error instanceof TypeError}
        });
        copies && invalid && new Request('/').cache==='default'
    "#,
    );
}

#[test]
fn cache_only_requires_same_origin_even_when_inherited_or_mode_is_overridden() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
        var request=new Request('/',{cache:'only-if-cached',mode:'same-origin'});
        var inputs=[
          ['/',{cache:'only-if-cached'}],
          ['/',{cache:'only-if-cached',mode:'no-cors'}],
          [request,{mode:'cors'}],
          [new Request('/'),{cache:'only-if-cached'}]
        ];
        inputs.every(function(input){
          try{new Request(input[0],input[1]);return false}catch(error){return error instanceof TypeError}
        }) && new Request(request,{mode:'cors',cache:'default'}).cache==='default'
    "#,
    );
}

#[test]
fn buffered_fetches_pass_each_selected_mode_to_transport() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        ['default','no-store','reload','no-cache','force-cache','only-if-cached'].forEach(function(cache){
          fetch('/resource',{cache,mode:'same-origin'});
        });
    "#,
        )
        .unwrap();
    window.run_tasks();
    let requests = network.0.borrow();
    let actual: Vec<_> = requests.iter().map(|request| request.cache).collect();
    assert_eq!(
        actual,
        [
            CacheMode::Default,
            CacheMode::NoStore,
            CacheMode::Reload,
            CacheMode::NoCache,
            CacheMode::ForceCache,
            CacheMode::OnlyIfCached
        ]
    );
    assert_eq!(requests[5].allowed_origin, Some(Url::parse("https://example.test/").unwrap().origin()));
}

#[test]
fn streamed_upload_preserves_the_selected_cache_mode() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        var stream=new ReadableStream({start(controller){
          controller.enqueue(new Uint8Array([7,8]));controller.close();
        }});
        fetch('/upload',{method:'POST',body:stream,duplex:'half',cache:'no-store'});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    let requests = network.0.borrow();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].cache, CacheMode::NoStore);
    assert_eq!(requests[0].body.as_deref(), Some(&[7, 8][..]));
}

#[test]
fn foreign_requests_and_borrowed_getters_preserve_cache_policy() {
    let (mut window, network) = window();
    window.load_html("<!doctype html><iframe id=child></iframe>");
    window.settle_frames();
    check(
        &mut window,
        r#"
        var child=document.getElementById('child').contentWindow;
        var request=new child.Request(new Request('/',{cache:'no-store'})).clone();
        var getter=Object.getOwnPropertyDescriptor(Request.prototype,'cache').get;
        fetch(request);
        request instanceof child.Request && getter.call(request)==='no-store'
    "#,
    );
    window.run_tasks();
    assert_eq!(network.0.borrow()[0].cache, CacheMode::NoStore);
}
