//! Keepalive flags must govern real in-flight byte reservations.
use std::cell::RefCell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

type Completion = (u64, Result<HttpResponse, String>);
#[derive(Default)]
struct Network {
    requests: RefCell<Vec<(u64, HttpRequest)>>,
    completed: RefCell<Vec<Completion>>,
}
impl Embedder for Network {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn start_fetch(&self, id: u64, request: HttpRequest) -> bool {
        self.requests.borrow_mut().push((id, request));
        true
    }
    fn poll_fetches(&self) -> Vec<Completion> {
        self.completed.take()
    }
}
impl Network {
    fn finish(&self, index: usize, success: bool) {
        let requests = self.requests.borrow();
        let (id, request) = &requests[index];
        self.completed.borrow_mut().push((
            *id,
            if success {
                Ok(HttpResponse {
                    url: request.url.clone(),
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![],
                    body: vec![],
                    body_error: None,
                    timing: None,
                })
            } else {
                Err("transport failure".into())
            },
        ));
    }
}
fn window() -> (Window, Rc<Network>) {
    let network = Rc::new(Network::default());
    (Window::new(Url::parse("https://example.test/").unwrap(), network.clone()), network)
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
fn keepalive_conversion_copy_clone_and_stream_rejection_are_not_getter_only() {
    let (mut window, network) = window();
    run(
        &mut window,
        r#"
        var request=new Request('/',{method:'POST',body:'payload',keepalive:1});
        var copy=new Request(request),clone=copy.clone();
        var metadata=copy.keepalive && clone.keepalive && !new Request('/',{keepalive:0}).keepalive;
        var rejected=false;
        try{new Request('/',{method:'POST',body:new ReadableStream(),duplex:'half',keepalive:true})}
          catch(error){rejected=error instanceof TypeError}
        fetch(clone);
    "#,
    );
    check(&mut window, "metadata && rejected");
    let requests = network.requests.borrow();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].1.keepalive);
    assert_eq!(requests[0].1.body.as_deref(), Some(&b"payload"[..]));
}

#[test]
fn quota_counts_encoded_bytes_and_oversize_fetch_never_reaches_transport() {
    let (mut window, network) = window();
    run(
        &mut window,
        r#"
        var rejected=0;
        var valid=new Request('/',{method:'POST',body:'é'.repeat(32769),keepalive:true});
        fetch('/',{method:'POST',body:'é'.repeat(32768),keepalive:true});
        fetch('/',{method:'POST',body:'é'.repeat(32769),keepalive:true}).catch(function(error){
          if(error instanceof TypeError)rejected++;
        });
        fetch('/',{method:'POST',body:'x',keepalive:true}).catch(function(error){
          if(error instanceof TypeError)rejected++;
        });
        fetch('/',{method:'POST',body:'ordinary',keepalive:false});
    "#,
    );
    check(&mut window, "valid.keepalive && rejected===2");
    let requests = network.requests.borrow();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].1.body.as_ref().unwrap().len(), 65_536);
    assert!(!requests[1].1.keepalive);
}

#[test]
fn rolling_quota_releases_only_the_completed_reservation() {
    let (mut window, network) = window();
    run(
        &mut window,
        r#"
        var rejected=0;
        function send(size){return fetch('/',{method:'POST',keepalive:true,body:'x'.repeat(size)})}
        function expectRejected(size){send(size).catch(function(error){if(error instanceof TypeError)rejected++})}
        send(65535);send(1);expectRejected(1);
    "#,
    );
    assert_eq!(network.requests.borrow().len(), 2);
    network.finish(1, true);
    window.run_tasks();
    run(&mut window, "expectRejected(2);send(1)");
    assert_eq!(network.requests.borrow().len(), 3);
    check(&mut window, "rejected===2");
    network.finish(0, true);
    window.run_tasks();
    run(&mut window, "send(65535)");
    assert_eq!(network.requests.borrow().len(), 4);
}

#[test]
fn abort_does_not_release_quota_while_transport_is_still_running() {
    let (mut window, network) = window();
    run(
        &mut window,
        r#"
        var controller=new AbortController(),aborted=false,rejected=false;
        fetch('/',{method:'POST',body:'x'.repeat(65536),keepalive:true,signal:controller.signal})
          .catch(function(error){aborted=error.name==='AbortError'});
        controller.abort();
        fetch('/',{method:'POST',body:'x',keepalive:true})
          .catch(function(error){rejected=error instanceof TypeError});
    "#,
    );
    check(&mut window, "aborted && rejected");
    assert_eq!(network.requests.borrow().len(), 1);
    assert!(window.has_tasks(), "the actual completion must still be polled");
    network.finish(0, false);
    window.run_tasks();
    run(&mut window, "fetch('/',{method:'POST',body:'x'.repeat(65536),keepalive:true})");
    assert_eq!(network.requests.borrow().len(), 2);
}

#[test]
fn transport_failures_release_quota_and_keepalive_init_resets_referrer_state() {
    let (mut window, network) = window();
    run(
        &mut window,
        r#"
        var failed=false;
        fetch('/',{method:'POST',body:'x'.repeat(65536),keepalive:true})
          .catch(function(error){failed=error instanceof TypeError});
    "#,
    );
    network.finish(0, false);
    window.run_tasks();
    run(&mut window, "fetch('/',{method:'POST',body:'x'.repeat(65536),keepalive:true})");
    check(
        &mut window,
        r#"
        var request=new Request('/',{referrer:'/original',referrerPolicy:'origin'});
        var copy=new Request(request,{keepalive:false});
        failed && copy.referrer==='about:client' && copy.referrerPolicy==='' && !copy.keepalive &&
          new Request(request,{keepalive:undefined}).referrer===request.referrer
    "#,
    );
    assert_eq!(network.requests.borrow().len(), 2);
}

/// HTML "stop loading" (window.stop()) terminates the document's fetch group: fetch()
/// rejects and XHR is aborted at once (WPT's opening-the-input-stream/abort-*.window.js), but a keepalive fetch goes on, and what the network
/// answers later for the stopped fetches is dropped.
#[test]
fn window_stop_terminates_all_but_keepalive_fetches() {
    let (mut window, network) = window();
    run(
        &mut window,
        r#"
        var log=[];
        fetch('/a').then(function(){log.push('a ok')},function(e){log.push('a '+e.name)});
        fetch('/k',{keepalive:true}).then(function(r){log.push('k '+r.status)},function(){log.push('k failed')});
        var xhr=new XMLHttpRequest();
        xhr.open('GET','/x');
        xhr.onerror=function(){log.push('xhr error')};
        xhr.onabort=function(){log.push('xhr abort '+xhr.readyState)};
        xhr.onload=function(){log.push('xhr load')};
        xhr.send();
        window.stop();
    "#,
    );
    // The network answers all three; only the keepalive fetch is still waiting.
    for i in 0..3 {
        network.finish(i, true);
    }
    window.run_tasks();
    window.vm.run_jobs();
    let got = window.vm.run_script("log.join()").map(|v| format!("{v:?}"));
    assert_eq!(got.unwrap(), "String(\"xhr abort 4,a TypeError,k 200\")");
}
