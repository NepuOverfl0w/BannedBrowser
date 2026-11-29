//! Synthetic drag stores carry real strings/Files and live native selections.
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
    window.load_html("<!doctype html><form id=form><input id=file type=file required name=upload></form><iframe id=child></iframe>");
    window.settle_frames();
    window
}
fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}
fn run(window: &mut Window, source: &str) {
    if let Err(error) = window.vm.run_script(source) {
        panic!("{}", window.vm.describe(&error))
    }
    window.vm.run_jobs();
    window.run_tasks();
}

#[test]
fn new_stores_have_stable_items_live_files_and_frozen_type_snapshots() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer(),types=transfer.types;
        var initial=transfer.items===transfer.items && transfer.files===transfer.files &&
          transfer.items.length===0 && transfer.files.length===0 && types.length===0 &&
          Object.isFrozen(types) && transfer.dropEffect==='none' && transfer.effectAllowed==='none';
        transfer.setData('Text/PLAIN','hello');
        initial && types.length===0 && transfer.types!==types && Object.isFrozen(transfer.types) &&
          transfer.types.join(',')==='text/plain' && transfer.getData('TEXT')==='hello'
    "#,
    );
}

#[test]
fn items_are_indexed_readonly_and_duplicate_text_types_throw_after_conversion() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer(),item=transfer.items.add('one','TEXT/PLAIN'),converted=0,rejected=false;
        try{transfer.items.add({toString(){converted++;return 'two'}},
          {toString(){converted++;return 'text/plain'}})}
          catch(error){rejected=error.name==='NotSupportedError'}
        var descriptor=Object.getOwnPropertyDescriptor(transfer.items,'0');
        rejected && converted===2 && transfer.items[0]===item && item.kind==='string' &&
          item.type==='text/plain' && descriptor.value===item && !descriptor.writable &&
          !Reflect.set(transfer.items,'0',null) && !Reflect.defineProperty(transfer.items,'8',{value:null}) &&
          !Reflect.deleteProperty(transfer.items,'0') && Reflect.deleteProperty(transfer.items,'8') &&
          Array.from(transfer.items)[0]===item && transfer.items[1]===undefined
    "#,
    );
}

#[test]
fn formats_aliases_clear_data_and_dom_strings_preserve_actual_data() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer(),text='\ud800value\udfff';
        transfer.setData('TeXT',text);
        transfer.setData('URL','# comment\r\nhttps://example.test/one\r\nhttps://example.test/two');
        transfer.setData('TYPE-\ud800',text);
        var strings=transfer.getData('text/plain')===text &&
          transfer.getData('url')==='https://example.test/one' &&
          transfer.getData('text/uri-list').startsWith('# comment') &&
          transfer.getData('type-\ud800')===text && transfer.types.includes('type-\ud800');
        transfer.clearData('TEXT');
        var cleared=transfer.getData('text')==='' && transfer.getData('url')!=='';
        transfer.clearData();
        strings && cleared && transfer.items.length===0 && transfer.types.length===0
    "#,
    );
}

#[test]
fn file_items_have_real_bytes_metadata_and_removed_items_are_disabled() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var transfer=new DataTransfer(),file=new File([new Uint8Array([0,1,255])],'actual.bin',{
          type:'application/octet-stream',lastModified:42
        }),item=transfer.items.add(file),files=transfer.files,copy=item.getAsFile(),bytes;
        copy.arrayBuffer().then(function(buffer){bytes=Array.from(new Uint8Array(buffer)).join(',')});
        var before=item.kind==='file' && item.type==='application/octet-stream' &&
          files[0].name==='actual.bin' && copy.name==='actual.bin' && copy.lastModified===42;
        transfer.items.remove(0);
    "#,
    );
    check(&mut window,"before && bytes==='0,1,255' && files.length===0 && item.kind==='' && item.type==='' && item.getAsFile()===null");
}

#[test]
fn live_file_store_updates_bound_inputs_formdata_values_validity_and_detaches_on_clear() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer(),files=transfer.files,input=document.getElementById('file');
        input.files=files;
        var empty=input.files===files && !input.checkValidity();
        transfer.items.add(new File(['one'],'first.txt',{type:'text/plain',lastModified:123}));
        transfer.items.add(new File(['two'],'second.txt',{lastModified:456}));
        var data=new FormData(document.getElementById('form'));
        var added=input.files===files && input.files.length===2 && input.checkValidity() &&
          input.value==='C:\\fakepath\\first.txt' && data.getAll('upload')[1]===files[1] &&
          data.getAll('upload')[1].lastModified===456;
        transfer.items.remove(0);
        var removed=input.files.length===1 && input.value==='C:\\fakepath\\second.txt' &&
          new FormData(document.getElementById('form')).get('upload')===files[0];
        input.value='';
        transfer.items.add(new File(['three'],'third.txt'));
        empty && added && removed && input.files.length===0 && !input.checkValidity() && files.length===2
    "#,
    );
}

