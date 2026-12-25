//! Service workers: registration, the install/activate lifecycle, messages both ways,
//! clients, updates and the security checks, with real worker threads.
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::worker::WorkerNet;
use bb_webapi::{Embedder, Window};

/// Serves service worker scripts by path.
struct Network;
impl WorkerNet for Network {
    fn fetch(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let path = request.url.pathname();
        let (ty, body): (&str, &str) = match path.as_str() {
            // Replies to every message through its source Client.
            "/app/echo.js" => (
                "text/javascript",
                "self.log = [];\
                 oninstall = function(e) { log.push('install'); };\
                 onactivate = function(e) { log.push('activate'); };\
                 onmessage = function(e) {\
                   e.source.postMessage({ got: e.data, log: log, type: e.source.type,\
                     scope: registration.scope, state: serviceWorker.state, origin: e.origin });\
                 };",
            ),
            "/app/echo2.js" => {
                ("text/javascript", "onmessage = function(e) { e.source.postMessage('v2'); };")
            }
            "/app/claim.js" => (
                "text/javascript",
                "onactivate = function(e) { e.waitUntil(clients.claim()); };\
                 onmessage = function(e) {\
                   clients.matchAll().then(function(list) { e.source.postMessage(list.length); });\
                 };",
            ),
            // Navigates the frame client it controls to each URL it is sent.
            "/app/navigates.js" => (
                "text/javascript",
                "onactivate = function(e) { e.waitUntil(clients.claim()); };\
                 onfetch = function(e) { e.respondWith(new Response('<p>page</p>',\
                   { headers: { 'content-type': 'text/html' } })); };\
                 onmessage = function(e) {\
                   e.waitUntil(clients.matchAll().then(function(list) {\
                     var frame = list.find(function(c) { return c.frameType === 'nested'; });\
                     return frame.navigate(e.data).then(\
                       function(c) { return c && (c instanceof WindowClient) + ' ' + c.url; },\
                       function(err) { return err.name; });\
                   }).then(function(r) { e.source.postMessage(String(r)); }));\
                 };",
            ),
            "/app/fails.js" => (
                "text/javascript",
                "oninstall = function(e) { e.waitUntil(Promise.reject(new Error('no'))); };",
            ),
            "/app/throws.js" => ("text/javascript", "throw new Error('broken');"),
            "/app/spins.js" => ("text/javascript", "oninstall = function() { for (;;) {} };"),
            "/app/fetcher.js" => (
                "text/javascript",
                "onactivate = function(e) { e.waitUntil(clients.claim()); };\
                 onfetch = function(e) {\
                   var path = new URL(e.request.url).pathname;\
                   if (path === '/app/synth') {\
                     e.respondWith(new Response('from sw ' + e.request.method + ' ' +\
                       e.request.headers.get('x-test') + ' ' + (e.clientId !== '') + ' ' + e.request.mode,\
                       { status: 201, headers: { 'x-sw': '1' } }));\
                   } else if (path === '/app/stream') {\
                     e.respondWith(new Response(new ReadableStream({ start: function(c) {\
                       c.enqueue(new TextEncoder().encode('streamed')); c.close(); } })));\
                   } else if (path === '/app/reject') {\
                     e.respondWith(Promise.reject(new Error('no')));\
                   } else if (path === '/app/cancel') {\
                     e.preventDefault();\
                   } else if (path === '/app/proxy') {\
                     e.respondWith(fetch('/app/net.txt').then(function(r) { return r.text(); })\
                       .then(function(t) { return new Response('proxied ' + t); }));\
                   } else if (path === '/app/late') {\
                     setTimeout(function() {\
                       try { e.respondWith(new Response('late')); } catch (err) { self.late = err.name; }\
                     }, 0);\
                   } else if (path === '/app/late-result') {\
                     e.respondWith(new Response(String(self.late)));\
                   } else if (path === '/app/framed') {\
                     e.respondWith(new Response('<p>' + e.request.mode + ' ' + e.request.destination + ' ' +\
                       (e.resultingClientId !== '') + '</p>', { headers: { 'content-type': 'text/html' } }));\
                   }\
                 };",
            ),
            "/app/typed.js" => (
                "text/javascript",
                "onactivate = function(e) { e.waitUntil(clients.claim()); };\
                 onfetch = function(e) {\
                   var path = new URL(e.request.url).pathname;\
                   if (path === '/app/pre') {\
                     e.respondWith(e.preloadResponse.then(function(r) { return r || new Response('none'); }));\
                   } else if (path === '/app/same-basic') {\
                     e.respondWith(fetch('/app/net.txt'));\
                   } else if (path === '/app/referrer') {\
                     e.respondWith(new Response(e.request.referrer + ' ' + e.request.referrerPolicy));\
                   }\
                 };",
            ),
            // Static routes: net.txt from the network, /app/cached from a cache, the rest
            // from the fetch handler; invalid rules are rejected.
            "/app/routed.js" => (
                "text/javascript",
                "self.results = [];\
                 oninstall = function(e) {\
                   var bad = [\
                     {condition: {urlPattern: '/app/:id(\\\\d+)'}, source: 'network'},\
                     {condition: {requestMode: 'cors', or: [{requestMode: 'cors'}]}, source: 'network'},\
                     {condition: {}, source: 'network'},\
                     {condition: {requestMethod: 'TRACE'}, source: 'network'},\
                     {source: 'network'},\
                     {condition: {requestMode: 'nope'}, source: 'network'},\
                   ];\
                   for (var rule of bad) {\
                     e.addRoutes(rule).then(function() { results.push('ok'); }, function(err) { results.push(err.name); });\
                   }\
                   e.addRoutes({condition: {urlPattern: '/app/net.txt'}, source: 'network'});\
                   e.waitUntil(caches.open('c').then(function(c) { return c.put('/app/cached', new Response('from cache')); })\
                     .then(function() { return e.addRoutes({condition: {or: [{urlPattern: {pathname: '/app/cached'}}]},\
                       source: {cacheName: 'c'}}); }));\
                 };\
                 onactivate = function(e) { e.waitUntil(clients.claim()); };\
                 onfetch = function(e) {\
                   var path = new URL(e.request.url).pathname;\
                   e.respondWith(new Response(path === '/app/results' ? results.join(',') : 'sw'));\
                 };",
            ),
            // Echoes the navigation preload header.
            "/app/pre" => {
                let value = request
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("service-worker-navigation-preload"))
                    .map_or("no header".to_string(), |(_, v)| v.clone());
                return Ok(HttpResponse {
                    url: request.url,
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), "text/html".into())],
                    body: value.into_bytes(),
                    body_error: None,
                    timing: None,
                });
            }
            "/app/net.txt" => ("text/plain", "network"),
            "/app/text.js" => ("text/plain", "onmessage = function() {};"),
            _ => {
                return Ok(HttpResponse {
                    url: request.url,
                    status: 404,
                    status_text: "Not Found".into(),
                    headers: Vec::new(),
                    body: Vec::new(), body_error: None,
                    timing: None,
                })
            }
        };
        Ok(HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), ty.into())],
            body: body.as_bytes().to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

