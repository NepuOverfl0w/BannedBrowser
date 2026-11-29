//! Verify final, decoded, cached and uploaded HTTP responses through real Fetch.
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
fn integrity_checks_real_decoded_bytes_and_rejects_mismatches_before_exposure() {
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
        cache: Some(Arc::new(bb_net::cache::HttpCache::in_memory(1 << 20))),
        ..Default::default()
    });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/page")).unwrap();
    // Digests here were generated independently with hashlib over the fixture
    // bytes, not with the implementation being tested.
    let html=r#"
        <!doctype html><p id=out>pending</p><script>
        (async function(){
          var checks=[],hello='Hello, BannedBrowser!';
          var hashes=[
            'sha256-2SFfawuN/Myg3H1TSkUFO5738x2WmafbcUBRu29eCnI=',
            'sha384-MmzQo0ifeTthurgku7oD06/LHkSaTtT58GlXgvk+ZadqJDx0b/YY3aRYAGR7urWL',
            'sha512-+oZ29hHJLZcRruCM46h2XycESoqPxQYWjG/Ryl3NKKSpDp5e59pwct/FMOhOez5R+s0XTEeW0UjQ2z/rBahtWA=='
          ];
          var bad='sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=';
          async function rejected(path,init){
            try{await fetch(path,init);return false}catch(error){return error instanceof TypeError}
          }
          for(var integrity of hashes){
            checks.push((await (await fetch('/hello',{integrity})).text())===hello);
          }
          checks.push(await rejected('/hello',{integrity:bad}));
          checks.push(await rejected('/hello',{integrity:hashes[0]+' sha512-invalid'}));
          checks.push((await (await fetch('/hello',{integrity:bad+' '+hashes[1]})).text())===hello);
          checks.push((await (await fetch('/set-cookie?to=%2Fhello',{integrity:hashes[0]})).text())===hello);
          var zipped=await fetch('/gzip',{integrity:'sha256-E+tfYRPDRP57Yeu8Gi27SSrC5d6426wWk1GvmJ7Q7QE='});
          checks.push((await zipped.text())==='gzip body '.repeat(100));
          var cached='/cache?id=integrity&cc=max-age%3D600';
          var cacheHash='sha256-Rlr+wZCme1TrRX9taG+b05zxbNg4Cb5wBuWIleM19vQ=';
          checks.push((await (await fetch(cached,{integrity:cacheHash})).text())==='hits=1');
          var cacheResponse=await fetch(cached,{integrity:cacheHash});
          checks.push((await cacheResponse.text())==='hits=1' && cacheResponse.headers.get('x-hits')==='1');
          checks.push(await rejected(cached,{integrity:bad}));
          var body=new ReadableStream({start(controller){
            controller.enqueue(new Uint8Array([7,8]));controller.close();
          }});
          checks.push((await (await fetch('/hello',{method:'POST',body,duplex:'half',integrity:hashes[0]})).text())===hello);
          checks.push(await rejected('CROSS_ORIGIN/hello',{mode:'no-cors',integrity:hashes[0]}));
          checks.push((await fetch('CROSS_ORIGIN/hello',{mode:'no-cors',integrity:''})).type==='opaque');
          checks.push(await rejected('/set-cookie?to=%2Fhello',{redirect:'manual',
            integrity:'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='}));
          checks.push((await (await fetch('/hello',{integrity:'unknown-token'})).text())===hello);
          var request=new Request('/hello',{integrity:hashes[0]});
          checks.push((await (await fetch(request.clone())).text())===hello);
          document.getElementById('out').textContent=JSON.stringify(checks);
        })().catch(function(error){document.getElementById('out').textContent=String(error)});
        </script>
    "#.replace("CROSS_ORIGIN",&format!("https://127.0.0.1:{https_port}"));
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
    assert_eq!(output(&page), format!("[{}]", vec!["true"; 17].join(",")));
}
