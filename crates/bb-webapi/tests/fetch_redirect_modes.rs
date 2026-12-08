//! Redirect modes must change transport policy and filter manual responses.
use std::cell::RefCell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse, RedirectMode};
use bb_webapi::{Embedder, Window};

#[derive(Default)]
struct Network {
    requests: RefCell<Vec<HttpRequest>>,
}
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
        let status = match request.url.pathname().as_str() {
            "/redirect" => 302,
            "/not-modified" => 304,
            _ => 200,
        };
        let response = HttpResponse {
            url: request.url.clone(),
            status,
            status_text: "Internal status".into(),
            headers: vec![
                ("location".into(), "https://other.test/destination".into()),
                ("x-internal".into(), "hidden".into()),
            ],
            body: b"internal response bytes".to_vec(),
            body_error: None,
            timing: None,
        };
        self.requests.borrow_mut().push(request);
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
fn redirect_modes_are_validated_copied_cloned_and_overridden() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
        var request=new Request('/resource',{redirect:'manual'});
        var values=[request.redirect,new Request(request).redirect,request.clone().redirect,
          new Request(request,{redirect:'error'}).redirect,new Request('/').redirect];
        var invalid=['','invalid',null,0].every(function(redirect){
          try{new Request('/',{redirect});return false}catch(error){return error instanceof TypeError}
        });
        invalid && values.join(',')==='manual,manual,manual,error,follow'
    "#,
    );
}

#[test]
fn manual_redirects_hide_internal_data_but_retain_the_request_url() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        var response, clone, text, immutable=false;
        fetch('/redirect#fragment',{redirect:'manual'}).then(function(value){
          response=value;clone=value.clone();
          try{value.headers.set('x-test','no')}catch(error){immutable=error instanceof TypeError}
          return value.text();
        }).then(function(value){text=value});
    "#,
        )
        .unwrap();
    window.run_tasks();
    check(
        &mut window,
        r#"
        response.type==='opaqueredirect' && response.status===0 && response.statusText==='' &&
          response.url==='https://example.test/redirect' && !response.redirected &&
          response.body===null && !response.bodyUsed && Array.from(response.headers).length===0 &&
          clone.type==='opaqueredirect' && clone.url===response.url && clone.body===null &&
          immutable && text===''
    "#,
    );
    assert_eq!(network.requests.borrow()[0].redirect, RedirectMode::Manual);
}

#[test]
fn error_mode_rejects_redirects_but_not_ordinary_or_not_modified_responses() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        var rejected=false, ordinary=false, notModified=false;
        fetch('/redirect',{redirect:'error'}).catch(function(error){rejected=error instanceof TypeError});
        fetch('/ordinary',{redirect:'error'}).then(function(value){ordinary=value.status===200});
        fetch('/not-modified',{redirect:'error'}).then(function(value){notModified=value.status===304});
    "#,
        )
        .unwrap();
    window.run_tasks();
    check(&mut window, "rejected && ordinary && notModified");
    // The Fetch layer applies the error mode; the transport never follows a redirect.
    assert!(network.requests.borrow().iter().all(|request| request.redirect == RedirectMode::Manual));
}

#[test]
fn streamed_upload_preserves_manual_mode_and_actual_body_bytes() {
    let (mut window, network) = window();
    window.vm.run_script(r#"
        var response;
        var body=new ReadableStream({start(controller){controller.enqueue(new Uint8Array([7,8]));controller.close()}});
        fetch('/redirect',{method:'POST',body,duplex:'half',redirect:'manual'}).then(function(value){response=value});
    "#).unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    check(&mut window, "response.type==='opaqueredirect'");
    let requests = network.requests.borrow();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].redirect, RedirectMode::Manual);
    assert_eq!(requests[0].body.as_deref(), Some(&[7, 8][..]));
}

#[test]
fn foreign_requests_keep_redirect_mode_through_copying_and_borrowed_getters() {
    let (mut window, network) = window();
    window.load_html("<!doctype html><iframe id=child></iframe>");
    window.settle_frames();
    check(
        &mut window,
        r#"
        var child=document.getElementById('child').contentWindow;
        var request=new child.Request(new Request('/redirect',{redirect:'manual'})).clone();
        var get=Object.getOwnPropertyDescriptor(Request.prototype,'redirect').get;
        fetch(request);
        get.call(request)==='manual' && request instanceof child.Request
    "#,
    );
    window.run_tasks();
    assert_eq!(network.requests.borrow()[0].redirect, RedirectMode::Manual);
}
