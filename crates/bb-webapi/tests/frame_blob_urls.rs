//! Blob frame loads retain bytes/origin when their navigation is scheduled.
use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Offline {
    requests: RefCell<Vec<String>>,
}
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
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        self.requests.borrow_mut().push(req.url.href());
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("Content-Type".into(), "text/html;charset=UTF-8".into())],
            body: b"<!doctype html><p>network document</p>".to_vec(),
            body_error: None,
            timing: None,
        })
    }
}
fn window() -> (Window, Rc<Offline>) {
    let embedder = Rc::new(Offline::default());
    let mut window = Window::new(Url::parse("https://example.test/source").unwrap(), embedder.clone());
    window.load_html("<!doctype html><iframe id=source></iframe><iframe id=target></iframe>");
    window.settle_frames();
    (window, embedder)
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
/// Run the queued work until none is left (a call runs one frame navigation per window).
fn settle(window: &mut Window) {
    for _ in 0..16 {
        window.vm.run_jobs();
        if !window.run_tasks() {
            break;
        }
    }
    window.vm.run_jobs();
}

#[test]
fn connected_frame_navigation_retains_html_scripts_origin_and_url_after_revocation_and_gc() {
    let (mut window, embedder) = window();
    evaluate(
        &mut window,
        r#"
      var url=URL.createObjectURL(new Blob(['<!doctype html><meta charset=utf-8><p>actual document</p><script>window.marker=17<\/script>'],{type:'text/html'}));
      var frame=document.createElement('iframe'),loaded=0;frame.src=url+'#retained';
      document.body.appendChild(frame);URL.revokeObjectURL(url);
      frame.onload=function(){loaded++};
    "#,
    );
    window.vm.collect_garbage();
    settle(&mut window);
    check(
        &mut window,
        r#"
      loaded===1 && frame.contentWindow.marker===17 &&
        frame.contentDocument.body.textContent.startsWith('actual document') &&
        frame.contentWindow.location.href===url+'#retained' &&
        frame.contentDocument.characterSet==='UTF-8'
    "#,
    );
    assert!(embedder.requests.borrow().is_empty());
}

#[test]
fn each_location_entry_point_captures_blob_data_before_returning_to_author_script() {
    for assignment in [
        "frame.contentWindow.location=url",
        "frame.contentWindow.location.href=url",
        "frame.contentWindow.location.assign(url)",
        "frame.contentWindow.location.replace(url)",
    ] {
        let (mut window, embedder) = window();
        evaluate(
            &mut window,
            &format!(
                r#"
          var frame=document.getElementById('target'),loaded=0;
          var url=URL.createObjectURL(new Blob(['<p>location result</p><script>window.marker=41<\/script>'],{{type:'text/html'}}));
          {assignment};
          URL.revokeObjectURL(url);frame.onload=function(){{loaded++}};
        "#
            ),
        );
        window.vm.collect_garbage();
        settle(&mut window);
        check(&mut window,"loaded===1 && frame.contentWindow.marker===41 && frame.contentDocument.body.textContent.startsWith('location result')");
        assert!(embedder.requests.borrow().is_empty());
    }
}

#[test]
fn same_origin_frame_globals_fetch_and_revoke_the_same_registered_entries() {
    let (mut window, embedder) = window();
    evaluate(
        &mut window,
        r#"
      var child=document.getElementById('source').contentWindow;
      var url=child.URL.createObjectURL(new child.Blob(['shared bytes'],{type:'text/plain'}));
      var parentResult,childResult,rejected=false;
      fetch(url).then(function(response){return response.text()}).then(function(text){parentResult=text});
      child.fetch(url).then(function(response){return response.text()}).then(function(text){childResult=text});
      URL.revokeObjectURL(url);
      child.fetch(url).catch(function(error){rejected=error.name==='TypeError'});
    "#,
    );
    window.vm.collect_garbage();
    settle(&mut window);
    check(&mut window, "parentResult==='shared bytes' && childResult==='shared bytes' && rejected");
    assert!(embedder.requests.borrow().is_empty());
}

#[test]
fn queued_frame_bytes_survive_the_creator_documents_destruction_and_collection() {
    let (mut window, embedder) = window();
    let weak = Rc::downgrade(&window.host.frames.borrow().children[0].host);
    evaluate(
        &mut window,
        r#"
      var source=document.getElementById('source'),target=document.getElementById('target');
      var url=source.contentWindow.URL.createObjectURL(new Blob(['<p>retained bytes</p><script>window.marker=73<\/script>'],{type:'text/html'}));
      target.src=url;
      source.remove();source=null;
    "#,
    );
    window.vm.collect_garbage();
    assert!(weak.upgrade().is_none(), "the native navigation snapshot does not pin its creator realm");
    settle(&mut window);
    check(&mut window,"target.contentWindow.marker===73 && target.contentDocument.body.textContent.startsWith('retained bytes')");
    evaluate(&mut window, "var rejected=false;fetch(url).catch(function(){rejected=true})");
    settle(&mut window);
    check(&mut window, "rejected");
    assert!(embedder.requests.borrow().is_empty());
}

#[test]
fn blob_content_type_charset_overrides_html_meta_and_is_preserved_in_the_new_document() {
    let (mut window, _) = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('target');
      var url=URL.createObjectURL(new Blob(['<!doctype html><meta charset=windows-1252><p>é星</p>'],{type:'text/html;charset=utf-8'}));
      frame.src=url;URL.revokeObjectURL(url);
    "#,
    );
    settle(&mut window);
    check(
        &mut window,
        "frame.contentDocument.characterSet==='UTF-8' && frame.contentDocument.body.textContent==='é星'",
    );
}

