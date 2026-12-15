//! Transferable streams (Streams §8): a ReadableStream, WritableStream or TransformStream
//! transferred over a MessagePort arrives as a stream in the receiving realm, tied to the
//! original by a cross-realm transform; a locked one can't be transferred, and a stream
//! can't be serialized without being transferred.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn run(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    w.load_html("<!doctype html><body>");
    w.run_script(&format!("var log = []; {src}"));
    for _ in 0..30 {
        w.run_tasks();
    }
    match w.vm.run_script("log.join('|')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn streams_transfer_over_message_ports() {
    let got = run("const { port1, port2 } = new MessageChannel(); \
         port2.onmessage = async (e) => { \
           log.push(e.data.rs instanceof ReadableStream, e.ports.length); \
           const reader = e.data.rs.getReader(); \
           for (;;) { const { value, done } = await reader.read(); if (done) break; log.push(value); } \
           const writer = e.data.ws.getWriter(); await writer.write('w1'); await writer.close(); \
         }; \
         const written = []; \
         const ws = new WritableStream({ write(c) { written.push(c); }, close() { log.push('sink:' + written.join()); } }); \
         const rs = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); } }); \
         port1.postMessage({ rs, ws }, [rs, ws]); \
         log.push(rs.locked, ws.locked); \
         const locked = new ReadableStream(); locked.getReader(); \
         try { port1.postMessage(locked, [locked]); } catch (e) { log.push(e.name); } \
         try { port1.postMessage(new TransformStream()); } catch (e) { log.push(e.name); }");
    assert_eq!(got, "true|true|DataCloneError|DataCloneError|true|0|a|b|sink:w1");
}
