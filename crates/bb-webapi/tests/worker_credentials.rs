//! Worker entry and imported script requests retain their credential policy.
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{Credentials, HttpRequest, HttpResponse};
use bb_webapi::worker::WorkerNet;
use bb_webapi::{Embedder, Window};

#[derive(Default)]
struct Network {
    requests: Mutex<Vec<HttpRequest>>,
}
impl WorkerNet for Network {
    fn fetch(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let path = request.url.pathname();
        let shared = request.url.search().contains("shared");
        let done = if shared {
            "onconnect=function(event){event.ports[0].postMessage('done');close()};"
        } else {
            "postMessage('done');close();"
        };
        let source = match path.as_str() {
            "/module.js" if shared => {
                "import './dependency.js';onconnect=async function(event){await import('./dynamic.js');event.ports[0].postMessage('done');close()};".into()
            }
            "/module.js" => {
                format!("import './dependency.js';import('./dynamic.js').then(function(){{{done}}});")
            }
            "/classic.js" => format!("importScripts('./dependency.js');{done}"),
            "/redirect.js" => {
                if shared {
                    "onconnect=function(event){event.ports[0].postMessage('executed');close()};".into()
                } else {
                    "postMessage('executed');close();".into()
                }
            }
            _ => String::new(),
        };
        let response = HttpResponse {
            url: if path == "/redirect.js" {
                Url::parse("https://other.test/redirected.js").unwrap()
            } else {
                request.url.clone()
            },
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/javascript".into())],
            body: source.into_bytes(),
            body_error: None,
            timing: None,
        };
        self.requests.lock().unwrap().push(request);
        Ok(response)
    }
}

struct Host(Arc<Network>);
impl Embedder for Host {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("window scripts are not loaded".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn worker_net(&self) -> Option<Arc<dyn WorkerNet>> {
        Some(self.0.clone())
    }
    fn nested_browsing(&self) -> bool {
        true
    }
}

fn window() -> (Window, Arc<Network>) {
    let network = Arc::new(Network::default());
    (Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Host(network.clone()))), network)
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

fn wait_for_result(window: &mut Window, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        window.run_tasks();
        let result = window.vm.run_script("result").unwrap();
        if !matches!(result, Value::Undefined) {
            let Value::String(result) = result else { panic!("{result:?}") };
            assert_eq!(bb_js::vm::to_rust(&result), expected);
            return;
        }
        assert!(Instant::now() < deadline, "worker did not report a result");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn start(window: &mut Window, shared: bool, module: bool, credentials: &str, path: &str) {
    let ctor = if shared { "SharedWorker" } else { "Worker" };
    let target = if shared { "worker.port" } else { "worker" };
    let source = format!(
        "var result;var worker=new {ctor}('{path}?{}',{{type:'{}',credentials:'{credentials}',name:'{credentials}'}});\
         {target}.onmessage=function(event){{result=event.data}};\
         worker.onerror=function(){{result='error'}};",
        if shared { "shared" } else { "dedicated" },
        if module { "module" } else { "classic" },
    );
    window.vm.run_script(&source).unwrap();
}

fn verify_policy(shared: bool, module: bool) {
    for mode in ["omit", "same-origin", "include"] {
        let (mut window, network) = window();
        start(&mut window, shared, module, mode, if module { "/module.js" } else { "/classic.js" });
        wait_for_result(&mut window, "done");
        let requests = network.requests.lock().unwrap();
        assert_eq!(requests.len(), if module { 3 } else { 2 });
        let origin = Url::parse("https://example.test/").unwrap().origin();
        let expected = if module {
            match mode {
                "omit" => Credentials::Omit,
                "include" => Credentials::Include,
                _ => Credentials::SameOrigin(origin.clone()),
            }
        } else {
            Credentials::SameOrigin(origin.clone())
        };
        assert!(requests.iter().all(|request| request.credentials == expected), "{requests:?}");
        assert_eq!(requests[0].allowed_origin, Some(origin));
        assert!(requests[1..].iter().all(|request| request.allowed_origin.is_none()));
    }
}

#[test]
fn dedicated_module_workers_keep_credentials_for_entry_static_and_dynamic_imports() {
    verify_policy(false, true);
}

#[test]
fn shared_module_workers_keep_credentials_for_entry_static_and_dynamic_imports() {
    verify_policy(true, true);
}

#[test]
fn classic_workers_ignore_credentials_options_for_entry_and_import_scripts() {
    verify_policy(false, false);
    verify_policy(true, false);
}

#[test]
fn invalid_credentials_throw_before_other_option_members_are_read() {
    let (mut window, network) = window();
    check(
        &mut window,
        r#"
        var getters=[];
        [Worker,SharedWorker].every(function(Constructor){
          return ['invalid','',null,0].every(function(credentials){
            try{
              new Constructor('/script.js',{
                get credentials(){getters.push('credentials');return credentials},
                get name(){getters.push('name')},
                get type(){getters.push('type')}
              });
              return false;
            }catch(error){return error instanceof TypeError}
          });
        }) && getters.length===8 && getters.every(function(member){return member==='credentials'})
    "#,
    );
    assert!(network.requests.lock().unwrap().is_empty());
}

#[test]
fn cross_origin_final_entry_scripts_never_execute_in_classic_or_module_workers() {
    for shared in [false, true] {
        for module in [false, true] {
            let (mut window, network) = window();
            start(&mut window, shared, module, "include", "/redirect.js");
            wait_for_result(&mut window, "error");
            let requests = network.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].allowed_origin,
                Some(Url::parse("https://example.test/").unwrap().origin())
            );
        }
    }
}

#[test]
fn inherited_about_blank_origin_is_the_worker_client_origin() {
    for shared in [false, true] {
        let (mut window, network) = window();
        window.load_html("<!doctype html><iframe id=child></iframe>");
        window.settle_frames();
        let ctor = if shared { "SharedWorker" } else { "Worker" };
        let target = if shared { "worker.port" } else { "worker" };
        window
            .vm
            .run_script(&format!(
                r#"
            var result,child=document.getElementById('child').contentWindow;
            var worker=new child.{ctor}('/classic.js?{}');
            {target}.onmessage=function(event){{result=event.data}};
            worker.onerror=function(){{result='error'}};
        "#,
                if shared { "shared" } else { "dedicated" }
            ))
            .unwrap();
        wait_for_result(&mut window, "done");
        let requests = network.requests.lock().unwrap();
        let origin = Url::parse("https://example.test/").unwrap().origin();
        assert_eq!(requests[0].allowed_origin, Some(origin.clone()));
        assert_eq!(requests[0].credentials, Credentials::SameOrigin(origin));
    }
}
