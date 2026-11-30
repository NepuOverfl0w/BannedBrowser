//! Script preparation snapshots Blob URL bytes before revocation or mutation.
use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Offline {
    scripts: RefCell<Vec<String>>,
}
impl Embedder for Offline {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, url: &Url) -> Result<String, String> {
        self.scripts.borrow_mut().push(url.href());
        Ok("window.networkRan=(window.networkRan||0)+1".into())
    }
}
fn window() -> (Window, Rc<Offline>) {
    let host = Rc::new(Offline::default());
    let mut window = Window::new(Url::parse("https://example.test/source").unwrap(), host.clone());
    window.load_html("<!doctype html><iframe id=child></iframe>");
    window.settle_frames();
    (window, host)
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
fn queued_classic_scripts_keep_resolved_bytes_type_and_url_after_revocation_and_gc() {
    let (mut window, host) = window();
    evaluate(
        &mut window,
        r#"
      var loaded=0,errors=0;
      var url=URL.createObjectURL(new Blob(['window.result=document.currentScript===window.script']));
      var script=document.createElement('script');script.src=url;
      script.onload=function(){loaded++};script.onerror=function(){errors++};
      document.body.appendChild(script);
      URL.revokeObjectURL(url);
      script.type='module';script.src='/late.js';script.textContent='throw Error("changed text")';
    "#,
    );
    window.vm.collect_garbage();
    window.run_tasks();
    check(&mut window, "result===true && loaded===1 && errors===0");
    assert!(host.scripts.borrow().is_empty(), "Blob scripts do not fall through to HTTP transport");
}

#[test]
fn queued_modules_keep_actual_source_and_module_url_when_later_attributes_change() {
    let (mut window, host) = window();
    evaluate(
        &mut window,
        r#"
      var loaded=0,error=false;
      var url=URL.createObjectURL(new Blob(['window.moduleURL=import.meta.url;window.moduleCurrent=document.currentScript'],{type:'text/javascript'}));
      var script=document.createElement('script');script.type='module';script.src=url;
      script.onload=function(){loaded++};script.onerror=function(){error=true};
      document.body.appendChild(script);
      URL.revokeObjectURL(url);script.type='text/javascript';script.src='/late.js';
    "#,
    );
    window.vm.collect_garbage();
    window.run_tasks();
    window.vm.run_jobs();
    check(&mut window, "loaded===1 && !error && moduleURL===url && moduleCurrent===null");
    assert!(host.scripts.borrow().is_empty());
}

#[test]
fn already_revoked_script_urls_fail_without_executing_another_source() {
    let (mut window, host) = window();
    evaluate(
        &mut window,
        r#"
      var errors=0,loaded=0;
      var url=URL.createObjectURL(new Blob(['window.unexpected=true']));
      URL.revokeObjectURL(url);
      var script=document.createElement('script');script.src=url;
      script.onerror=function(){errors++};script.onload=function(){loaded++};
      document.body.appendChild(script);script.src='/late.js';
    "#,
    );
    window.run_tasks();
    check(
        &mut window,
        "errors===1 && loaded===0 && typeof unexpected==='undefined' && typeof networkRan==='undefined'",
    );
    assert!(host.scripts.borrow().is_empty());
}

#[test]
fn removing_a_prepared_external_script_does_not_discard_its_fetch_result() {
    let (mut window, _) = window();
    evaluate(
        &mut window,
        r#"
      var loaded=0;
      var url=URL.createObjectURL(new Blob(['window.result="prepared"']));
      var script=document.createElement('script');script.src=url;script.onload=function(){loaded++};
      document.body.appendChild(script);script.remove();URL.revokeObjectURL(url);
    "#,
    );
    window.vm.collect_garbage();
    window.run_tasks();
    check(&mut window, "result==='prepared' && loaded===1 && !script.isConnected");
}

#[test]
fn parser_deferred_module_source_survives_a_later_inline_revocation() {
    let (mut window, _) = window();
    let Value::String(url) = evaluate(
        &mut window,
        r#"
      var url=URL.createObjectURL(new Blob(['window.preparedModule=17'],{type:'text/javascript'}));url
    "#,
    ) else {
        panic!("not a URL")
    };
    let url = bb_js::vm::to_rust(&url);
    window.load_html(&format!(
        "<!doctype html><script type=module src=\"{url}\"></script><script>URL.revokeObjectURL(url)</script>"
    ));
    window.vm.run_jobs();
    window.run_tasks();
    check(&mut window, "preparedModule===17");
}

#[test]
fn source_url_and_base_are_snapshotted_for_deferred_nonblob_transport() {
    let (mut window, host) = window();
    evaluate(
        &mut window,
        r#"
      var base=document.createElement('base');base.href='/original/';document.head.appendChild(base);
      var script=document.createElement('script');script.src='entry.js';
      document.body.appendChild(script);base.href='/changed/';script.src='changed.js';
    "#,
    );
    assert!(host.scripts.borrow().is_empty(), "ordinary network fetching remains deferred");
    window.run_tasks();
    assert_eq!(host.scripts.borrow().as_slice(), ["https://example.test/original/entry.js"]);
    check(&mut window, "networkRan===1");
}

#[test]
fn classic_blob_scripts_honor_bom_charset_and_element_fallback_while_modules_use_utf8() {
    let (mut window, _) = window();
    evaluate(
        &mut window,
        r#"
      var sources=[
        [new Uint8Array([...new TextEncoder().encode("window.header='"),233,39]),'text/javascript;charset=windows-1252',null],
        [new Uint8Array([...new TextEncoder().encode("window.fallback='"),233,39]),'text/javascript','windows-1252'],
        [new Uint8Array([...new TextEncoder().encode("window.quoted='"),233,39]),'text/javascript;note="hidden; charset=utf-8";charset=windows-1252',null],
        [new TextEncoder().encode("\ufeffwindow.bom='é'"),'text/javascript;charset=windows-1252',null]
      ];
      for(var entry of sources){
        var url=URL.createObjectURL(new Blob([entry[0]],{type:entry[1]}));
        var script=document.createElement('script');script.src=url;
        if(entry[2])script.charset=entry[2];
        document.body.appendChild(script);URL.revokeObjectURL(url);
      }
      var url=URL.createObjectURL(new Blob(["window.moduleText='é'"],{type:'text/javascript;charset=windows-1252'}));
      var script=document.createElement('script');script.type='module';script.src=url;
      document.body.appendChild(script);URL.revokeObjectURL(url);
    "#,
    );
    window.run_tasks();
    window.vm.run_jobs();
    check(&mut window, "header==='é' && fallback==='é' && quoted==='é' && bom==='é' && moduleText==='é'");
}

#[test]
fn about_blank_frames_serialize_their_inherited_origin_in_object_urls() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
      var child=document.getElementById('child').contentWindow;
      var url=child.URL.createObjectURL(new child.Blob(['bytes']));
      url.startsWith('blob:https://example.test/')
    "#,
    );
}
