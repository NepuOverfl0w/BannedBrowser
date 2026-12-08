//! The Cache API: CacheStorage and Cache, their matching rules, addAll() over the network,
//! put() checks and partitions.
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::worker::WorkerNet;
use bb_webapi::{Embedder, Window};

/// A worker that reads what its page stored.
struct Network;
impl WorkerNet for Network {
    fn fetch(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let body = "caches.open('shared').then(function(c) { return c.match('/from-page'); })\
                    .then(function(r) { return r.text(); })\
                    .then(function(t) { postMessage(t); }, function(e) { postMessage('failed: ' + e); });";
        Ok(HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/javascript".into())],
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
    fn storage_partition(&self) -> String {
        self.0.clone()
    }
    fn worker_net(&self) -> Option<Arc<dyn WorkerNet>> {
        Some(Arc::new(Network))
    }
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let path = request.url.pathname();
        let (status, body) = match path.as_str() {
            "/a.txt" => (200, "A"),
            "/b.txt" => (200, "B"),
            _ => (404, ""),
        };
        Ok(HttpResponse {
            url: request.url,
            status,
            status_text: if status == 200 { "OK" } else { "Not Found" }.into(),
            headers: vec![("content-type".into(), "text/plain".into())],
            body: body.as_bytes().to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

fn window(url: &str, partition: &str) -> Window {
    let mut w = Window::new(Url::parse(url).unwrap(), Rc::new(Host(partition.into())));
    w.load_html("<!doctype html><body>");
    w
}

/// Run `src`, then the window's tasks until `result` is set; its value.
fn run(w: &mut Window, src: &str) -> String {
    if let Err(e) = w.vm.run_script(&format!("var result; {src}")) {
        panic!("{}", w.vm.describe(&e));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        w.run_tasks();
        match w.vm.run_script("result") {
            Ok(Value::Undefined) => {}
            Ok(Value::String(s)) => return bb_js::vm::to_rust(&s),
            Ok(v) => panic!("result: {v:?}"),
            Err(e) => panic!("{}", w.vm.describe(&e)),
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn entries_are_stored_matched_listed_and_deleted() {
    let mut w = window("https://example.test/page.html", "basics");
    let out = run(
        &mut w,
        "(async function() {
           var out = [];
           var c = await caches.open('v1');
           await c.put('/x?q=1', new Response('one', { status: 201, statusText: 'Made', headers: { 'x-h': 'h' } }));
           var r = await c.match('/x?q=1');
           out.push(r.status + ' ' + r.statusText + ' ' + r.headers.get('x-h') + ' ' + await r.text());
           out.push(String(await c.match('/x')));
           out.push(await (await c.match('/x', { ignoreSearch: true })).text());
           out.push(String(await c.match(new Request('/x?q=1', { method: 'POST' }))));
           out.push(await (await c.match(new Request('/x?q=1', { method: 'POST' }), { ignoreMethod: true })).text());
           // A second put of a matching request replaces the entry.
           await c.put('/x?q=1', new Response('two'));
           await c.put('/y', new Response('y'));
           var keys = await c.keys();
           out.push(keys.map(function(k) { return k.url; }).join(','));
           out.push((await c.matchAll()).length);
           out.push(await c.delete('/y') + ' ' + await c.delete('/y'));
           out.push(await (await caches.match('/x?q=1')).text());
           out.push(await caches.has('v1') + ' ' + await caches.has('v2'));
           await caches.open('v2');
           out.push((await caches.keys()).join(','));
           out.push(await caches.delete('v1') + ' ' + await caches.has('v1'));
           // A Cache object keeps its list after its name is gone.
           out.push(await (await c.match('/x?q=1')).text());
           return out.join('|');
         })().then(function(v) { result = v; }, function(e) { result = 'failed: ' + e; });",
    );
    assert_eq!(
        out,
        "201 Made h one|undefined|one|undefined|one|\
         https://example.test/x?q=1,https://example.test/y|2|true false|two|true false|v1,v2|true false|two"
    );
}

#[test]
fn vary_headers_take_part_in_matching() {
    let mut w = window("https://example.test/page.html", "vary");
    let out = run(
        &mut w,
        "(async function() {
           var c = await caches.open('vary');
           await c.put(new Request('/v', { headers: { 'x-lang': 'en' } }),
                       new Response('en', { headers: { vary: 'X-Lang' } }));
           var hit = await c.match(new Request('/v', { headers: { 'x-lang': 'en' } }));
           var miss = await c.match(new Request('/v', { headers: { 'x-lang': 'fr' } }));
           var ignored = await c.match(new Request('/v', { headers: { 'x-lang': 'fr' } }), { ignoreVary: true });
           var star = await c.put('/s', new Response('s', { headers: { vary: '*' } })).then(
             function() { return 'stored'; }, function(e) { return e.name; });
           return [await hit.text(), String(miss), await ignored.text(), star].join('|');
         })().then(function(v) { result = v; }, function(e) { result = 'failed: ' + e; });",
    );
    assert_eq!(out, "en|undefined|en|TypeError");
}

#[test]
fn add_all_fetches_and_stores_all_or_nothing() {
    let mut w = window("https://example.test/page.html", "add");
    let out = run(
        &mut w,
        "(async function() {
           var c = await caches.open('add');
           // A page's own fetch() isn't what addAll() uses.
           self.fetch = function() { throw new Error('replaced'); };
           await c.addAll(['/a.txt', '/b.txt']);
           var stored = await (await c.match('/a.txt')).text() + await (await c.match('/b.txt')).text();
           var notOk = await c.addAll(['/a.txt', '/missing']).then(
             function() { return 'stored'; }, function(e) { return e.name; });
           var dup = await c.addAll(['/a.txt', '/a.txt']).then(
             function() { return 'stored'; }, function(e) { return e.name; });
           var post = await c.add(new Request('/a.txt', { method: 'POST' })).then(
             function() { return 'stored'; }, function(e) { return e.name; });
           var keys = (await c.keys()).length;
           return [stored, notOk, dup, post, keys].join('|');
         })().then(function(v) { result = v; }, function(e) { result = 'failed: ' + e; });",
    );
    assert_eq!(out, "AB|TypeError|InvalidStateError|TypeError|2");
}

#[test]
fn put_checks_its_response_and_reads_stream_bodies() {
    let mut w = window("https://example.test/page.html", "put");
    let out = run(
        &mut w,
        "(async function() {
           var c = await caches.open('put');
           function name(p) { return p.then(function() { return 'stored'; }, function(e) { return e.name; }); }
           var partial = new Response('p', { status: 206 });
           var partialResult = await name(c.put('/p', partial));
           var used = new Response('u');
           await used.text();
           var usedResult = await name(c.put('/u', used));
           var post = await name(c.put(new Request('/x', { method: 'POST' }), new Response('x')));
           var scheme = await name(c.put('data:text/plain,x', new Response('x')));
           var streamed = new Response(new ReadableStream({ start: function(ctl) {
             ctl.enqueue(new TextEncoder().encode('stre'));
             ctl.enqueue(new TextEncoder().encode('amed'));
             ctl.close();
           } }));
           await c.put('/s', streamed);
           var body = await (await c.match('/s')).text();
           return [partialResult, partial.bodyUsed, usedResult, post, scheme, body, streamed.bodyUsed].join('|');
         })().then(function(v) { result = v; }, function(e) { result = 'failed: ' + e; });",
    );
    assert_eq!(out, "TypeError|false|TypeError|TypeError|TypeError|streamed|true");
}

