//! Discarded frame event loops stop; live objects retain collectible realms.
use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};
use std::rc::Rc;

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
}
fn window() -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><iframe id=frame></iframe>");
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

#[test]
fn saved_native_and_javascript_functions_keep_working_after_removal_and_gc() {
    let mut window = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),child=frame.contentWindow;
      var saved=child.Function('return new Array(41,42)'),parse=child.parseInt,savedArray=child.Array;
      frame.remove();frame=null;child=null;
    "#,
    );
    window.vm.collect_garbage();
    check(&mut window, "saved() instanceof savedArray && saved()[1]===42 && parse('17')===17");
}

#[test]
fn cached_dom_and_file_image_objects_retain_their_actual_host_state_across_collection() {
    let mut window = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),child=frame.contentWindow;
      var savedDoc=child.document;
      savedDoc.body.innerHTML='<form id="form"><input id="input" name="upload" type="file" required></form>';
      var savedNode=savedDoc.getElementById('input'),savedAttributes=savedNode.attributes;
      var transfer=new child.DataTransfer();
      transfer.items.add(new child.File(['actual bytes'],'actual.txt',{lastModified:123}));
      savedNode.files=transfer.files;
      var savedFiles=savedNode.files,savedFormData=child.FormData,savedImage=new child.ImageData(1,1);
      savedImage.data.set([1,2,3,255]);
      frame.remove();frame=null;child=null;transfer=null;
    "#,
    );
    window.vm.collect_garbage();
    check(
        &mut window,
        r#"
      savedDoc.getElementById('input')===savedNode && savedNode.ownerDocument===savedDoc &&
        savedAttributes.getNamedItem('name').value==='upload' && savedNode.files===savedFiles &&
        savedFiles.length===1 && savedFiles[0].name==='actual.txt' && savedFiles[0].lastModified===123 &&
        savedNode.value==='C:\\fakepath\\actual.txt' && savedNode.checkValidity() &&
        new savedFormData(savedDoc.getElementById('form')).get('upload')===savedFiles[0] &&
        savedImage.width===1 && Array.from(savedImage.data).join(',')==='1,2,3,255'
    "#,
    );
}

#[test]
fn borrowed_detached_blob_methods_return_actual_data_after_collection() {
    let mut window = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),child=frame.contentWindow;
      var text=child.Blob.prototype.text,bytes=child.Blob.prototype.bytes,slice=child.Blob.prototype.slice;
      var stream=child.Blob.prototype.stream,buffer=child.Blob.prototype.arrayBuffer;
      frame.remove();frame=null;child=null;
    "#,
    );
    window.vm.collect_garbage();
    evaluate(
        &mut window,
        r#"
      var blob=new Blob(['actual']),result,byteResult,sliceResult,streamResult,bufferResult,sliced=slice.call(blob,1,4);
      text.call(blob).then(function(v){result=v});
      bytes.call(blob).then(function(v){byteResult=Array.from(v).join(',')});
      sliced.text().then(function(v){sliceResult=v});
      stream.call(blob).getReader().read().then(function(v){streamResult=Array.from(v.value).join(',')});
      buffer.call(blob).then(function(v){bufferResult=Array.from(new Uint8Array(v)).join(',')});
    "#,
    );
    window.vm.run_jobs();
    check(&mut window,"sliced instanceof Blob && result==='actual' && byteResult==='97,99,116,117,97,108' && sliceResult==='ctu' && streamResult===byteResult && bufferResult===byteResult");
}

#[test]
fn detached_contexts_do_not_run_timers_or_animation_frames_even_when_host_is_retained() {
    let mut window = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),child=frame.contentWindow,ran=0;
      child.setTimeout(function(){ran++},0);
      child.requestAnimationFrame(function(){ran++});
      frame.remove();
      child.setTimeout(function(){ran++},0);
      child.requestAnimationFrame(function(){ran++});
    "#,
    );
    window.vm.collect_garbage();
    window.run_tasks();
    window.run_animation_frames();
    check(&mut window, "ran===0 && child.Array.isArray([])");
    assert!(!window.has_tasks());
    assert!(!window.has_animation_frames());
    assert!(window.next_timer_due().is_none());
}

