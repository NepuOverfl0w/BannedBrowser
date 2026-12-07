//! Canvas colour spaces (HTML PredefinedColorSpace): contexts and ImageData in "srgb",
//! "display-p3" and the linear spaces, with colours and pixels converted between them,
//! and ImageBitmaps keeping their colour space through structured clone and transfer.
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

fn run(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body>");
    if let Err(e) = w.vm.run_script(src) {
        panic!("{}", w.vm.describe(&e));
    }
    w.vm.run_jobs();
    w.run_tasks();
    w.vm.run_jobs();
    match w.vm.run_script("String(out)") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn contexts_and_image_data_report_their_colour_space() {
    let out = run("var r = [];\
         for (var cs of [undefined, 'srgb', 'display-p3', 'srgb-linear', 'display-p3-linear']) {\
           var x = document.createElement('canvas').getContext('2d', cs ? {colorSpace: cs} : {});\
           r.push(x.getContextAttributes().colorSpace, x.getImageData(0, 0, 1, 1).colorSpace,\
                  x.createImageData(1, 1, {colorSpace: 'display-p3'}).colorSpace);\
         }\
         try { document.createElement('canvas').getContext('2d', {colorSpace: 'rec2020'}); } catch (e) { r.push(e.name); }\
         r.push(new ImageData(1, 1).colorSpace, new ImageData(1, 1, {colorSpace: 'display-p3'}).colorSpace,\
                new ImageData(new Uint8ClampedArray(4), 1, 1, {colorSpace: 'display-p3'}).colorSpace);\
         var out = r.join();");
    assert_eq!(
        out,
        "srgb,srgb,display-p3,srgb,srgb,display-p3,display-p3,display-p3,display-p3,\
         srgb-linear,srgb-linear,display-p3,display-p3-linear,display-p3-linear,display-p3,\
         TypeError,srgb,display-p3,display-p3"
    );
}

#[test]
fn colours_and_pixels_convert_between_spaces() {
    let out = run("var r = [];\
         var p3 = document.createElement('canvas').getContext('2d', {colorSpace: 'display-p3'});\
         p3.fillStyle = 'red'; p3.fillRect(0, 0, 10, 10);\
         r.push(p3.fillStyle);\
         r.push([...p3.getImageData(0, 0, 1, 1).data].join(' '));\
         r.push([...p3.getImageData(0, 0, 1, 1, {colorSpace: 'srgb'}).data].join(' '));\
         var s = document.createElement('canvas').getContext('2d');\
         s.putImageData(new ImageData(new Uint8ClampedArray([187, 0, 0, 255]), 1, 1, {colorSpace: 'display-p3'}), 0, 0);\
         r.push([...s.getImageData(0, 0, 1, 1).data].join(' '));\
         s.drawImage(p3.canvas, 0, 0);\
         r.push([...s.getImageData(5, 5, 1, 1).data].join(' '));\
         var lin = document.createElement('canvas').getContext('2d', {colorSpace: 'srgb-linear'});\
         lin.fillStyle = 'rgb(188, 188, 188)'; lin.fillRect(0, 0, 1, 1);\
         r.push([...lin.getImageData(0, 0, 1, 1).data].join(' '));\
         var out = r.join('|');");
    assert_eq!(out, "#ff0000|234 51 35 255|255 0 0 255|205 0 0 255|255 0 0 255|128 128 128 255");
}

#[test]
fn image_bitmaps_keep_their_colour_space_when_cloned_and_transferred() {
    let out = run("var out = 'pending'; (async () => {\
           var r = [];\
           var data = new ImageData(new Uint8ClampedArray([187, 0, 0, 255]), 1, 1, {colorSpace: 'display-p3'});\
           var b = await createImageBitmap(data);\
           var draw = (bmp) => { var x = document.createElement('canvas').getContext('2d'); x.drawImage(bmp, 0, 0);\
             return [...x.getImageData(0, 0, 1, 1).data].join(' '); };\
           r.push(draw(structuredClone(b)));\
           var moved = structuredClone(b, {transfer: [b]});\
           r.push(b.width, draw(moved));\
           try { structuredClone(b); } catch (e) { r.push(e.name); }\
           var raw = await createImageBitmap(data, {colorSpaceConversion: 'none'});\
           r.push(draw(raw));\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(out, "205 0 0 255|0|205 0 0 255|DataCloneError|187 0 0 255");
}

#[test]
fn float16_contexts_keep_colours_outside_their_gamut() {
    let out = run("var r = [];\
         var f = document.createElement('canvas').getContext('2d', {colorType: 'float16'});\
         r.push(f.getContextAttributes().colorType);\
         var p3 = new ImageData(new Uint8ClampedArray([5, 250, 128, 255]), 1, 1, {colorSpace: 'display-p3'});\
         f.putImageData(p3, 0, 0);\
         r.push([...f.getImageData(0, 0, 1, 1, {colorSpace: 'display-p3'}).data].join(' '));\
         r.push([...f.getImageData(0, 0, 1, 1).data].join(' '));\
         var u = document.createElement('canvas').getContext('2d');\
         u.putImageData(p3, 0, 0);\
         r.push([...u.getImageData(0, 0, 1, 1, {colorSpace: 'display-p3'}).data].join(' '));\
         try { document.createElement('canvas').getContext('2d', {colorType: 'float32'}); } catch (e) { r.push(e.name); }\
         var out = r.join('|');");
    // The 8-bit sRGB canvas clips the colour (red would be negative in sRGB).
    let parts: Vec<&str> = out.split('|').collect();
    assert_eq!(parts[0], "float16");
    let px = |s: &str| s.split(' ').map(|v| v.parse::<i32>().unwrap()).collect::<Vec<_>>();
    assert!(px(parts[1]).iter().zip([5, 250, 128, 255]).all(|(a, b)| (a - b).abs() <= 1), "{out}");
    assert_eq!(px(parts[2])[0], 0, "{out}");
    assert!(px(parts[3])[0] > 50, "{out}");
    assert_eq!(parts[4], "TypeError");
}
