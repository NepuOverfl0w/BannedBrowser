//! Request referrer controls must reach actual HTTP/HTTPS exchanges.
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
fn request_referrer_policies_control_real_headers_on_each_redirect_hop() {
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
    let url = Url::parse(&format!("http://127.0.0.1:{port}/page?client=1#fragment")).unwrap();
    let html = r#"
        <!doctype html><p id=out>pending</p><script>
        (async function(){
          var source=new URL('/source?secret=1#fragment',location.href);
          source.username='user';source.password='password';
          var full=location.origin+'/source?secret=1',origin=location.origin+'/',checks=[];
          var cross='CROSS_ORIGIN/echo?cors='+encodeURIComponent(location.origin);
          var policies=[
            ['',full,origin],['no-referrer',null,null],['no-referrer-when-downgrade',full,full],
            ['same-origin',full,null],['origin',origin,origin],['strict-origin',origin,origin],
            ['origin-when-cross-origin',full,origin],['strict-origin-when-cross-origin',full,origin],
            ['unsafe-url',full,full]
          ];
          for(var item of policies){
            var same=await (await fetch('/echo',{referrer:source.href,referrerPolicy:item[0]})).json();
            var other=await (await fetch(cross,{referrer:source.href,referrerPolicy:item[0]})).json();
            checks.push((same.headers.referer||null)===item[1],(other.headers.referer||null)===item[2]);
          }
          var none=await (await fetch('/echo',{referrer:'',referrerPolicy:'unsafe-url'})).json();
          checks.push(!('referer' in none.headers));
          var implicit=await (await fetch('/echo')).json();
          checks.push(implicit.headers.referer===location.origin+'/page?client=1');
          var redirect=await (await fetch('/set-cookie?to=%2Fecho&rp=origin',
            {referrer:source.href,referrerPolicy:'unsafe-url'})).json();
          checks.push(redirect.headers.referer===origin);
          var request=new Request('/echo',{referrer:source.href,referrerPolicy:'origin'});
          var cloned=await (await fetch(request.clone())).json();
          checks.push(cloned.headers.referer===origin);
          var stream=new ReadableStream({start(controller){
            controller.enqueue(new Uint8Array([65]));controller.close();
          }});
          var uploaded=await (await fetch('/echo',{method:'POST',body:stream,duplex:'half',
            referrer:source.href,referrerPolicy:'origin'})).json();
          checks.push(uploaded.headers.referer===origin && uploaded.body==='A');
          document.getElementById('out').textContent=JSON.stringify(checks);
        })().catch(function(error){document.getElementById('out').textContent=String(error)});
        </script>
    "#
    .replace("CROSS_ORIGIN", &format!("https://127.0.0.1:{https_port}"));
    let mut page = Page::from_html(
        &client,
        &html,
        &url,
        PageConfig { viewport: (800.0, 600.0), ..Default::default() },
        200,
        false,
    );
    let output = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("out").unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while output(&page) == "pending" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
        page.run_scripts();
    }
    assert_eq!(output(&page), format!("[{}]", vec!["true"; 23].join(",")));
}
