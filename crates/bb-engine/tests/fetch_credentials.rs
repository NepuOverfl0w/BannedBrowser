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
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/page")).unwrap();
    let mut page = Page::from_html(
        &client,
        r#"
        <!doctype html><p id=out>pending</p><script>
        document.cookie='seed=1; Path=/';
        (async function(){
          var omitted=await (await fetch('/echo',{credentials:'omit'})).json();
          var normal=await (await fetch('/echo')).json();
          var included=await (await fetch('/echo',{credentials:'include'})).json();
          await fetch('/set-cookie?c=blocked%3D2%3B%20Path%3D%2F',{credentials:'omit'});
          var after=await (await fetch('/echo')).json();
          document.getElementById('out').textContent=JSON.stringify([
            omitted.headers.cookie||null,normal.headers.cookie,included.headers.cookie,after.headers.cookie]);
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
    assert_eq!(output(&page), r#"[null,"seed=1","seed=1","seed=1"]"#);
}