struct Host(String);
impl Embedder for Host {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("window scripts are not loaded".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn worker_net(&self) -> Option<Arc<dyn WorkerNet>> {
        Some(Arc::new(Network))
    }
    fn storage_partition(&self) -> String {
        self.0.clone()
    }
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        Network.fetch(request)
    }
    fn nested_browsing(&self) -> bool {
        true
    }
}

fn window(url: &str, partition: &str) -> Window {
    let mut w = Window::new(Url::parse(url).unwrap(), Rc::new(Host(partition.into())));
    w.load_html("<!doctype html><body>");
    w
}

/// Run the window's tasks until `expr` is no longer undefined; its value as a string.
fn wait_for(w: &mut Window, expr: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        w.run_tasks();
        match w.vm.run_script(expr) {
            Ok(Value::Undefined) => {}
            Ok(Value::String(s)) => return bb_js::vm::to_rust(&s),
            Ok(v) => panic!("{expr}: {v:?}"),
            Err(e) => panic!("{expr}: {}", w.vm.describe(&e)),
        }
        assert!(Instant::now() < deadline, "timed out waiting for {expr}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn run(w: &mut Window, src: &str) {
    if let Err(e) = w.vm.run_script(src) {
        panic!("{}", w.vm.describe(&e));
    }
}

#[test]
fn registers_installs_activates_and_exchanges_messages() {
    let mut w = window("https://example.test/app/page.html", "lifecycle");
    run(
        &mut w,
        "var states = [], result, reply, ready;\
         navigator.serviceWorker.onmessage = function(e) {\
           reply = JSON.stringify(e.data) + ' ' + (e.source === registration.active) + ' ' + e.origin;\
         };\
         var registration;\
         navigator.serviceWorker.register('echo.js').then(function(r) {\
           registration = r;\
           var sw = r.installing;\
           states.push(sw.state);\
           sw.onstatechange = function() {\
             states.push(sw.state);\
             if (sw.state === 'activated') {\
               result = states.join(',') + ' ' + r.scope + ' ' + (r.active === sw) + ' ' + sw.scriptURL;\
               sw.postMessage('hi');\
             }\
           };\
         }, function(e) { result = 'rejected: ' + e; });\
         navigator.serviceWorker.ready.then(function(r) { ready = String(r === registration); });",
    );
    assert_eq!(
        wait_for(&mut w, "result"),
        "installing,installed,activating,activated https://example.test/app/ true https://example.test/app/echo.js"
    );
    assert_eq!(
        wait_for(&mut w, "reply"),
        r#"{"got":"hi","log":["install","activate"],"type":"window","scope":"https://example.test/app/","state":"activated","origin":"https://example.test"} true https://example.test"#
    );
    assert_eq!(wait_for(&mut w, "ready"), "true");
    // Registering the same script again resolves with the same registration object.
    run(
        &mut w,
        "var again; navigator.serviceWorker.register('echo.js').then(function(r) { again = String(r === registration); });",
    );
    assert_eq!(wait_for(&mut w, "again"), "true");
}

#[test]
fn a_rejected_wait_until_makes_the_worker_redundant() {
    let mut w = window("https://example.test/app/page.html", "fails");
    run(
        &mut w,
        "var result; navigator.serviceWorker.register('fails.js').then(function(r) {\
           var sw = r.installing;\
           sw.onstatechange = function() {\
             if (sw.state === 'redundant') {\
               setTimeout(function() {\
                 navigator.serviceWorker.getRegistration().then(function(found) {\
                   result = 'redundant ' + String(found) + ' ' + r.installing;\
                 });\
               }, 0);\
             }\
           };\
         });",
    );
    assert_eq!(wait_for(&mut w, "result"), "redundant undefined null");
}

#[test]
fn clients_claim_makes_the_page_controlled() {
    let mut w = window("https://example.test/app/page.html", "claim");
    run(
        &mut w,
        "var result, count;\
         navigator.serviceWorker.oncontrollerchange = function() {\
           result = 'controlled by ' + navigator.serviceWorker.controller.scriptURL;\
           navigator.serviceWorker.controller.postMessage('count');\
         };\
         navigator.serviceWorker.onmessage = function(e) { count = String(e.data); };\
         navigator.serviceWorker.register('claim.js');",
    );
    assert_eq!(wait_for(&mut w, "result"), "controlled by https://example.test/app/claim.js");
    // matchAll() without includeUncontrolled lists the controlled page.
    assert_eq!(wait_for(&mut w, "count"), "1");
}

#[test]
fn a_new_script_for_the_scope_replaces_the_active_worker() {
    let mut w = window("https://example.test/app/page.html", "update");
    run(
        &mut w,
        "var first, result;\
         navigator.serviceWorker.register('echo.js').then(function(r) {\
           first = r.installing;\
           first.onstatechange = function() {\
             if (first.state !== 'activated') return;\
             navigator.serviceWorker.register('echo2.js').then(function(r2) {\
               var second = r2.installing;\
               second.onstatechange = function() {\
                 if (second.state === 'activated') {\
                   navigator.serviceWorker.onmessage = function(e) {\
                     result = (r2 === r) + ' ' + first.state + ' ' + e.data;\
                   };\
                   second.postMessage('x');\
                 }\
               };\
             });\
           };\
         });",
    );
    assert_eq!(wait_for(&mut w, "result"), "true redundant v2");
}

#[test]
fn registrations_are_listed_and_unregistered() {
    let mut w = window("https://example.test/app/page.html", "unregister");
    run(
        &mut w,
        "var result; navigator.serviceWorker.register('echo.js', { scope: './sub/' }).then(function(r) {\
           return navigator.serviceWorker.getRegistrations().then(function(list) {\
             var before = list.length + ' ' + (list[0] === r) + ' ' + r.scope;\
             return r.unregister().then(function(ok) {\
               return navigator.serviceWorker.getRegistrations().then(function(after) {\
                 result = before + ' ' + ok + ' ' + after.length;\
               });\
             });\
           });\
         });",
    );
    assert_eq!(wait_for(&mut w, "result"), "1 true https://example.test/app/sub/ true 0");
}

#[test]
fn registration_is_checked_before_and_after_fetching() {
    let mut w = window("https://example.test/app/page.html", "checks");
    run(
        &mut w,
        "var out = [];\
         function name(e) { return e.name; }\
         Promise.all([\
           navigator.serviceWorker.register('text.js').catch(name),\
           navigator.serviceWorker.register('echo.js', { scope: '/' }).catch(name),\
           navigator.serviceWorker.register('https://other.test/app/echo.js').catch(name),\
           navigator.serviceWorker.register('throws.js').catch(name),\
           navigator.serviceWorker.register('missing.js').catch(name),\
           navigator.serviceWorker.register('a%2fb.js').catch(name),\
         ]).then(function(r) { out = r.join(','); });",
    );
    assert_eq!(
        wait_for(&mut w, "typeof out === 'string' ? out : undefined"),
        "SecurityError,SecurityError,SecurityError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn insecure_pages_have_no_service_worker_container() {
    let mut w = window("http://example.test/page.html", "insecure");
    assert_eq!(wait_for(&mut w, "String(navigator.serviceWorker)"), "undefined");
    let mut w = window("http://localhost/page.html", "insecure-localhost");
    assert_eq!(wait_for(&mut w, "String(navigator.serviceWorker)"), "[object ServiceWorkerContainer]");
}

#[test]
fn a_worker_without_clients_is_stopped_mid_script() {
    // The only client goes away while the install handler never returns: the worker is
    // stopped, its job fails, and the scope's next job (from a new page) can run. (Script
    // fuel would end the loop too, but only after several seconds.)
    let mut gone = window("https://example.test/app/page.html", "orphan");
    run(
        &mut gone,
        "var state; navigator.serviceWorker.register('spins.js').then(function(r) {\
           state = r.installing.state;\
         });",
    );
    // The worker is installing: its install handler is about to run, or running.
    assert_eq!(wait_for(&mut gone, "state"), "installing");
    std::thread::sleep(Duration::from_millis(200));
    drop(gone);
    let started = Instant::now();
    let mut w = window("https://example.test/app/page.html", "orphan");
    run(
        &mut w,
        "var result; navigator.serviceWorker.register('echo.js').then(function(r) {\
           result = r.installing ? r.installing.scriptURL : 'no installing worker';\
         }, function(e) { result = 'rejected: ' + e; });",
    );
    assert_eq!(wait_for(&mut w, "result"), "https://example.test/app/echo.js");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the stuck job held the scope for {:?}",
        started.elapsed()
    );
}

#[test]
fn a_controlled_page_s_requests_go_through_its_service_worker() {
    let mut w = window("https://example.test/app/page.html", "fetch");
    run(
        &mut w,
        "var result;\
         function text(p) { return p.then(function(r) { return r.text(); }); }\
         function failure(p) { return p.then(function() { return 'resolved'; }, function(e) { return e.name; }); }\
         navigator.serviceWorker.oncontrollerchange = function() {\
           var xhr = new Promise(function(resolve) {\
             var x = new XMLHttpRequest(); x.open('GET', 'synth');\
             x.onload = function() { resolve(x.status + ' ' + x.responseText); }; x.send();\
           });\
           Promise.all([\
             fetch('synth', { headers: { 'x-test': 't' } }).then(function(r) {\
               return r.text().then(function(t) {\
                 return [r.status, r.headers.get('x-sw'), r.url, r.type, t].join('|');\
               });\
             }),\
             text(fetch('stream')),\
             failure(fetch('reject')),\
             failure(fetch('cancel')),\
             text(fetch('net.txt')),\
             text(fetch('proxy')),\
             xhr,\
             text(fetch('late')).then(function() { return text(fetch('late-result')); }),\
           ]).then(function(r) { result = r.join('\\n'); }, function(e) { result = 'failed: ' + e; });\
         };\
         navigator.serviceWorker.register('fetcher.js');",
    );
    assert_eq!(
        wait_for(&mut w, "result"),
        "201|1|https://example.test/app/synth|basic|from sw GET t true cors\n\
         streamed\n\
         TypeError\n\
         TypeError\n\
         network\n\
         proxied network\n\
         201 from sw GET null true cors\n\
         InvalidStateError"
    );
}

#[test]
fn a_frame_navigation_goes_through_the_service_worker_and_is_controlled() {
    let mut w = window("https://example.test/app/page.html", "navigation");
    run(
        &mut w,
        "var result;\
         navigator.serviceWorker.oncontrollerchange = function() {\
           var f = document.createElement('iframe');\
           f.onload = function() {\
             var c = f.contentWindow.navigator.serviceWorker.controller;\
             result = f.contentDocument.body.textContent + ' ' + (c && c.scriptURL);\
           };\
           f.src = 'framed';\
           document.body.appendChild(f);\
         };\
         navigator.serviceWorker.register('fetcher.js');",
    );
    assert_eq!(wait_for(&mut w, "result"), "navigate iframe true https://example.test/app/fetcher.js");
}

#[test]
fn static_routes_send_requests_to_the_network_or_a_cache() {
    let mut w = window("https://example.test/app/page.html", "routes");
    run(
        &mut w,
        "var result;\
         navigator.serviceWorker.oncontrollerchange = async function() {\
           try {\
             var r = [];\
             for (var path of ['net.txt', 'cached', 'other', 'results']) r.push(await (await fetch(path)).text());\
             r.push(await (await fetch('cached', {method: 'POST'})).text());\
             result = r.join('|');\
           } catch (e) { result = 'failed: ' + e; }\
         };\
         navigator.serviceWorker.register('routed.js');",
    );
    // A POST matches the cache rule but misses the cache (Query Cache matches GET only),
    // so it goes to the network (an empty 404 here), not to the fetch handler.
    assert_eq!(
        wait_for(&mut w, "result"),
        "network|from cache|sw|TypeError,TypeError,TypeError,TypeError,TypeError,TypeError|"
    );
}

#[test]
fn responses_keep_their_type_referrers_are_determined_and_navigations_preload() {
    let mut w = window("https://example.test/app/page.html", "preload");
    run(
        &mut w,
        "var result;\
         navigator.serviceWorker.oncontrollerchange = async function() {\
           try {\
             var r = [];\
             var reg = await navigator.serviceWorker.ready;\
             var np = reg.navigationPreload;\
             r.push(np === reg.navigationPreload);\
             await np.setHeaderValue('hello');\
             await np.enable();\
             var st = await np.getState(); r.push(st.enabled, st.headerValue);\
             await np.setHeaderValue('a\\nb').catch(function(e) { r.push(e.name); });\
             await np.setHeaderValue().catch(function(e) { r.push(e.name); });\
             r.push((await fetch('same-basic')).type);\
             r.push(await (await fetch('referrer', { referrerPolicy: 'no-referrer' })).text());\
             r.push(await (await fetch('referrer')).text());\
             var f = document.createElement('iframe');\
             f.onload = function() { r.push(f.contentDocument.body.textContent); result = r.join('|'); };\
             f.src = 'pre';\
             document.body.appendChild(f);\
           } catch (e) { result = 'failed: ' + e; }\
         };\
         navigator.serviceWorker.register('typed.js');",
    );
    assert_eq!(
        wait_for(&mut w, "result"),
        "true|true|hello|TypeError|TypeError|basic| no-referrer|\
         https://example.test/app/page.html strict-origin-when-cross-origin|hello"
    );
}

#[test]
fn window_client_navigate_moves_a_frame_and_checks_its_url() {
    let mut w = window("https://client.test/app/index.html", "navigate");
    run(
        &mut w,
        "self.got = []; navigator.serviceWorker.onmessage = function(e) { got.push(e.data); };\
         navigator.serviceWorker.register('/app/navigates.js');",
    );
    assert_eq!(wait_for(&mut w, "navigator.serviceWorker.controller ? 'yes' : undefined"), "yes");
    run(&mut w, "self.f = document.createElement('iframe'); f.src = '/app/one'; document.body.append(f);");
    assert_eq!(
        wait_for(&mut w, "f.contentWindow.location.pathname === '/app/one' ? 'yes' : undefined"),
        "yes"
    );
    for (i, (url, want)) in [
        ("/app/two", "true https://client.test/app/two"),
        ("http://[bad].test/", "TypeError"),
        ("about:blank", "TypeError"),
        ("http://client.test/app/insecure", "TypeError"),
    ]
    .into_iter()
    .enumerate()
    {
        run(&mut w, &format!("navigator.serviceWorker.controller.postMessage('{url}');"));
        assert_eq!(wait_for(&mut w, &format!("got[{i}]")), want, "{url}");
    }
    assert_eq!(wait_for(&mut w, "f.contentWindow.location.pathname"), "/app/two");
}