#[test]
fn disconnected_frame_src_does_not_start_a_navigation_before_connection() {
    let (mut window, embedder) = window();
    evaluate(
        &mut window,
        r#"
      var url=URL.createObjectURL(new Blob(['<script>parent.unexpected=true<\/script>'],{type:'text/html'}));
      var frame=document.createElement('iframe');frame.src=url;
      URL.revokeObjectURL(url);document.body.appendChild(frame);
    "#,
    );
    settle(&mut window);
    check(&mut window, "typeof unexpected==='undefined'");
    assert!(embedder.requests.borrow().is_empty(), "failed Blob loads never fall through to HTTP");
}

#[test]
fn another_origin_cannot_resolve_or_revoke_a_same_page_blob_entry() {
    let (mut window, embedder) = window();
    evaluate(
        &mut window,
        r#"
      var source=document.getElementById('source');source.src='https://other.test/blank';
      var url=URL.createObjectURL(new Blob(['protected bytes']));
    "#,
    );
    window.settle_frames();
    let Value::String(url) = evaluate(&mut window, "url") else { panic!("not a URL") };
    let source = bb_webapi::frames::children(&window.host)
        .into_iter()
        .find(|(_, host)| host.url.borrow().hostname() == "other.test")
        .unwrap()
        .1;
    let realm = source.frames.borrow().realm;
    window
        .vm
        .try_in_realm(realm, |vm| {
            vm.run_script(&format!(
                "var denied=false;URL.revokeObjectURL({0:?});fetch({0:?}).catch(function(){{denied=true}})",
                bb_js::vm::to_rust(&url)
            ))
            .unwrap();
        })
        .unwrap();
    settle(&mut window);
    assert!(matches!(
        window.vm.try_in_realm(realm, |vm| vm.run_script("denied")).unwrap(),
        Ok(Value::Bool(true))
    ));
    evaluate(&mut window, "var text;fetch(url).then(function(r){return r.text()}).then(function(t){text=t})");
    settle(&mut window);
    check(&mut window, "text==='protected bytes'");
    assert_eq!(embedder.requests.borrow().as_slice(), ["https://other.test/blank"]);
}

