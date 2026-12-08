//! FileList serialization is graph-aware, not a flattened copy of File metadata.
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
    fn fetch_script(&self, url: &Url) -> Result<String, String> {
        if url.pathname() == "/echo.js" {
            Ok("onmessage=function(event){postMessage(event.data);close()}".into())
        } else {
            Err("offline".into())
        }
    }
    fn worker_net(&self) -> Option<std::sync::Arc<dyn bb_webapi::worker::WorkerNet>> {
        Some(std::sync::Arc::new(Offline))
    }
}
impl bb_webapi::worker::WorkerNet for Offline {
    fn fetch(&self, request: bb_webapi::net::HttpRequest) -> Result<bb_webapi::net::HttpResponse, String> {
        let body = self.fetch_script(&request.url)?.into_bytes();
        Ok(bb_webapi::net::HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("Content-Type".into(), "text/javascript".into())],
            body,
            body_error: None,
            timing: None,
        })
    }
}
fn window() -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><form id=form><input id=file type=file name=upload required></form><iframe id=child></iframe>");
    window.settle_frames();
    window
}
fn evaluate(window: &mut Window, source: &str) -> Value {
    match window.vm.run_script(source) {
        Ok(value) => value,
        Err(error) => panic!("{}", window.vm.describe(&error)),
    }
}
fn check(window: &mut Window, source: &str) {
    assert!(matches!(evaluate(window, source), Value::Bool(true)));
}
const SETUP: &str = r#"
    var transfer=new DataTransfer(),file=new File([new Uint8Array([0,1,128,255])],'actual.bin',{
      type:'application/octet-stream',lastModified:1234
    });
    transfer.items.add(file);transfer.items.add(file);
    var files=transfer.files;
"#;

#[test]
fn graph_aliases_survive_whichever_order_file_and_filelist_are_encountered() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      var first=structuredClone([file,files,files,file]);
      var second=structuredClone([files,file,files,file]);
      first[0]===first[1][0] && first[0]===first[1][1] && first[1]===first[2] && first[0]===first[3] &&
        second[0][0]===second[1] && second[0][1]===second[1] && second[0]===second[2] && second[1]===second[3] &&
        first[0]!==file && first[1]!==files && second[0] instanceof FileList && second[1] instanceof File &&
        second[1].name==='actual.bin' && second[1].lastModified===1234 && second[1].size===4 &&
        second[1].type==='application/octet-stream'
    "#,
    );
    window.vm.collect_garbage();
    check(&mut window, "first[0]===first[1][0] && second[0][1]===second[1]");
}

#[test]
fn cloned_lists_are_independent_native_selections_assignable_to_inputs_and_formdata() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    evaluate(
        &mut window,
        r#"
      var copy=structuredClone(files),input=document.getElementById('file'),bytes;
      input.files=copy;transfer.items.clear();
      copy[0].arrayBuffer().then(function(buffer){bytes=Array.from(new Uint8Array(buffer)).join(',')});
    "#,
    );
    window.vm.run_jobs();
    check(
        &mut window,
        r#"
      files.length===0 && copy.length===2 && copy[0]===copy[1] &&
        input.files===copy && input.checkValidity() && input.value==='C:\\fakepath\\actual.bin' &&
        new FormData(document.getElementById('form')).getAll('upload')[1]===copy[0] &&
        bytes==='0,1,128,255' && !Reflect.set(copy,'0',null)
    "#,
    );
    check(
        &mut window,
        r#"
      input.value='';
      input.files.length===0 && copy.length===2 && structuredClone(input.files).length===0
    "#,
    );
}

#[test]
fn cloning_ignores_platform_expandos_getters_and_patched_iterators() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      Object.defineProperty(files,'extra',{enumerable:true,get(){throw Error('expando getter was read')}});
      files[Symbol.iterator]=function(){throw Error('public iterator was called')};
      Object.defineProperty(file,'lastModified',{get(){throw Error('public File getter was read')}});
      var copy=structuredClone([files,file]);
      copy[0].length===2 && copy[0][0]===copy[1] && copy[1].lastModified===1234 &&
        !Object.hasOwn(copy[0],'extra') && !Object.hasOwn(copy[0],Symbol.iterator)
    "#,
    );
}

