//! CSS Font Loading: FontFace (binary and URL sources, descriptors, status), FontFaceSet
//! (document.fonts, its events and ready promise, check/load), and canvas text that uses
//! the loaded faces.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Page;

impl Embedder for Page {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
}

/// A script prelude that defines `FONT` as an ArrayBuffer of a monospace TrueType font
/// (Liberation Mono: every advance is 0.6 em).
fn font_prelude() -> String {
    let bytes =
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fonts/LiberationMono-Regular.ttf"))
            .expect("the bundled test font");
    let b64 = bb_webapi::window::base64_encode(&bytes);
    format!("var FONT = Uint8Array.from(atob('{b64}'), c => c.charCodeAt(0)).buffer;")
}

fn run(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body>");
    let script = format!("{}{}", font_prelude(), src);
    if let Err(e) = w.vm.run_script(&script) {
        panic!("{}", w.vm.describe(&e));
    }
    for _ in 0..6 {
        w.vm.run_jobs();
        w.run_tasks();
    }
    w.vm.run_jobs();
    match w.vm.run_script("String(out)") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn binary_faces_load_in_a_task_and_descriptors_are_checked() {
    let got = run("var out = 'pending'; (async () => {\
           var r = [];\
           var f = new FontFace('Test Mono', FONT, {weight: '400', style: 'normal'});\
           r.push(f.status, f.family, f.weight, f.unicodeRange, f.display);\
           r.push((await f.loaded) === f, f.status);\
           var bad = new FontFace('Bad', FONT, {weight: 'heavy'});\
           r.push(bad.status, JSON.stringify(bad.family), JSON.stringify(bad.weight));\
           try { await bad.loaded; } catch (e) { r.push(e.name); }\
           try { f.style = 'sideways'; } catch (e) { r.push(e.name); }\
           f.style = 'italic'; r.push(f.style);\
           var junk = new FontFace('Junk', new ArrayBuffer(16));\
           try { await junk.loaded; } catch (e) { r.push(junk.status, e.name); }\
           var unloaded = new FontFace('U', 'url(x.ttf) format(\"truetype\"), local(Foo)');\
           r.push(unloaded.status);\
           r.push(new FontFace('S', 'nonsense(').status);\
           try { FontFace('x', FONT); } catch (e) { r.push(e.name); }\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(
        got,
        "loading|Test Mono|400|U+0-10FFFF|auto|true|loaded|error|\"\"|\"\"|SyntaxError|\
         SyntaxError|italic|error|SyntaxError|unloaded|error|TypeError"
    );
}

#[test]
fn document_fonts_is_a_set_with_events_and_a_ready_promise() {
    let got = run("var out = 'pending'; (async () => {\
           var r = [];\
           var fonts = document.fonts;\
           r.push(fonts === document.fonts, fonts instanceof EventTarget, fonts.status, fonts.size);\
           var events = [];\
           fonts.onloading = e => events.push('loading:' + e.fontfaces.length);\
           fonts.addEventListener('loadingdone', e => events.push('done:' + e.fontfaces.length));\
           var f = new FontFace('Test Mono', FONT);\
           var ready0 = fonts.ready;\
           r.push(fonts.add(f) === fonts, fonts.has(f), fonts.size, fonts.status);\
           r.push(fonts.check('20px \"Test Mono\"'), fonts.check('20px Nothing'));\
           r.push(fonts.ready !== ready0, (await fonts.ready) === fonts, fonts.status);\
           r.push(fonts.check('20px \"Test Mono\"'));\
           r.push([...fonts].length, [...fonts.entries()][0][0] === f);\
           var seen = 0; fonts.forEach(x => { seen += x === f; }); r.push(seen);\
           var loaded = await fonts.load('12px \"Test Mono\"');\
           r.push(loaded.length, loaded[0] === f);\
           try { fonts.check('not a font'); } catch (e) { r.push(e.name); }\
           await new Promise(res => setTimeout(res, 0));\
           r.push(events.join(','));\
           r.push(fonts.delete(f), fonts.delete(f), fonts.size);\
           var own = new FontFaceSet([f]); r.push(own.size, own.has(f));\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(
        got,
        "true|true|loaded|0|true|true|1|loading|false|true|true|true|loaded|true|1|true|1|1|true|\
         SyntaxError|loading:0,done:1|true|false|0|1|true"
    );
}

#[test]
fn canvas_text_uses_loaded_faces_of_its_document() {
    let got = run("var out = 'pending'; (async () => {\
           var r = [];\
           var ctx = document.createElement('canvas').getContext('2d');\
           ctx.font = '20px \"Test Mono\"';\
           var before = ctx.measureText('MMMMM').width;\
           var f = new FontFace('Test Mono', FONT);\
           document.fonts.add(f);\
           await document.fonts.ready;\
           r.push(Math.round(ctx.measureText('MMMMM').width), Math.round(ctx.measureText('iiiii').width));\
           r.push(before !== 60 || Math.round(ctx.measureText('iiiii').width) === 60);\
           var oc = new OffscreenCanvas(10, 10).getContext('2d');\
           oc.font = '20px \"Test Mono\"';\
           r.push(Math.round(oc.measureText('ii').width));\
           document.fonts.delete(f);\
           r.push(Math.round(ctx.measureText('iiiii').width) !== 60);\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(got, "60|60|true|24|true");
}

#[test]
fn url_sources_that_fail_reject_with_a_network_error() {
    let got = run("var out = 'pending'; (async () => {\
           var f = new FontFace('Remote', 'url(https://example.test/missing.woff)');\
           var p = f.load();\
           var r = [p === f.loaded, f.status];\
           try { await p; } catch (e) { r.push(e.name, f.status); }\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(got, "true|loading|NetworkError|error");
}
