//! Fetch §2.2.2 forbidden request headers and §2.9 port blocking.
use std::cell::Cell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

struct Recording {
    calls: Cell<usize>,
}

impl Embedder for Recording {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        self.calls.set(self.calls.get() + 1);
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![],
            body: vec![],
            body_error: None,
            timing: None,
        })
    }
}

fn window() -> (Window, Rc<Recording>) {
    let embedder = Rc::new(Recording { calls: Cell::new(0) });
    (Window::new(Url::parse("https://example.test/").unwrap(), embedder.clone()), embedder)
}

#[test]
fn method_override_header_guards_respect_lists_and_quoted_commas() {
    let (mut window, _) = window();
    let result = window.vm.run_script(
        r#"
        ['x-http-method','X-HTTP-METHOD-OVERRIDE','x-method-override'].every(function(name) {
            var h=new Request('https://example.test/').headers;
            h.append(name,'GET');
            h.append(name,'get, TrAcE, post');
            if(h.get(name)!=='GET')return false;
            h.set(name,'CONNECT');
            if(h.get(name)!=='GET')return false;
            h.set(name,'"safe,TRACE,quoted"');
            if(h.get(name)!=='"safe,TRACE,quoted"')return false;
            h.delete(name);
            return !h.has(name);
        })
    "#,
    );
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn headers_convert_values_as_bytestrings() {
    let (mut window, _) = window();
    let result = window.vm.run_script(
        r#"
        [function(){new Headers({'x':'\u0100'})},
         function(){new Headers().append('x','\ud800')},
         function(){new Headers().set('x','\u{1f499}')}].every(function(f) {
            try { f(); return false } catch(e) { return e instanceof TypeError }
        }) && new Headers({'x':'\u00ff'}).get('x')==='\u00ff'
    "#,
    );
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn restricted_ports_reject_without_contacting_the_embedder() {
    let (mut window, embedder) = window();
    window
        .vm
        .run_script(
            r#"
        var rejected=0;
        [0,21,25,6667,10080].forEach(function(port) {
            fetch('https://example.test:'+port+'/').then(
                function(){throw new Error('allowed a restricted port')},
                function(error){if(error instanceof TypeError)rejected++}
            );
        });
    "#,
        )
        .unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    assert_eq!(embedder.calls.get(), 0);
    assert!(matches!(window.vm.run_script("rejected===5"), Ok(Value::Bool(true))));
}

#[test]
fn restricted_port_xhr_fails_without_transport_and_sync_failure_throws() {
    let (mut window, embedder) = window();
    window
        .vm
        .run_script(
            r#"
        var events=[], syncThrew=false, syncEvents=0;
        var sync=new XMLHttpRequest();
        sync.open('GET','https://example.test:25/',false);
        sync.onreadystatechange=sync.onerror=sync.onloadend=function(){syncEvents++};
        try { sync.send() } catch(error) { syncThrew=error.name==='NetworkError' }
        var async=new XMLHttpRequest();
        async.open('GET','https://example.test:25/');
        async.onerror=function(){events.push('error:'+async.status+':'+async.readyState)};
        async.onloadend=function(){events.push('loadend')};
        async.send();
    "#,
        )
        .unwrap();
    window.run_tasks();
    assert_eq!(embedder.calls.get(), 0);
    let result =
        window.vm.run_script("syncThrew && syncEvents===0 && events.join(',')==='error:0:4,loadend'");
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}