#[test]
fn caches_are_per_storage_partition_and_secure_contexts_only() {
    let mut a = window("https://example.test/page.html", "one");
    assert_eq!(run(&mut a, "caches.open('shared').then(function() { result = 'opened'; });"), "opened");
    let mut same = window("https://example.test/other.html", "one");
    assert_eq!(run(&mut same, "caches.has('shared').then(function(v) { result = String(v); });"), "true");
    let mut other = window("https://example.test/page.html", "two");
    assert_eq!(run(&mut other, "caches.has('shared').then(function(v) { result = String(v); });"), "false");
    let mut insecure = window("http://example.test/page.html", "one");
    assert_eq!(run(&mut insecure, "result = String('caches' in self);"), "false");
}

#[test]
fn a_worker_shares_its_page_s_caches() {
    let mut w = window("https://example.test/page.html", "worker");
    let out = run(
        &mut w,
        "caches.open('shared').then(function(c) { return c.put('/from-page', new Response('stored by the page')); })\
           .then(function() {\
             var worker = new Worker('w.js');\
             worker.onmessage = function(e) { result = e.data; };\
           });",
    );
    assert_eq!(out, "stored by the page");
}

#[test]
fn keys_keep_fragments_and_missing_arguments_reject() {
    let mut w = window("https://example.test/page.html", "args");
    let out = run(
        &mut w,
        "(async function() {
           function name(p) { return p.then(function() { return 'resolved'; }, function(e) { return e.name; }); }
           var c = await caches.open('frag');
           await c.put('/f#part', new Response('f'));
           var key = (await c.keys())[0].url;
           var hit = await (await c.match('/f#other')).text();
           return [key, hit, await name(caches.open()), await name(c.put('/x')), await name(c.delete())].join('|');
         })().then(function(v) { result = v; }, function(e) { result = 'failed: ' + e; });",
    );
    assert_eq!(out, "https://example.test/f#part|f|TypeError|TypeError|TypeError");
}
