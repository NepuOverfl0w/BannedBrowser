//! Exercise script credentials through the real page embedder and HTTP client.
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

#[test]
fn script_credentials_control_cookie_sending_and_storage_through_the_embedder() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| {
        if cfg!(windows) {
            "python".into()
        } else {
            "python3".into()
        }
    });
    let child = Command::new(python)
        .arg(repo.join("tests/server/testserver.py"))
        .args(["--port", "0", "--https-port", "0", "--exit-on-stdin-eof"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = Server(child);
    let mut stdout = BufReader::new(server.0.stdout.take().unwrap());
    let (mut port, mut https_port) = (0, 0);
    while port == 0 || https_port == 0 {
        let mut line = String::new();
        assert_ne!(stdout.read_line(&mut line).unwrap(), 0, "test server exited");
        if let Some(value) = line.trim().strip_prefix("PORT ") {
            port = value.parse::<u16>().unwrap();
        } else if let Some(value) = line.trim().strip_prefix("HTTPS_PORT ") {
            https_port = value.parse::<u16>().unwrap();
        }
    }
    let client = Client::new(ClientConfig {
        no_proxy_env: true,
        extra_ca_files: vec![repo.join("tests/certs/ca.pem")],
        ..Default::default()
    });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/page")).unwrap();
    let html = r#"
        <!doctype html><p id=out>pending</p><p id=policy>pending</p><p id=redirects>pending</p><p id=workers>pending</p><script>
        document.cookie='seed=1; Path=/';
        (async function(){
          var omitted=await (await fetch('/echo',{credentials:'omit'})).json();
          var normal=await (await fetch('/echo')).json();
          var included=await (await fetch('/echo',{credentials:'include'})).json();
          await fetch('/set-cookie?c=blocked%3D2%3B%20Path%3D%2F',{credentials:'omit'});
          var after=await (await fetch('/echo')).json();
          document.getElementById('out').textContent=JSON.stringify([
            omitted.headers.cookie||null,normal.headers.cookie,included.headers.cookie,after.headers.cookie]);
          var rejected=false;
          try {
            var cross='CROSS_URL/set-cookie?c='+encodeURIComponent('must-not-be-stored=1; Path=/; SameSite=None; Secure');
            await fetch('/set-cookie?to='+encodeURIComponent(cross),{mode:'same-origin',credentials:'include'});
          } catch(error) { rejected=error instanceof TypeError; }
          var afterCross=await (await fetch('/echo')).json();
          document.getElementById('policy').textContent=String(rejected)+':'+afterCross.headers.cookie;
          var redirectURL='/set-cookie?to='+encodeURIComponent(cross);
          var manual=await fetch(redirectURL,{redirect:'manual',credentials:'include'});
          var filtered=manual.type==='opaqueredirect' && manual.status===0 && manual.statusText==='' &&
            manual.url===new URL(redirectURL,location.href).href && manual.body===null &&
            !manual.redirected && manual.headers.get('location')===null &&
            Array.from(manual.headers).length===0 && (await manual.text())==='';
          var redirectError=false;
          try{await fetch(redirectURL,{redirect:'error',credentials:'include'})}
          catch(error){redirectError=error instanceof TypeError}
          var afterModes=await (await fetch('/echo')).json();
          document.getElementById('redirects').textContent=String(filtered)+':'+String(redirectError)+':'+afterModes.headers.cookie;
          function workerResult(url, shared, type, credentials){
            return new Promise(function(resolve){
              var worker=new (shared?SharedWorker:Worker)(url,{type,credentials,name:credentials});
              var target=shared?worker.port:worker;
              target.onmessage=function(event){resolve(event.data)};
              worker.onerror=function(){resolve('error')};
            });
          }
          var workerChecks=[];
          for(var shared of [false,true]){
            for(var type of ['classic','module']){
              for(var credentials of ['omit','same-origin','include']){
                var setup=type==='module'?
                  'import {receivedCookies as importedCookies} from "/cookie-script?module=1";':
                  'var entryCookies=receivedCookies;importScripts("/cookie-script");';
                var answer=type==='module'?'[receivedCookies,importedCookies]':'[entryCookies,receivedCookies]';
                var source=setup+(shared?
                  'onconnect=function(event){event.ports[0].postMessage('+answer+');close()};':
                  'postMessage('+answer+');close();');
                var url='/cookie-script?'+(type==='module'?'module=1&':'')+'source='+encodeURIComponent(source);
                var actual=await workerResult(url,shared,type,credentials);
                var expected=type==='module' && credentials==='omit'?null:'seed=1';
                workerChecks.push(Array.isArray(actual) && actual[0]===expected && actual[1]===expected);
              }
              workerChecks.push((await workerResult(redirectURL,shared,type,'include'))==='error');
            }
          }
          var afterWorkers=await (await fetch('/echo')).json();
          document.getElementById('workers').textContent=String(workerChecks.every(Boolean))+':'+afterWorkers.headers.cookie;
        })().catch(function(error){document.getElementById('out').textContent=String(error)});
        </script>
    "#.replace("CROSS_URL", &format!("https://127.0.0.1:{https_port}"));
    let mut page = Page::from_html(
        &client,
        &html,
        &url,
        PageConfig { viewport: (800.0, 600.0), ..Default::default() },
        200,
        false,
    );
    let output = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("out").unwrap());
    let policy = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("policy").unwrap());
    let redirects = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("redirects").unwrap());
    let workers = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("workers").unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while (output(&page) == "pending"
        || policy(&page) == "pending"
        || redirects(&page) == "pending"
        || workers(&page) == "pending")
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
        page.run_scripts();
    }
    assert_eq!(output(&page), r#"[null,"seed=1","seed=1","seed=1"]"#);
    assert_eq!(policy(&page), "true:seed=1");
    assert_eq!(redirects(&page), "true:true:seed=1");
    assert_eq!(workers(&page), "true:seed=1");
}
