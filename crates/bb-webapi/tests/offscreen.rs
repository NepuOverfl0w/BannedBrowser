//! OffscreenCanvas (HTML §4.12.5.3), placeholder canvases and ImageBitmapRenderingContext
//! (HTML §4.12.5.2).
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

fn window() -> Window {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body>");
    w
}

fn settle(w: &mut Window) {
    for _ in 0..4 {
        w.vm.run_jobs();
        w.run_tasks();
    }
    w.vm.run_jobs();
}

fn out(w: &mut Window) -> String {
    match w.vm.run_script("String(out)") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

fn run(src: &str) -> String {
    let mut w = window();
    if let Err(e) = w.vm.run_script(src) {
        panic!("{}", w.vm.describe(&e));
    }
    settle(&mut w);
    out(&mut w)
}

#[test]
fn construction_size_and_context_modes() {
    let got = run("var r = [];\
         var oc = new OffscreenCanvas(30, 20);\
         r.push(oc.width, oc.height, oc instanceof EventTarget);\
         for (var bad of [-1, Infinity, NaN, 2 ** 53]) {\
           try { new OffscreenCanvas(bad, 1); r.push('no'); } catch (e) { r.push(e.name); }\
         }\
         try { oc.getContext('3d'); } catch (e) { r.push(e.name); }\
         var ctx = oc.getContext('2d');\
         r.push(ctx instanceof OffscreenCanvasRenderingContext2D, ctx.canvas === oc, oc.getContext('2d') === ctx);\
         r.push(oc.getContext('bitmaprenderer'), oc.getContext('webgl'));\
         ctx.lineWidth = 5; oc.width = 40; r.push(ctx.lineWidth, oc.width);\
         var out = r.join();");
    assert_eq!(got, "30,20,true,TypeError,TypeError,TypeError,TypeError,TypeError,true,true,true,,,1,40");
}

#[test]
fn drawing_transfer_to_image_bitmap_and_convert_to_blob() {
    let got = run("var out = 'pending'; (async () => {\
           var r = [];\
           var oc = new OffscreenCanvas(10, 10);\
           try { oc.transferToImageBitmap(); } catch (e) { r.push(e.name); }\
           var ctx = oc.getContext('2d');\
           ctx.translate(2, 0); ctx.fillStyle = '#0f0'; ctx.fillRect(0, 0, 4, 4);\
           r.push([...ctx.getImageData(3, 1, 1, 1).data].join(' '));\
           var b = oc.transferToImageBitmap();\
           r.push(b.width, b.height, [...ctx.getImageData(3, 1, 1, 1).data].join(' '));\
           ctx.fillRect(0, 0, 1, 1);\
           r.push([...ctx.getImageData(2, 0, 1, 1).data].join(' '));\
           var x = document.createElement('canvas').getContext('2d');\
           x.drawImage(b, 0, 0); r.push([...x.getImageData(3, 1, 1, 1).data].join(' '));\
           x.drawImage(oc, 0, 0); r.push([...x.getImageData(2, 0, 1, 1).data].join(' '));\
           var blob = await oc.convertToBlob();\
           r.push(blob.type, blob.size > 50);\
           try { await new OffscreenCanvas(0, 5).convertToBlob(); } catch (e) { r.push(e.name); }\
           var opaque = new OffscreenCanvas(2, 2); opaque.getContext('2d', {alpha: false});\
           r.push([...opaque.getContext('2d').getImageData(0, 0, 1, 1).data].join(' '));\
           r.push([...(await createImageBitmap(oc)).width.toString()].join(''));\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(
        got,
        "InvalidStateError|0 255 0 255|10|10|0 0 0 0|0 255 0 255|0 255 0 255|0 255 0 255|\
         image/png|true|IndexSizeError|0 0 0 255|10"
    );
}

#[test]
fn transferring_an_offscreen_canvas_detaches_it() {
    let got = run("var r = [];\
         var oc = new OffscreenCanvas(7, 3);\
         var moved = structuredClone(oc, {transfer: [oc]});\
         r.push(oc.width, oc.height, moved.width, moved.height);\
         try { oc.getContext('2d'); } catch (e) { r.push(e.name); }\
         try { oc.transferToImageBitmap(); } catch (e) { r.push(e.name); }\
         try { structuredClone(oc, {transfer: [oc]}); } catch (e) { r.push(e.name); }\
         var busy = new OffscreenCanvas(1, 1); busy.getContext('2d');\
         try { structuredClone(busy, {transfer: [busy]}); } catch (e) { r.push(e.name); }\
         try { structuredClone(new OffscreenCanvas(1, 1)); } catch (e) { r.push(e.name); }\
         var out = r.join();");
    assert_eq!(
        got,
        "0,0,7,3,InvalidStateError,InvalidStateError,DataCloneError,InvalidStateError,DataCloneError"
    );
}

#[test]
fn placeholder_canvases_show_their_offscreen_canvas_after_a_rendering_update() {
    let mut w = window();
    w.vm.run_script(
        "var r = [];\
         var el = document.createElement('canvas'); el.width = 4; el.height = 2;\
         var oc = el.transferControlToOffscreen();\
         r.push(oc.width, oc.height);\
         try { el.getContext('2d'); } catch (e) { r.push(e.name); }\
         try { el.transferControlToOffscreen(); } catch (e) { r.push(e.name); }\
         try { el.width = 9; } catch (e) { r.push(e.name); }\
         el.setAttribute('height', '50'); r.push(oc.height);\
         var ctx = oc.getContext('2d'); ctx.fillStyle = '#00f'; ctx.fillRect(0, 0, 4, 2);\
         var probe = () => { var x = document.createElement('canvas').getContext('2d');\
           x.drawImage(el, 0, 0); return [...x.getImageData(1, 1, 1, 1).data].join(' '); };\
         r.push(probe());",
    )
    .unwrap();
    w.run_animation_frames();
    w.vm.run_script("r.push(probe()); var out = r.join('|');").unwrap();
    assert_eq!(
        out(&mut w),
        "4|2|InvalidStateError|InvalidStateError|InvalidStateError|2|0 0 0 0|0 0 255 255"
    );
}

#[test]
fn image_bitmap_rendering_contexts_take_bitmaps() {
    let got = run("var out = 'pending'; (async () => {\
           var r = [];\
           var src = new OffscreenCanvas(3, 3); var sx = src.getContext('2d');\
           sx.fillStyle = '#f00'; sx.fillRect(0, 0, 3, 3);\
           var bmp = await createImageBitmap(src);\
           var el = document.createElement('canvas');\
           var rc = el.getContext('bitmaprenderer');\
           r.push(rc instanceof ImageBitmapRenderingContext, rc.canvas === el, el.getContext('2d') === null ? '' : 'ctx');\
           r.push(el.getContext('bitmaprenderer') === rc);\
           rc.transferFromImageBitmap(bmp);\
           r.push(bmp.width);\
           try { rc.transferFromImageBitmap(bmp); } catch (e) { r.push(e.name); }\
           try { rc.transferFromImageBitmap({}); } catch (e) { r.push(e.name); }\
           var x = document.createElement('canvas').getContext('2d');\
           x.drawImage(el, 0, 0); r.push([...x.getImageData(1, 1, 1, 1).data].join(' '));\
           rc.transferFromImageBitmap(null);\
           r.push(el.toDataURL().length > 20);\
           var orc = new OffscreenCanvas(2, 2).getContext('bitmaprenderer');\
           orc.transferFromImageBitmap(await createImageBitmap(src));\
           r.push(orc.canvas.transferToImageBitmap().width);\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(got, "true|true||true|0|InvalidStateError|TypeError|255 0 0 255|true|3");
}
