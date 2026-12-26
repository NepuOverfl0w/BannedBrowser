//! Script form requests capture real data and navigate existing frame contexts.
use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Network {
    requests: RefCell<Vec<HttpRequest>>,
}
impl Embedder for Network {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let url = req.url.clone();
        let text = req
            .body
            .as_ref()
            .map(|body| String::from_utf8_lossy(body).into_owned())
            .unwrap_or_else(|| url.query().unwrap_or("").to_string());
        self.requests.borrow_mut().push(req);
        Ok(HttpResponse {
            url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("Content-Type".into(), "text/plain; charset=UTF-8".into())],
            body: text.into_bytes(),
            body_error: None,
            timing: None,
        })
    }
}
fn window() -> (Window, Rc<Network>) {
    let network = Rc::new(Network::default());
    let mut window = Window::new(Url::parse("https://example.test/source").unwrap(), network.clone());
    window.load_html(
        r#"<!doctype html>
      <form id=form action=/echo method=post target=result>
        <input id=text name=text value=original><input id=file type=file name=upload>
        <button id=button name=which value=button formaction=/override>Go</button>
      </form><iframe id=frame name=result></iframe><iframe id=other name=OTHER></iframe>"#,
    );
    window.settle_frames();
    (window, network)
}
fn check(window: &mut Window, src: &str) {
    let result = window.vm.run_script(src);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}
fn script(window: &mut Window, src: &str) {
    window.run_script(src);
    assert!(window.take_console().is_empty());
}

#[test]
fn submission_is_queued_captures_entry_bytes_and_loads_the_actual_response() {
    let (mut window, network) = window();
    script(
        &mut window,
        r#"
      var form=document.getElementById('form'),frame=document.getElementById('frame'),loaded=0;
      form.submit();
      frame.onload=function(){loaded++};
      document.getElementById('text').value='changed after submit';
    "#,
    );
    assert!(network.requests.borrow().is_empty());
    window.run_tasks();
    check(&mut window, "loaded===1 && frame.contentDocument.body.textContent==='text=original&upload='");
    let requests = network.requests.borrow();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].body.as_deref(), Some(b"text=original&upload=".as_slice()));
    assert_eq!(requests[0].url.href(), "https://example.test/echo");
    assert_eq!(requests[0].referrer.as_ref().map(Url::href).as_deref(), Some("https://example.test/source"));
}

#[test]
fn planned_navigation_coalesces_per_form_and_named_targets_are_case_sensitive() {
    let (mut window, network) = window();
    script(
        &mut window,
        r#"
      var form=document.getElementById('form'),text=document.getElementById('text');
      form.submit();text.value='last';form.submit();
    "#,
    );
    window.run_tasks();
    assert_eq!(network.requests.borrow().len(), 1);
    assert_eq!(network.requests.borrow()[0].body.as_deref(), Some(b"text=last&upload=".as_slice()));
    script(&mut window, "form.target='other';form.submit()");
    window.run_tasks();
    assert_eq!(network.requests.borrow().len(), 1, "an unmatched name must not reuse OTHER");
    script(&mut window, "form.target='OTHER';form.method='get';form.submit()");
    window.run_tasks();
    check(
        &mut window,
        "document.getElementById('other').contentDocument.body.textContent==='text=last&upload='",
    );
    assert_eq!(network.requests.borrow()[1].method, "GET");
    assert!(network.requests.borrow()[1].body.is_none());
}

#[test]
fn removed_forms_and_destroyed_target_navigables_do_not_send_planned_requests() {
    let (mut window, network) = window();
    script(&mut window, "var form=document.getElementById('form');form.submit();form.remove()");
    window.run_tasks();
    assert!(network.requests.borrow().is_empty());
    script(
        &mut window,
        "document.body.appendChild(form);form.submit();document.getElementById('frame').remove()",
    );
    window.run_tasks();
    assert!(network.requests.borrow().is_empty());
}

#[test]
fn top_level_submission_exposes_the_captured_plan_to_the_embedder() {
    let (mut window, _) = window();
    script(
        &mut window,
        r#"
      var form=document.getElementById('form');form.target='_self';form.submit();
      document.getElementById('text').value='late';form.action='/late';
    "#,
    );
    // It is planned in a task (HTML §4.10.22.3 "plan to navigate").
    assert!(window.take_form_submission().is_none());
    window.run_tasks();
    let plan = window.take_form_submission().unwrap();
    assert_eq!(plan.url.href(), "https://example.test/echo");
    assert_eq!(plan.post.unwrap().body, b"text=original&upload=");
    assert!(window.take_form_submission().is_none());
}

#[test]
fn file_selection_is_snapshotted_before_later_live_datatransfer_mutation() {
    let (mut window, network) = window();
    script(
        &mut window,
        r#"
      var transfer=new DataTransfer(),input=document.getElementById('file'),form=document.getElementById('form');
      input.files=transfer.files;
      transfer.items.add(new File(['real\u0000bytes'],'first.txt',{type:'text/plain',lastModified:12}));
      form.enctype='multipart/form-data';form.submit();
      transfer.items.clear();transfer.items.add(new File(['later'],'second.txt'));
    "#,
    );
    window.run_tasks();
    let requests = network.requests.borrow();
    let body = String::from_utf8_lossy(requests[0].body.as_ref().unwrap());
    assert!(body.contains("filename=\"first.txt\"\r\nContent-Type: text/plain\r\n\r\nreal\0bytes\r\n"));
    assert!(!body.contains("second.txt"));
}

