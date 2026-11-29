//! Real selected file data, indexed FileLists and input/form integration.
use bb_dom::SelectedFile;
use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};
use std::rc::Rc;

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
}
fn window() -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html(
        "<!doctype html><form id=form><input name=prefix value=prefix><input id=source name=upload type=file required multiple>\
      <input id=target type=file><input id=text></form><iframe id=child></iframe>",
    );
    window.settle_frames();
    let mut docs = window.host.docs.borrow_mut();
    let doc = &mut docs[0];
    let input = doc.get_element_by_id("source").unwrap();
    assert!(doc.set_selected_files(
        input,
        vec![
            SelectedFile {
                name: "first.bin".into(),
                content_type: "application/octet-stream".into(),
                bytes: vec![0, 1, 128, 255],
                last_modified: 1234.0
            },
            SelectedFile {
                name: "second.txt".into(),
                content_type: "text/plain".into(),
                bytes: b"actual text".to_vec(),
                last_modified: 5678.0
            },
        ]
    ));
    drop(docs);
    window
}
fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}
fn run(window: &mut Window, source: &str) {
    if let Err(error) = window.vm.run_script(source) {
        panic!("{}", window.vm.describe(&error));
    }
    window.vm.run_jobs();
    window.run_tasks();
}

#[test]
fn native_selected_files_have_real_bytes_metadata_identity_and_indexed_iteration() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var input=document.getElementById('source'),files=input.files,bytes,text;
        files[0].arrayBuffer().then(function(buffer){bytes=Array.from(new Uint8Array(buffer)).join(',')});
        files.item(1).text().then(function(value){text=value});
    "#,
    );
    check(
        &mut window,
        r#"
        files instanceof FileList && files===input.files && files.length===2 &&
          files[0]===files.item(0) && files[0].name==='first.bin' && files[0].lastModified===1234 &&
          files[1].type==='text/plain' && files[1].size===11 && files[1].lastModified===5678 &&
          files.item(-1)===null && files.item(2)===null && files[2]===undefined &&
          Array.from(files).map(function(file){return file.name}).join(',')==='first.bin,second.txt' &&
          bytes==='0,1,128,255' && text==='actual text' &&
          input.value==='C:\\fakepath\\first.bin' && input.checkValidity()
    "#,
    );
}

#[test]
fn file_list_indices_are_read_only_but_expando_properties_work() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var files=document.getElementById('source').files,first=files[0];
        var descriptor=Object.getOwnPropertyDescriptor(files,'0');
        var setter=Reflect.set(files,'0',new File(['x'],'other'));
        var definition=Reflect.defineProperty(files,'0',{value:null});
        var unsupported=Reflect.defineProperty(files,'99',{value:null});
        files.extra='expando';
        descriptor.value===first && !descriptor.writable && descriptor.enumerable && descriptor.configurable &&
          !setter && !definition && !unsupported && !Reflect.deleteProperty(files,'0') &&
          Reflect.deleteProperty(files,'99') && files[0]===first &&
          Object.keys(files).join(',')==='0,1,extra' && files.extra==='expando'
    "#,
    );
}

#[test]
fn files_setter_shares_the_file_list_and_rejects_arrays_proxies_and_impostors() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var source=document.getElementById('source'),target=document.getElementById('target');
        var files=source.files,rejected=[[],{},new Proxy(files,{})].every(function(value){
          try{target.files=value;return false}catch(error){return error instanceof TypeError}
        });
        target.files=files;
        target.files=null;
        var retained=target.files===files && target.files[0]===source.files[0];
        var text=document.getElementById('text');
        text.files=files;
        rejected && retained && text.files===null && target.value===source.value
    "#,
    );
}

#[test]
fn clearing_reset_and_type_changes_update_selection_without_mutating_old_file_objects() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var source=document.getElementById('source'),target=document.getElementById('target');
        var old=source.files,rejected=false;
        try{source.value='forged path'}catch(error){rejected=error.name==='InvalidStateError'}
        target.files=old;source.value='';
        var cleared=source.files.length===0 && source.value==='' && !source.checkValidity();
        var otherRetained=target.files===old && target.files.length===2 && old[0].size===4;
        target.type='text';target.type='file';
        var typeCleared=target.files.length===0;
        source.files=old;document.getElementById('form').reset();
        rejected && cleared && otherRetained && typeCleared &&
          source.files.length===0 && source.value==='' && old[0].name==='first.bin'
    "#,
    );
}

#[test]
fn form_data_keeps_the_selected_file_objects_and_submits_actual_bytes() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var source=document.getElementById('source'),files=source.files;
        var data=new FormData(document.getElementById('form')),entries=data.getAll('upload'),text;
        var response=new Response(data);
        response.text().then(function(value){text=value});
    "#,
    );
    check(
        &mut window,
        r#"
        entries.length===2 && entries[0]===files[0] && entries[1]===files[1] &&
          entries[1].lastModified===5678 && text.includes('filename="first.bin"') &&
          text.includes('filename="second.txt"') && text.includes('actual text')
    "#,
    );
}

#[test]
fn an_empty_file_input_submits_an_empty_octet_stream_file() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var input=document.getElementById('source');input.value='';
        var empty=new FormData(document.getElementById('form')).get('upload');
        input.files.length===0 && empty instanceof File && empty.name==='' &&
          empty.size===0 && empty.type==='application/octet-stream'
    "#,
    );
}

#[test]
fn borrowed_file_list_methods_and_foreign_setter_values_use_object_owned_slots() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var child=document.getElementById('child').contentWindow;
        var input=child.document.createElement('input');input.type='file';
        var files=document.getElementById('source').files;
        input.files=files;
        var getter=Object.getOwnPropertyDescriptor(child.FileList.prototype,'length').get;
        var bad=false;
        try{FileList.prototype.item.call({},0)}catch(error){bad=error instanceof TypeError}
        bad && getter.call(files)===2 && child.FileList.prototype.item.call(files,1)===files[1] &&
          input.files===files && input.files[0].lastModified===1234
    "#,
    );
}

#[test]
fn cached_file_lists_and_files_survive_collection_and_native_replacement() {
    let mut window = window();
    check(&mut window, "var files=document.getElementById('source').files;files.length===2");
    window.vm.collect_garbage();
    check(&mut window, "document.getElementById('source').files===files && files[0].size===4");
    let mut docs = window.host.docs.borrow_mut();
    let input = docs[0].get_element_by_id("source").unwrap();
    assert!(docs[0].set_selected_files(input, vec![]));
    drop(docs);
    check(&mut window, "document.getElementById('source').files.length===0 && files.length===2");
}
