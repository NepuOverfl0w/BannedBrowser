//! FileReaderSync is worker-only and shares FileReader's package-data rules.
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

fn scope(shared: bool) -> Window {
    let url = Url::parse("https://example.test/worker.js").unwrap();
    if shared {
        Window::new_shared_worker(url, Rc::new(Offline), "sync")
    } else {
        Window::new_worker(url, Rc::new(Offline), "sync")
    }
}

fn check(window: &mut Window, script: &str) {
    let result = window.vm.run_script(script);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn exposed_in_both_worker_scopes_but_not_in_window() {
    for shared in [false, true] {
        check(&mut scope(shared), "new FileReaderSync() instanceof FileReaderSync");
    }
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    check(&mut window, "typeof FileReaderSync==='undefined' && !('FileReaderSync' in globalThis)");
}

#[test]
fn binary_arraybuffer_and_data_url_results_use_the_actual_bytes() {
    check(
        &mut scope(false),
        r#"
        var reader=new FileReaderSync(), blob=new Blob([new Uint8Array([0,255,128])],{type:'image/test'});
        var first=reader.readAsArrayBuffer(blob), second=reader.readAsArrayBuffer(blob);
        reader.readAsBinaryString(blob)==='\0\xff\x80' &&
          reader.readAsDataURL(blob)==='data:image/test;base64,AP+A' &&
          new Uint8Array(first).join(',')==='0,255,128' && first!==second &&
          reader.readAsDataURL(new Blob())==='data:application/octet-stream;base64,'
    "#,
    );
}

#[test]
fn text_respects_bom_label_and_mime_charset_precedence() {
    check(
        &mut scope(false),
        r#"
        var reader=new FileReaderSync(), legacy=new Blob([new Uint8Array([128])],{type:'text/plain;charset=windows-1252'});
        reader.readAsText(legacy)==='\u20ac' && reader.readAsText(legacy,'invalid')==='\u20ac' &&
          reader.readAsText(legacy,'utf-8')==='\ufffd' &&
          reader.readAsText(new Blob([new Uint8Array([255,254,97,0])]),'windows-1252')==='a'
    "#,
    );
}

#[test]
fn methods_reject_impostors_and_validate_blob_before_encoding_conversion() {
    check(
        &mut scope(true),
        r#"
        var reader=new FileReaderSync(), rejected=0, converted=false;
        for(var receiver of [{},Object.create(FileReaderSync.prototype),new Proxy(reader,{})]){
          try{FileReaderSync.prototype.readAsText.call(receiver,new Blob())}
          catch(error){if(error instanceof TypeError)rejected++}
        }
        try{reader.readAsText({}, {toString(){converted=true;return 'utf-8'}})}
        catch(error){if(error instanceof TypeError)rejected++}
        var descriptor=Object.getOwnPropertyDescriptor(FileReaderSync.prototype,'readAsText');
        rejected===4 && !converted && descriptor.enumerable && descriptor.writable &&
          descriptor.configurable && FileReaderSync.prototype.readAsText.length===1
    "#,
    );
}