#[test]
fn request_submit_retains_submitter_overrides_and_cancellation_blocks_transport() {
    let (mut window, network) = window();
    script(
        &mut window,
        r#"
      var form=document.getElementById('form'),button=document.getElementById('button'),seen=false;
      form.onsubmit=function(event){seen=event.submitter===button;event.preventDefault()};
      form.requestSubmit(button);
    "#,
    );
    window.run_tasks();
    check(&mut window, "seen");
    assert!(network.requests.borrow().is_empty());
    script(&mut window, "form.onsubmit=null;form.requestSubmit(button)");
    window.run_tasks();
    assert_eq!(network.requests.borrow()[0].url.pathname(), "/override");
    assert_eq!(
        network.requests.borrow()[0].body.as_deref(),
        Some(b"text=original&upload=&which=button".as_slice())
    );
}

#[test]
fn request_submit_validates_and_honors_novalidate_without_recursive_submit_events() {
    let (mut window, network) = window();
    script(
        &mut window,
        r#"
      var form=document.getElementById('form'),file=document.getElementById('file'),events=0,invalid=0;
      file.required=true;
      file.oninvalid=function(){invalid++;form.requestSubmit()};
      form.onsubmit=function(){events++;form.requestSubmit()};
      form.requestSubmit(document.getElementById('button'));
    "#,
    );
    window.run_tasks();
    check(&mut window, "events===0 && invalid===1");
    assert!(network.requests.borrow().is_empty());
    script(&mut window,"document.getElementById('button').formNoValidate=true;form.requestSubmit(document.getElementById('button'))");
    window.run_tasks();
    check(&mut window, "events===1 && invalid===1");
    assert_eq!(network.requests.borrow().len(), 1);
    script(&mut window, "form.noValidate=true;form.requestSubmit()");
    window.run_tasks();
    check(&mut window, "events===2 && invalid===1");
    assert_eq!(network.requests.borrow().len(), 2);
}

#[test]
fn request_submit_distinguishes_invalid_submitters_from_buttons_owned_by_another_form() {
    let (mut window, _) = window();
    check(
        &mut window,
        r#"
      var form=document.getElementById('form'),otherForm=document.createElement('form');
      var otherButton=document.createElement('button');otherForm.appendChild(otherButton);
      var typeErrors=[document.getElementById('text'),document.createElement('div'),{}].every(function(value){
        try{form.requestSubmit(value);return false}catch(error){return error instanceof TypeError}
      });
      var notFound=false;
      try{form.requestSubmit(otherButton)}catch(error){notFound=error.name==='NotFoundError'}
      typeErrors && notFound
    "#,
    );
}

#[test]
fn default_value_modes_reflect_and_hidden_charset_is_replaced_only_in_the_entry_list() {
    let (mut window, network) = window();
    check(
        &mut window,
        r#"
      var form=document.getElementById('form');
      form.acceptCharset='windows-1252';
      var hidden=document.createElement('input');hidden.type='hidden';hidden.name='_charset_';hidden.value='author';
      var text=document.createElement('input');text.type='hidden';text.name='legacy';text.value='é🌟';
      form.appendChild(hidden);form.appendChild(text);
      var changed=0,observer=new MutationObserver(function(records){changed+=records.length});
      observer.observe(text,{attributes:true,attributeFilter:['value']});text.value='é🌟';
      form.submit();
      form.getAttribute('accept-charset')==='windows-1252' && form.acceptCharset==='windows-1252' &&
        hidden.getAttribute('value')==='author' && hidden.value==='author' &&
        text.value==='é🌟' && text.defaultValue==='é🌟'
    "#,
    );
    window.vm.run_jobs();
    check(&mut window, "changed===1");
    window.run_tasks();
    let requests = network.requests.borrow();
    assert_eq!(
        requests[0].body.as_deref(),
        Some(b"text=original&upload=&_charset_=windows-1252&legacy=%E9%26%23127775%3B".as_slice())
    );
}

#[test]
fn a_child_form_can_navigate_its_own_context_and_a_same_origin_sibling() {
    let (mut window, network) = window();
    script(
        &mut window,
        r#"
      var frame=document.getElementById('frame'),child=frame.contentWindow,loaded=0;
      child.document.body.innerHTML='<form id="childForm" action="/self"><input name="q" value="self"></form>';
      var form=child.document.getElementById('childForm');
      frame.onload=function(){loaded++};
      child.HTMLFormElement.prototype.submit.call(form);
    "#,
    );
    window.run_tasks();
    check(&mut window, "loaded===1 && frame.contentDocument.body.textContent==='q=self'");
    script(
        &mut window,
        r#"
      child=frame.contentWindow;
      child.document.body.innerHTML='<form id="childForm" target="OTHER" action="/sibling"><input name="q" value="sibling"></form>';
      child.HTMLFormElement.prototype.submit.call(child.document.getElementById('childForm'));
    "#,
    );
    window.run_tasks();
    check(&mut window, "document.getElementById('other').contentDocument.body.textContent==='q=sibling'");
    assert_eq!(network.requests.borrow().len(), 2);
}