#[test]
fn two_opaque_frame_origins_are_not_equivalent_just_because_they_serialize_to_null() {
    let (mut window, embedder) = window();
    evaluate(&mut window,"document.getElementById('source').src='data:text/html,one';document.getElementById('target').src='data:text/html,two'");
    window.settle_frames();
    let children = bb_webapi::frames::children(&window.host);
    let first = children[0].1.frames.borrow().realm;
    let second = children[1].1.frames.borrow().realm;
    let url = window
        .vm
        .try_in_realm(first, |vm| {
            vm.run_script("var url=URL.createObjectURL(new Blob(['opaque bytes']));url")
        })
        .unwrap()
        .unwrap();
    let Value::String(url) = url else { panic!("not a URL") };
    assert!(bb_js::vm::to_rust(&url).starts_with("blob:null/"));
    window
        .vm
        .try_in_realm(second, |vm| {
            vm.run_script(&format!(
                "var denied=false;URL.revokeObjectURL({0:?});fetch({0:?}).catch(function(){{denied=true}})",
                bb_js::vm::to_rust(&url)
            ))
        })
        .unwrap()
        .unwrap();
    settle(&mut window);
    assert!(matches!(
        window.vm.try_in_realm(second, |vm| vm.run_script("denied")).unwrap(),
        Ok(Value::Bool(true))
    ));
    window
        .vm
        .try_in_realm(first, |vm| {
            vm.run_script(
                "var text;fetch(url).then(function(r){return r.text()}).then(function(value){text=value})",
            )
        })
        .unwrap()
        .unwrap();
    settle(&mut window);
    assert!(matches!(
        window.vm.try_in_realm(first, |vm| vm.run_script("text==='opaque bytes'")).unwrap(),
        Ok(Value::Bool(true))
    ));
    assert!(embedder.requests.borrow().is_empty());
}

#[test]
fn reload_reuses_the_documents_resolved_entry_without_reregistering_the_revoked_url() {
    let (mut window, embedder) = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('target'),loaded=0,runs=0,rejected=false;
      var url=URL.createObjectURL(new Blob(['<p>reloaded bytes</p><script>parent.runs++<\/script>'],{type:'text/html'}));
      frame.onload=function(){
        loaded++;
        if(loaded===1)frame.contentWindow.location.reload();
      };
      frame.src=url;URL.revokeObjectURL(url);
      fetch(url).catch(function(){rejected=true});
    "#,
    );
    window.vm.collect_garbage();
    settle(&mut window);
    check(&mut window,"loaded===2 && runs===2 && rejected && frame.contentDocument.body.textContent.startsWith('reloaded bytes')");
    assert!(embedder.requests.borrow().is_empty());
}

#[test]
fn a_blob_document_can_reload_during_its_parser_script() {
    let (mut window, embedder) = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('target'),reloaded=0;
      var url=URL.createObjectURL(new Blob([
        '<script>if(parent.reloaded===0){parent.reloaded=1;location.reload()}else{parent.reloaded=2}<\/script>'
      ],{type:'text/html'}));
      frame.src=url;URL.revokeObjectURL(url);
    "#,
    );
    settle(&mut window);
    check(&mut window, "reloaded===2");
    assert!(embedder.requests.borrow().is_empty());
}

#[test]
fn saved_inactive_location_objects_cannot_navigate_the_replacement_document() {
    let (mut window, _) = window();
    evaluate(
        &mut window,
        r#"
      var frame=document.getElementById('target'),oldLocation=frame.contentWindow.location;
      frame.srcdoc='<p>replacement</p>';
    "#,
    );
    window.settle_frames();
    evaluate(&mut window,"oldLocation.reload();oldLocation.assign('data:text/html,stale');oldLocation.href='data:text/html,stale'");
    settle(&mut window);
    check(&mut window, "frame.contentDocument.body.textContent==='replacement'");
}
