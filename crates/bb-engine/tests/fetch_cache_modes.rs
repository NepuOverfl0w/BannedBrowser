//! Exercise script cache modes through the real HTTP cache, not a mock embedder.
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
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
fn page_fetch_modes_control_cache_reads_writes_revalidation_and_network_fallback() {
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
        cache: Some(Arc::new(bb_net::cache::HttpCache::in_memory(1 << 20))),
        ..Default::default()
    });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/page")).unwrap();
    let mut page = Page::from_html(
        &client,
        r#"
        <!doctype html><p id=out>pending</p><script>
        (async function(){
          var fresh='/cache?id=page-fresh&cc=max-age%3D600';
          var values=[];
          for(var cache of ['default','default','no-store','default','reload','default','no-cache','force-cache','only-if-cached']){
            values.push(await (await fetch(fresh,{cache,mode:'same-origin'})).text());
          }
          var stale='/cache?id=page-stale&cc=max-age%3D0&etag=v1';
          values.push(await (await fetch(stale)).text());
          values.push(await (await fetch(stale,{cache:'force-cache'})).text());
          values.push(await (await fetch(stale,{cache:'only-if-cached',mode:'same-origin'})).text());
          var validated=await fetch(stale,{cache:'no-cache'});
          values.push(await validated.text());
          values.push(validated.headers.get('x-hits'));
          var missing='/cache?id=page-missing&cc=max-age%3D600',rejected=false;
          try{await fetch(missing,{cache:'only-if-cached',mode:'same-origin'})}
          catch(error){rejected=error instanceof TypeError}
          values.push(rejected);
          values.push(await (await fetch(missing)).text());
          var upload=new Request('/echo',{method:'POST',body:'transferred bytes',cache:'no-store',mode:'no-cors'});
          var copied=new Request(upload);
          var echo=await (await fetch(copied)).json();
          values.push(echo.body,upload.bodyUsed,copied.bodyUsed);
          document.getElementById('out').textContent=JSON.stringify(values);
        })().catch(function(error){document.getElementById('out').textContent=String(error)});
        </script>
    "#,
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
    assert_eq!(
        output(&page),
        r#"["hits=1","hits=1","hits=2","hits=1","hits=3","hits=3","hits=4","hits=4","hits=4","hits=1","hits=1","hits=1","hits=1","2",true,"hits=1","transferred bytes",true,true]"#
    );
}
