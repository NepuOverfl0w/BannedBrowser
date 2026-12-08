//! Referrer state is copied/validated and conveyed to real transport policy.
use std::cell::RefCell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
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
            body: vec![],
            body_error: None,
            timing: None,
        };
        self.0.borrow_mut().push(request);
        Ok(response)
    }
}

fn window() -> (Window, Rc<Network>) {
    let network = Rc::new(Network::default());
    (
        Window::new(Url::parse("https://example.test/page?client=1#fragment").unwrap(), network.clone()),
        network,
    )
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn referrer_values_and_policy_enums_are_validated_and_normalized() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
        var policies=['','no-referrer','no-referrer-when-downgrade','same-origin','origin',
          'strict-origin','origin-when-cross-origin','strict-origin-when-cross-origin','unsafe-url'];
        var valid=policies.every(function(referrerPolicy){
          return new Request('/',{referrerPolicy}).referrerPolicy===referrerPolicy;
        });
        var invalid=['INVALID','origin,unsafe-url',null,0].every(function(referrerPolicy){
          try{new Request('/',{referrerPolicy});return false}catch(error){return error instanceof TypeError}
        });
        var badURL=false;
        try{new Request('/',{referrer:'http://['})}catch(error){badURL=error instanceof TypeError}
        valid && invalid && badURL &&
          new Request('/',{referrer:''}).referrer==='' &&
          new Request('/',{referrer:'/source?q=1#fragment'}).referrer==='https://example.test/source?q=1#fragment' &&
          new Request('/',{referrer:'https://other.test/secret'}).referrer==='about:client' &&
          new Request('/',{referrer:'about:client'}).referrer==='about:client'
    "#,
    );
}

#[test]
fn copies_clones_and_nonempty_init_reset_rules_preserve_the_correct_referrer() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
        var request=new Request('/',{referrer:'/source',referrerPolicy:'origin'});
        var copy=new Request(request),clone=request.clone(),changed=new Request(request,{method:'GET'});
        var empty=new Request(request,{method:undefined}),policy=new Request(request,{referrerPolicy:'unsafe-url'});
        copy.referrer===request.referrer && clone.referrer===request.referrer &&
          copy.referrerPolicy==='origin' && clone.referrerPolicy==='origin' &&
          changed.referrer==='about:client' && changed.referrerPolicy==='' &&
          empty.referrer===request.referrer && empty.referrerPolicy==='origin' &&
          policy.referrer==='about:client' && policy.referrerPolicy==='unsafe-url'
    "#,
    );
}

#[test]
fn buffered_streamed_and_suppressed_referrers_reach_transport() {
    let (mut window, network) = window();
    window.vm.run_script(r#"
        fetch('/default');
        fetch('/none',{referrer:'',referrerPolicy:'unsafe-url'});
        var body=new ReadableStream({start(controller){controller.close()}});
        fetch('/upload',{method:'POST',body,duplex:'half',referrer:'/source#fragment',referrerPolicy:'origin'});
    "#).unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    let requests = network.0.borrow();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].referrer.as_ref().unwrap().href(), "https://example.test/page?client=1#fragment");
    assert!(requests[1].referrer.is_none());
    assert_eq!(requests[1].referrer_policy, "unsafe-url");
    assert_eq!(requests[2].referrer.as_ref().unwrap().href(), "https://example.test/source#fragment");
    assert_eq!(requests[2].referrer_policy, "origin");
}

#[test]
fn foreign_request_copies_and_borrowed_getters_keep_referrer_state() {
    let (mut window, network) = window();
    window.load_html("<!doctype html><iframe id=child></iframe>");
    window.settle_frames();
    check(
        &mut window,
        r#"
        var child=document.getElementById('child').contentWindow;
        var request=new child.Request(new Request('/',{referrer:'/source',referrerPolicy:'same-origin'})).clone();
        var getter=Object.getOwnPropertyDescriptor(Request.prototype,'referrerPolicy').get;
        fetch(request);
        getter.call(request)==='same-origin' && request.referrer==='https://example.test/source'
    "#,
    );
    window.run_tasks();
    let requests = network.0.borrow();
    assert_eq!(requests[0].referrer.as_ref().unwrap().href(), "https://example.test/source");
    assert_eq!(requests[0].referrer_policy, "same-origin");
}

#[test]
fn srcdoc_client_referrers_use_the_containing_document() {
    let (mut window, network) = window();
    window.load_html("<!doctype html><iframe id=child srcdoc='<!doctype html>'></iframe>");
    window.settle_frames();
    window.vm.run_script("document.getElementById('child').contentWindow.fetch('/resource');").unwrap();
    window.run_tasks();
    assert_eq!(
        network.0.borrow()[0].referrer.as_ref().unwrap().href(),
        "https://example.test/page?client=1#fragment"
    );
}
