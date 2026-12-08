//! ImageData cloning preserves real pixels and graph identity, including buffers.
use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};
use std::rc::Rc;
use std::time::{Duration, Instant};

struct Offline;
impl Embedder for Offline {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn worker_net(&self) -> Option<std::sync::Arc<dyn bb_webapi::worker::WorkerNet>> {
        Some(std::sync::Arc::new(Offline))
    }
}
impl bb_webapi::worker::WorkerNet for Offline {
    fn fetch(&self, request: bb_webapi::net::HttpRequest) -> Result<bb_webapi::net::HttpResponse, String> {
        Ok(bb_webapi::net::HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("Content-Type".into(), "text/javascript".into())],
            body: b"onmessage=function(e){var v=e.data;v[0].data[0]=77;postMessage(v);close()}".to_vec(),
            body_error: None,
            timing: None,
        })
    }
}
fn window() -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><canvas id=canvas width=2 height=1></canvas><iframe id=child></iframe>");
    window.settle_frames();
    window
}
fn evaluate(window: &mut Window, script: &str) -> Value {
    match window.vm.run_script(script) {
        Ok(value) => value,
        Err(error) => panic!("{}", window.vm.describe(&error)),
    }
}
fn check(window: &mut Window, script: &str) {
    assert!(matches!(evaluate(window, script), Value::Bool(true)));
}
const SETUP: &str = r#"
    var buffer=new ArrayBuffer(24),pixels=new Uint8ClampedArray(buffer,4,8);
    pixels.set([10,20,30,255,40,50,60,255]);
    var image=new ImageData(pixels,2,1);
"#;

#[test]
fn pixel_array_buffer_and_view_aliases_survive_the_whole_clone_graph() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      var first=structuredClone([image,pixels,buffer,image]),second=structuredClone([buffer,pixels,image]);
      first[0] instanceof ImageData && first[0]===first[3] && first[0].data===first[1] &&
        first[1].buffer===first[2] && first[1].byteOffset===4 && first[1].length===8 &&
        first[0].width===2 && first[0].height===1 && first[0].colorSpace==='srgb' &&
        second[2].data===second[1] && second[1].buffer===second[0] &&
        Array.from(first[0].data).join(',')==='10,20,30,255,40,50,60,255' &&
        first[0]!==image && first[1]!==pixels && first[2]!==buffer
    "#,
    );
    window.vm.collect_garbage();
    check(&mut window, "first[0].data===first[1] && first[0].data[7]===255");
}

#[test]
fn copied_pixels_are_independent_and_can_be_painted_without_losing_actual_rgba() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      var copy=structuredClone(image),context=document.getElementById('canvas').getContext('2d');
      pixels[0]=99;context.putImageData(copy,0,0);
      var painted=context.getImageData(0,0,2,1);
      copy.data[0]===10 && pixels[0]===99 &&
        Array.from(painted.data).join(',')==='10,20,30,255,40,50,60,255'
    "#,
    );
}

#[test]
fn pixel_buffer_transfer_moves_storage_and_keeps_destination_aliases() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      var copy=structuredClone([image,pixels,buffer],{transfer:[buffer]});
      buffer.byteLength===0 && pixels.length===0 && image.width===2 && image.height===1 &&
        image.data===pixels && copy[0].data===copy[1] && copy[1].buffer===copy[2] &&
        copy[1].byteOffset===4 && copy[2].byteLength===24 && copy[0].data[0]===10
    "#,
    );
}

#[test]
fn detached_pixels_and_nontransferable_images_fail_before_unrelated_storage_is_detached() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      var unrelated=new ArrayBuffer(8);
      structuredClone(buffer,{transfer:[buffer]});
      var detached=false,nontransferable=false;
      try{structuredClone([image,unrelated],{transfer:[unrelated]})}catch(error){detached=error.name==='DataCloneError'}
      try{structuredClone(new ImageData(1,1),{transfer:[image]})}catch(error){nontransferable=error.name==='DataCloneError'}
      detached && nontransferable && unrelated.byteLength===8
    "#,
    );
}

#[test]
fn serialization_ignores_author_getters_and_copies_pixels_before_later_graph_getters_run() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      Object.defineProperty(image,'data',{get(){throw Error('author data getter')}});
      Object.defineProperty(image,'width',{get(){throw Error('author width getter')}});
      image.extra=function(){};
      var copy=structuredClone({image,get later(){pixels[0]=111;return 1}});
      copy.image.data[0]===10 && copy.image.width===2 && !Object.hasOwn(copy.image,'extra') && pixels[0]===111
    "#,
    );
}

#[test]
fn receiver_realm_and_borrowed_pixel_getters_use_object_owned_data() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      var child=document.getElementById('child').contentWindow,copy=structuredClone.call(child,[image,pixels]);
      var getter=Object.getOwnPropertyDescriptor(ImageData.prototype,'data').get;
      var foreignGetter=Object.getOwnPropertyDescriptor(child.ImageData.prototype,'width').get;
      copy instanceof child.Array && copy[0] instanceof child.ImageData &&
        copy[1] instanceof child.Uint8ClampedArray && copy[0].data===copy[1] &&
        getter.call(copy[0])===copy[1] && foreignGetter.call(image)===2
    "#,
    );
}

#[test]
fn dedicated_worker_messages_keep_pixel_aliases_and_isolate_source_mutation() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    evaluate(
        &mut window,
        r#"
      var worker=new Worker('/image.js'),received;
      worker.onmessage=function(event){received=event.data};
      worker.postMessage([image,pixels,buffer]);
      pixels[0]=123;
    "#,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        window.run_tasks();
        window.vm.run_jobs();
        if matches!(evaluate(&mut window, "!!received"), Value::Bool(true)) {
            break;
        }
        assert!(Instant::now() < deadline, "worker ImageData round trip did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    check(
        &mut window,
        r#"
      received[0] instanceof ImageData && received[0].data===received[1] && received[1].buffer===received[2] &&
        received[1][0]===77 && received[1][7]===255 && image.data[0]===123
    "#,
    );
}

#[test]
fn randomized_small_image_graphs_preserve_every_pixel_and_alias() {
    let mut window = window();
    check(
        &mut window,
        r#"
      var seed=1977,valid=true;
      for(var iteration=0;iteration<80;iteration++){
        seed=(seed*1664525+1013904223)>>>0;
        var width=seed%8+1,height=(seed>>>4)%8+1,offset=(seed>>>8)%8*4;
        var storage=new ArrayBuffer(offset+width*height*4+16);
        var pixels=new Uint8ClampedArray(storage,offset,width*height*4);
        for(var i=0;i<pixels.length;i++){seed=(seed*1664525+1013904223)>>>0;pixels[i]=seed&255}
        var image=new ImageData(pixels,width,height),copy=structuredClone([image,pixels,storage,image]);
        valid=valid && copy[0]===copy[3] && copy[0].data===copy[1] && copy[1].buffer===copy[2] &&
          copy[0].width===width && copy[0].height===height && copy[1].byteOffset===offset &&
          copy[1].every(function(pixel,index){return pixel===pixels[index]});
      }
      valid
    "#,
    );
}
