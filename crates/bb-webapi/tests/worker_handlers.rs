//! Common WorkerGlobalScope handlers participate in normal event dispatch.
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

fn check(shared: bool, source: &str) {
    let url = Url::parse("https://example.test/worker.js").unwrap();
    let mut window = if shared {
        Window::new_shared_worker(url, Rc::new(Offline), "")
    } else {
        Window::new_worker(url, Rc::new(Offline), "")
    };
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn common_handlers_exist_and_default_to_null_in_both_worker_scopes() {
    for shared in [false, true] {
        check(
            shared,
            r#"
            ['onerror','onlanguagechange','onoffline','ononline','onrejectionhandled','onunhandledrejection']
              .every(function(name){return name in self && self[name]===null})
        "#,
        );
    }
}

#[test]
fn assigning_replacing_and_removing_handlers_changes_actual_dispatch() {
    for shared in [false, true] {
        check(
            shared,
            r#"
            ['onlanguagechange','onoffline','ononline','onrejectionhandled','onunhandledrejection']
              .every(function(name){
                var calls=[],type=name.slice(2),receiver;
                self[name]=function(event){calls.push('old');receiver=this};
                self.dispatchEvent(new Event(type));
                self[name]=function(event){calls.push(event.type)};
                self.dispatchEvent(new Event(type));
                self[name]=null;
                self.dispatchEvent(new Event(type));
                return calls.join(',')==='old,'+type && receiver===self && self[name]===null;
              })
        "#,
        );
    }
}

#[test]
fn window_and_reflected_body_online_handlers_keep_the_event_name() {
    let url = Url::parse("https://example.test/").unwrap();
    let mut window = Window::new(url, Rc::new(Offline));
    window.load_html("<!doctype html><body>");
    let result = window
        .vm
        .run_script(
            r#"
        var calls=[];
        window.ononline=function(event){calls.push(event.type)};
        window.dispatchEvent(new Event('online'));
        document.body.ononline=function(event){calls.push('body:'+event.type)};
        window.dispatchEvent(new Event('online'));
        document.body.ononline=null;
        window.dispatchEvent(new Event('online'));
        calls.join(',')==='online,body:online' && window.ononline===null
    "#,
        )
        .unwrap();
    assert!(matches!(result, Value::Bool(true)), "{result:?}");
}

#[test]
fn parsed_body_and_frameset_handlers_share_the_window_listener() {
    for tag in ["body", "frameset"] {
        let url = Url::parse("https://example.test/").unwrap();
        let mut window = Window::new(url, Rc::new(Offline));
        window.load_html(&format!("<!doctype html><{tag} ononline=\"globalThis.onlineEvent=event.type\">"));
        let result = window
            .vm
            .run_script(
                r#"
            window.dispatchEvent(new Event('online'));
            onlineEvent==='online' && document.body.ononline===window.ononline &&
              !('ononline' in document.createElement('div'))
        "#,
            )
            .unwrap();
        assert!(matches!(result, Value::Bool(true)), "{tag}: {result:?}");
    }
}
