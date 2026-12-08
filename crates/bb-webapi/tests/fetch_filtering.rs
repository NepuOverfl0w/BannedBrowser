//! Fetch request modes and filtered responses over actual embedder responses.
use std::cell::RefCell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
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
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        // The Fetch layer follows redirects itself (Fetch §4.4): the transport answers
        // /redirect-cross with the redirect.
        let redirect = request.url.pathname() == "/redirect-cross";
        let response = HttpResponse {
            url: request.url.clone(),
            status: if request.url.pathname() == "/empty" {
                204
            } else if redirect {
                302
            } else {
                200
            },
            status_text: "OK".into(),
            headers: vec![
                ("Set-Cookie".into(), "private=secret".into()),
                ("Set-Cookie2".into(), "private2=secret".into()),
                ("X-Private".into(), "secret".into()),
                ("Content-Type".into(), "text/plain".into()),
            ],
            body: b"secret payload".to_vec(),
            body_error: None,
            timing: None,
        };
        let mut response = response;
        if redirect {
            response.headers.push(("Location".into(), "https://other.test/final".into()));
        }
        self.requests.borrow_mut().push(request);
        Ok(response)
    }
}

fn window() -> (Window, Rc<Network>) {
    let network = Rc::new(Network::default());
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), network.clone());
    window.load_html("<!doctype html><body></body>");
    (window, network)
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn request_modes_are_validated_copied_and_cloned() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
        var request=new Request('/resource',{mode:'no-cors'});
        var values=[request.mode,new Request(request).mode,request.clone().mode,
          new Request(request,{mode:'same-origin'}).mode,new Request('/').mode];
        var bad=['navigate','invalid','',null].every(function(mode){
          try{new Request('/',{mode});return false}catch(error){return error instanceof TypeError}
        });
        var methods=['PUT','DELETE','PATCH'].every(function(method){
          try{new Request('/',{mode:'no-cors',method});return false}catch(error){return error instanceof TypeError}
        });
        values.join(',')==='no-cors,no-cors,no-cors,same-origin,cors' && bad && methods
    "#,
    );
}

#[test]
fn no_cors_header_guards_apply_to_initialization_and_later_mutations() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
        var h=new Request('/',{mode:'no-cors',headers:{
          'accept':'text/html','x-secret':'hidden','content-type':'application/json','range':'bytes=0-10'
        }}).headers;
        var before=h.get('accept')==='text/html' && !h.has('x-secret') && !h.has('content-type') && !h.has('range');
        h.set('content-type','text/plain;charset=UTF-8');
        h.append('x-secret','hidden');h.set('range','bytes=0-1');
        h.set('accept-language','en-US');h.append('accept-language','en(US)');
        var bytestring=false;
        try{h.append('accept-language','日本語')}catch(error){bytestring=error instanceof TypeError}
        h.set('accept','a'.repeat(128));h.append('accept','b');
        var combined=h.get('accept')==='a'.repeat(128);
        h.set('accept','b'.repeat(129));
        h.set('accept','text/html:unsafe');
        h.delete('content-type');
        before && combined && bytestring && h.get('accept')==='a'.repeat(128) && h.get('accept-language')==='en-US' &&
          !h.has('x-secret') && !h.has('content-type') && !h.has('range') &&
          new Request(new Request('/',{headers:{'x-secret':'hidden','accept':'text/plain'}}),{mode:'no-cors'}).headers.get('x-secret')===null
    "#,
    );
}

#[test]
fn fetch_default_accept_reaches_buffered_and_streamed_transport_without_mutating_requests() {
    let (mut window, network) = window();
    check(
        &mut window,
        r#"
        var request=new Request('/default');
        fetch(request);
        fetch('/custom',{headers:{AcCePt:'application/json'}});
        fetch('/empty',{headers:{accept:''}});
        fetch('/stream',{method:'POST',duplex:'half',body:new ReadableStream({
          start(controller){controller.enqueue(new Uint8Array([1]));controller.close()}
        })});
        request.headers.get('accept')===null
    "#,
    );
    window.vm.run_jobs();
    window.run_tasks();
    let requests = network.requests.borrow();
    assert_eq!(requests.len(), 4);
    for request in requests.iter() {
        let expected = match request.url.pathname().as_str() {
            "/custom" => "application/json",
            "/empty" => "",
            _ => "*/*",
        };
        let accept: Vec<_> = request
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("accept"))
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(accept, [expected], "{}", request.url);
    }
}

