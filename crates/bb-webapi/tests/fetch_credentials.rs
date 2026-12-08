//! Credentials modes persist in Requests and reach Fetch/XHR transport.
use std::cell::RefCell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{Credentials, HttpRequest, HttpResponse};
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
        // other.test allows example.test's requests, with credentials (Fetch §4.9).
        let response = HttpResponse {
            url: request.url.clone(),
            status: 200,
            status_text: "OK".into(),
            headers: vec![
                ("access-control-allow-origin".into(), "https://example.test".into()),
                ("access-control-allow-credentials".into(), "true".into()),
            ],
            body: vec![],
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

#[test]
fn credentials_are_validated_copied_cloned_and_overridden() {
    let (mut window, _) = window();
    let result = window.vm.run_script(
        r#"
        var request=new Request('/resource',{credentials:'omit'});
        var values=[request.credentials,new Request(request).credentials,request.clone().credentials,
          new Request(request,{credentials:'include'}).credentials,new Request('/').credentials];
        var invalid=['','invalid',null,3].every(function(credentials){
          try{new Request('/',{credentials});return false}catch(error){return error instanceof TypeError}
        });
        invalid && values.join(',')==='omit,omit,omit,include,same-origin'
    "#,
    );
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn fetch_transport_retains_the_initiating_origin_for_both_same_and_cross_origin_urls() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        fetch('/same');
        fetch('https://other.test/cross');
        fetch('https://other.test/omitted',{credentials:'omit'});
        fetch('https://other.test/included',{credentials:'include'});
    "#,
        )
        .unwrap();
    window.run_tasks();
    let modes: Vec<_> = network.requests.borrow().iter().map(|request| request.credentials.clone()).collect();
    let same = Credentials::SameOrigin(Url::parse("https://example.test/").unwrap().origin());
    assert_eq!(modes, vec![same.clone(), same, Credentials::Omit, Credentials::Include]);
}

#[test]
fn streamed_upload_keeps_its_credentials_mode_after_body_consumption() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        var body=new ReadableStream({start(controller){
          controller.enqueue(new Uint8Array([1,2,3]));controller.close();
        }});
        fetch('/upload',{method:'POST',body,duplex:'half',credentials:'omit'});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    let requests = network.requests.borrow();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].credentials, Credentials::Omit);
    assert_eq!(requests[0].body.as_deref(), Some(&[1, 2, 3][..]));
}

#[test]
fn xhr_with_credentials_switches_from_same_origin_to_include() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        var normal=new XMLHttpRequest();normal.open('GET','https://other.test/normal',false);normal.send();
        var include=new XMLHttpRequest();include.open('GET','https://other.test/include',false);
        include.withCredentials=true;include.send();
    "#,
        )
        .unwrap();
    let requests = network.requests.borrow();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].credentials,
        Credentials::SameOrigin(Url::parse("https://example.test/").unwrap().origin())
    );
    assert_eq!(requests[1].credentials, Credentials::Include);
}

#[test]
fn credentials_survive_foreign_request_construction_and_borrowed_getters() {
    let (mut window, network) = window();
    window.load_html("<!doctype html><iframe id=child></iframe>");
    window.settle_frames();
    let result = window.vm.run_script(
        r#"
        var child=document.getElementById('child').contentWindow;
        var request=new Request('/resource',{credentials:'omit'});
        var foreign=new child.Request(request).clone();
        var get=Object.getOwnPropertyDescriptor(Request.prototype,'credentials').get;
        var same=get.call(foreign)==='omit' && foreign instanceof child.Request;
        fetch(foreign);
        same
    "#,
    );
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
    window.run_tasks();
    assert_eq!(network.requests.borrow().len(), 1);
    assert_eq!(network.requests.borrow()[0].credentials, Credentials::Omit);
}

#[test]
fn buffered_and_streamed_same_origin_fetches_convey_transport_origin_restrictions() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        fetch('/same',{mode:'same-origin',credentials:'include'});
        fetch('/cors',{mode:'cors'});
        var body=new ReadableStream({start(controller){
          controller.enqueue(new Uint8Array([1]));controller.close();
        }});
        fetch('/upload',{method:'POST',body,duplex:'half',mode:'same-origin'});
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    let requests = network.requests.borrow();
    assert_eq!(requests.len(), 3);
    let origin = Url::parse("https://example.test/").unwrap().origin();
    assert_eq!(requests[0].allowed_origin, Some(origin.clone()));
    assert_eq!(requests[1].allowed_origin, None);
    assert_eq!(requests[2].allowed_origin, Some(origin));
}