#[test]
fn detached_host_and_internal_wrapper_cycles_are_freed_after_the_last_external_reference() {
    let mut window = window();
    let weak = Rc::downgrade(&window.host.frames.borrow().children[0].host);
    let realm = weak.upgrade().unwrap().frames.borrow().realm;
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),savedDocument=frame.contentDocument;
      savedDocument.body.innerHTML='<p id="saved">retained host</p>';
      savedDocument.getElementById('saved').getAttribute('id');
      frame.remove();frame=null;
    "#,
    );
    window.vm.collect_garbage();
    assert!(weak.upgrade().is_some());
    check(&mut window, "savedDocument.getElementById('saved').textContent==='retained host'");
    evaluate(&mut window, "savedDocument=null");
    window.vm.collect_garbage();
    assert!(!window.vm.realm_alive(realm));
    assert!(weak.upgrade().is_none(), "a detached realm is not an unconditional host-cache root");
}

#[test]
fn navigation_keeps_saved_old_document_separate_from_the_new_active_window() {
    let mut window = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),oldDocument=frame.contentDocument;
      oldDocument.body.textContent='old document';
      var oldFunction=frame.contentWindow.Function('return document.body.textContent');
      frame.srcdoc='<p>new document</p>';
    "#,
    );
    window.settle_frames();
    window.vm.collect_garbage();
    check(&mut window,"oldFunction()==='old document' && oldDocument!==frame.contentDocument && frame.contentDocument.body.textContent==='new document'");
}

#[test]
fn repeated_unreferenced_removed_frames_do_not_accumulate_live_realm_hosts() {
    let mut window = window();
    evaluate(&mut window, "document.getElementById('frame').remove()");
    window.vm.collect_garbage();
    let baseline = window.vm.heap.live_objects();
    for _ in 0..30 {
        evaluate(
            &mut window,
            r#"
          var frame=document.createElement('iframe');document.body.appendChild(frame);
          frame.contentDocument.body.innerHTML='<p>cycle</p>';
          frame.contentDocument.querySelectorAll('p');
          frame.remove();frame=null;
        "#,
        );
        window.vm.collect_garbage();
    }
    let survivors =
        window.host.frames.borrow().family.borrow().iter().filter(|host| host.upgrade().is_some()).count();
    assert_eq!(survivors, 1, "only the top window's host remains live");
    // The top document's wrapper cache retains removed iframe elements, not
    // thousands of intrinsics and cached DOM wrappers for every retired realm.
    assert!(window.vm.heap.live_objects() < baseline + 100);
}

#[test]
fn a_saved_detached_global_is_a_valid_structured_clone_receiver() {
    let mut window = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),child=frame.contentWindow;
      frame.remove();frame=null;
    "#,
    );
    window.vm.collect_garbage();
    check(
        &mut window,
        r#"
      var copy=structuredClone.call(child,[new Blob(['bytes']),new ImageData(1,1)]);
      copy instanceof child.Array && copy[0] instanceof child.Blob && copy[1] instanceof child.ImageData &&
        child.structuredClone.call(window,new child.Array()) instanceof Array
    "#,
    );
}

#[test]
fn removed_document_object_urls_are_released_even_while_its_host_is_retained() {
    let mut window = window();
    let weak = Rc::downgrade(&window.host.frames.borrow().children[0].host);
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),child=frame.contentWindow;
      var url=child.URL.createObjectURL(new child.Blob(['bytes']));
    "#,
    );
    assert_eq!(weak.upgrade().unwrap().blob_urls.borrow().len(), 1);
    evaluate(&mut window, "frame.remove();frame=null");
    window.vm.collect_garbage();
    assert!(weak.upgrade().unwrap().blob_urls.borrow().is_empty());
    check(&mut window, "child.Array.isArray([])");
}