#[test]
fn cross_origin_no_cors_response_and_clone_hide_all_internal_data() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        var response, copy, text, copiedText, immutable=false;
        fetch('https://other.test/private',{mode:'no-cors'}).then(function(r){
          response=r;copy=r.clone();
          try{r.headers.set('leak','value')}catch(error){immutable=error instanceof TypeError}
          r.text().then(function(value){text=value});
          copy.text().then(function(value){copiedText=value});
        });
    "#,
        )
        .unwrap();
    window.run_tasks();
    assert_eq!(network.requests.borrow().len(), 1);
    check(
        &mut window,
        r#"
        [response,copy].every(function(r){
          return r.type==='opaque' && r.status===0 && r.statusText==='' && !r.ok && r.url==='' &&
            !r.redirected && r.body===null && !r.bodyUsed && [...r.headers].length===0 &&
            r.headers.getSetCookie().length===0
        }) && immutable && text==='' && copiedText===''
    "#,
    );
}

#[test]
fn same_origin_no_cors_response_is_basic_and_cookie_headers_are_not_exposed() {
    let (mut window, _) = window();
    window
        .vm
        .run_script(
            r#"
        var response,text;
        fetch('/private#fragment',{mode:'no-cors'}).then(function(r){
          response=r;return r.text()
        }).then(function(value){text=value});
    "#,
        )
        .unwrap();
    window.run_tasks();
    check(
        &mut window,
        r#"
        response.type==='basic' && response.status===200 && response.ok &&
          response.url==='https://example.test/private' && response.headers.get('x-private')==='secret' &&
          !response.headers.has('set-cookie') && !response.headers.has('set-cookie2') &&
          response.headers.getSetCookie().length===0 && text==='secret payload'
    "#,
    );
}

#[test]
fn same_origin_mode_rejects_cross_origin_before_transport_and_filters_redirects() {
    let (mut window, network) = window();
    window
        .vm
        .run_script(
            r#"
        var failures=0, opaque;
        fetch('https://other.test/private',{mode:'same-origin'}).catch(function(error){
          if(error instanceof TypeError)failures++;
        });
        fetch('/redirect-cross',{mode:'same-origin'}).catch(function(error){
          if(error instanceof TypeError)failures++;
        });
        fetch('/redirect-cross',{mode:'no-cors'}).then(function(r){opaque=r.type==='opaque'});
    "#,
        )
        .unwrap();
    window.run_tasks();
    // same-origin: the redirect's target is refused before it is requested; no-cors:
    // followed to the other origin, an opaque response.
    let urls: Vec<String> = network.requests.borrow().iter().map(|r| r.url.href()).collect();
    assert_eq!(
        urls,
        [
            "https://example.test/redirect-cross",
            "https://example.test/redirect-cross",
            "https://other.test/final"
        ]
    );
    check(&mut window, "failures===2 && opaque");
}

#[test]
fn head_and_null_body_status_responses_have_a_null_body() {
    let (mut window, _) = window();
    window
        .vm
        .run_script(
            r#"
        var responses=[];
        fetch('/resource',{method:'HEAD'}).then(function(r){responses.push(r)});
        fetch('/empty').then(function(r){responses.push(r)});
    "#,
        )
        .unwrap();
    window.run_tasks();
    check(
        &mut window,
        "responses.length===2 && responses.every(function(r){return r.body===null && !r.bodyUsed})",
    );
}

#[test]
fn stream_uploads_reject_no_cors_mode() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
        var stream=new ReadableStream();
        try{new Request('/',{mode:'no-cors',method:'POST',body:stream,duplex:'half'});false}
        catch(error){error instanceof TypeError}
    "#,
    );
}