#[test]
fn receiver_realm_allocates_the_cloned_list_and_files() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      var child=document.getElementById('child').contentWindow,copy=child.structuredClone([files,file]);
      var borrowed=child.structuredClone.call(window,[files,file]);
      copy instanceof child.Array && copy[0] instanceof child.FileList && copy[1] instanceof child.File &&
        !(copy[0] instanceof FileList) && !(copy[1] instanceof File) && copy[0][0]===copy[1] &&
        child.structuredClone(new DataTransfer().files).length===0 &&
        borrowed instanceof Array && borrowed[0] instanceof FileList && borrowed[1] instanceof File &&
        borrowed[0][0]===borrowed[1]
    "#,
    );
}

#[test]
fn borrowed_global_clone_methods_deserialize_javascript_values_in_the_receiver_realm() {
    let mut window = window();
    check(
        &mut window,
        r#"
      var child=document.getElementById('child').contentWindow;
      var valid=['Object','Array','Date','RegExp'].every(function(name){
        var copy=child.structuredClone.call(window,new child[name]);
        var foreign=structuredClone.call(child,new window[name]);
        return copy instanceof window[name] && foreign instanceof child[name];
      });
      valid && [null,undefined].every(function(receiver){
        return child.structuredClone.call(receiver,[]) instanceof child.Array;
      }) && [{},3,new Proxy(child,{})].every(function(receiver){
        try{structuredClone.call(receiver,[]);return false}catch(error){return error instanceof TypeError}
      })
    "#,
    );
}

#[test]
fn native_serialization_crosses_a_real_thread_and_worker_scope_with_graph_identity() {
    let mut source = window();
    evaluate(&mut source, SETUP);
    let graph = evaluate(&mut source, "[files,file]");
    let serialized = source.vm.structured_serialize(&graph, &[]).unwrap();
    evaluate(&mut source, "transfer.items.clear()");
    let response=std::thread::spawn(move ||{
        let mut target=Window::new_worker(Url::parse("https://example.test/worker.js").unwrap(),Rc::new(Offline),"");
        let graph=target.vm.structured_deserialize(serialized).unwrap();
        let Value::Object(object)=graph else{panic!("not an array")};
        let key=bb_js::vm::PropKey::lit("received");
        let global=target.vm.realm.global;
        target.vm.set(global,key,Value::Object(object),Value::Object(global)).unwrap();
        target.vm.collect_garbage();
        check(&mut target,"received[0] instanceof FileList && received[1] instanceof File && received[0][0]===received[1] && received[0][1]===received[1]");
        target.vm.structured_serialize(&Value::Object(object),&[]).unwrap()
    }).join().unwrap();
    let value = source.vm.structured_deserialize(response).unwrap();
    let global = source.vm.realm.global;
    source.vm.set(global, bb_js::vm::PropKey::lit("returned"), value, Value::Object(global)).unwrap();
    check(&mut source,"files.length===0 && returned[0].length===2 && returned[0][0]===returned[1] && returned[1].lastModified===1234");
}

#[test]
fn messagechannel_and_dedicated_worker_use_the_same_filelist_clone_graph() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    evaluate(
        &mut window,
        r#"
      var channel=new MessageChannel(),message,workerMessage;
      channel.port2.onmessage=function(event){message=event.data};
      channel.port1.postMessage([file,files,file]);
      var worker=new Worker('/echo.js');
      worker.onmessage=function(event){workerMessage=event.data};
      worker.postMessage([files,file]);
      transfer.items.clear();
    "#,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        window.run_tasks();
        window.vm.run_jobs();
        if matches!(evaluate(&mut window, "!!message && !!workerMessage"), Value::Bool(true)) {
            break;
        }
        assert!(Instant::now() < deadline, "worker/channel FileList round trip did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    check(
        &mut window,
        r#"
      message[1] instanceof FileList && message[0]===message[1][0] && message[0]===message[2] &&
        workerMessage[0] instanceof FileList && workerMessage[0][0]===workerMessage[1] &&
        workerMessage[0].length===2 && workerMessage[1].size===4 && files.length===0
    "#,
    );
}

#[test]
fn filelists_are_serializable_not_transferable_and_drag_items_remain_uncloneable() {
    let mut window = window();
    evaluate(&mut window, SETUP);
    check(
        &mut window,
        r#"
      var buffer=new ArrayBuffer(4);
      [function(){structuredClone(files,{transfer:[files]})},
       function(){structuredClone([files,transfer],{transfer:[buffer]})},
       function(){structuredClone(transfer.items)},
       function(){structuredClone(transfer.items[0])}].every(function(operation){
         try{operation();return false}catch(error){return error.name==='DataCloneError'}
       }) && buffer.byteLength===4 && files.length===2
    "#,
    );
}