#[test]
fn clear_data_preserves_file_items_while_item_clear_disables_every_item() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer(),text=transfer.items.add('text','text/plain');
        var file=transfer.items.add(new File(['data'],'file')),files=transfer.files;
        transfer.clearData();
        var retained=transfer.items.length===1 && transfer.items[0]===file &&
          files.length===1 && transfer.types.join(',')==='Files' && text.kind==='';
        transfer.items.clear();
        retained && files.length===0 && transfer.types.length===0 && file.kind==='' && file.getAsFile()===null
    "#,
    );
}

#[test]
fn string_callbacks_are_tasks_with_captured_data_not_synchronous_getters() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer(),item=transfer.items.add('captured','text/plain'),result='waiting';
        item.getAsString(function(text){result=text});
        transfer.items.clear();
        item.getAsString(function(){result='should not run'});
        result==='waiting'
    "#,
    );
    window.vm.run_jobs();
    check(&mut window, "result==='waiting'");
    window.run_tasks();
    check(&mut window, "result==='captured'");
}

#[test]
fn borrowed_live_realm_methods_keep_owner_allocations_and_gc_references() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var child=document.getElementById('child').contentWindow;
        var transfer=new DataTransfer(),file=new child.File(['data'],'cross.txt',{lastModified:7});
        child.DataTransferItemList.prototype.add.call(transfer.items,file);
        child.DataTransfer.prototype.setData.call(transfer,'text','value');
        var getter=Object.getOwnPropertyDescriptor(child.DataTransfer.prototype,'files').get;
        var input=child.document.createElement('input');input.type='file';input.files=transfer.files;
        getter.call(transfer)===transfer.files && transfer.items[0] instanceof DataTransferItem &&
          transfer.types instanceof Array && !(transfer.types instanceof child.Array) &&
          input.files===transfer.files && input.files[0].name==='cross.txt'
    "#,
    );
    window.vm.collect_garbage();
    check(&mut window, "transfer.files[0].lastModified===7 && transfer.getData('text')==='value'");
}

#[test]
fn required_arguments_brands_and_overload_conversion_do_not_forge_files() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer(),file=new File(['data'],'file');
        var rejected=[
          function(){DataTransfer()},
          function(){new DataTransferItemList()},
          function(){new DataTransferItem()},
          function(){transfer.items.add()},
          function(){transfer.items.add('missing type')},
          function(){transfer.getData()},
          function(){transfer.setData('type')},
          function(){transfer.items.remove()},
          function(){DataTransfer.prototype.getData.call({},'text')},
          function(){DataTransferItemList.prototype.add.call(new Proxy(transfer.items,{}),file)}
        ].every(function(test){try{test();return false}catch(error){return error instanceof TypeError}});
        var item=transfer.items.add(file,'TEXT/PLAIN');
        rejected && item.kind==='string' && transfer.files.length===0 &&
          transfer.getData('text/plain')==='[object File]' &&
          [undefined,3,{}].every(function(callback){
            if(callback===undefined){item.getAsString(callback);return true}
            try{item.getAsString(callback);return false}catch(error){return error instanceof TypeError}
          })
    "#,
    );
}

#[test]
fn effects_validate_values_without_accepting_invalid_changes() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer();
        transfer.dropEffect='copy';transfer.dropEffect='INVALID';
        transfer.effectAllowed='copyMove';transfer.effectAllowed='copymove';
        transfer.dropEffect==='copy' && transfer.effectAllowed==='copyMove'
    "#,
    );
}

#[test]
fn randomized_live_file_mutations_keep_native_form_state_and_file_lists_in_agreement() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var transfer=new DataTransfer(),input=document.getElementById('file'),model=[],seed=1947,valid=true;
        input.files=transfer.files;
        for(var step=0;step<200;step++){
          seed=(seed*1664525+1013904223)>>>0;
          if(step%19===0){transfer.items.clear();model=[]}
          else if(seed%3 && model.length<20){
            var file=new File(['payload '+step],'name-'+step+'-星.txt',{lastModified:step});
            transfer.items.add(file);model.push({name:file.name,stamp:file.lastModified,size:file.size});
          }else if(model.length){
            var index=seed%model.length;
            transfer.items.remove(index);model.splice(index,1);
          }
          valid=valid && input.files===transfer.files && input.files.length===model.length &&
            input.checkValidity()===(model.length!==0) &&
            input.value===(model.length?'C:\\fakepath\\'+model[0].name:'');
          var data=new FormData(document.getElementById('form')).getAll('upload');
          if(model.length){
            valid=valid && data.length===model.length;
            for(var i=0;i<model.length;i++)valid=valid && data[i]===input.files[i] &&
              data[i].name===model[i].name && data[i].lastModified===model[i].stamp && data[i].size===model[i].size;
          }else valid=valid && data.length===1 && data[0].name==='' && data[0].size===0;
        }
        valid
    "#,
    );
}
