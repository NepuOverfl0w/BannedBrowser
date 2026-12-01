//! Request defaults and invalid response fields through the actual engine client.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;

#[test]
fn fetch_accept_defaults_and_null_header_rejection_reach_real_http() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        for _ in 0..4 {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing test request");
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            // An accepted socket inherits the listener's non-blocking mode on Windows.
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&socket);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let (mut accept, mut length) = (String::new(), 0usize);
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    match name.to_ascii_lowercase().as_str() {
                        "accept" => accept = value.trim().to_string(),
                        "content-length" => length = value.trim().parse().unwrap(),
                        _ => {}
                    }
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let invalid = request_line.contains("/invalid ");
            if invalid {
                socket.write_all(b"HTTP/1.1 200 OK\r\nX-Invalid: x\0x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
            } else {
                if request_line.starts_with("POST ") {
                    assert_eq!(body, [7, 8]);
                }
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{accept}",
                    accept.len()
                )
                .unwrap();
            }
        }
    });
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let url = Url::parse(&format!("http://{addr}/")).unwrap();
    let html = r#"<!doctype html><p id=out>pending</p><script>
        (async function(){
          var values=[];
          values.push(await (await fetch('/default')).text()==='*/*');
          values.push(await (await fetch('/custom',{headers:{Accept:'application/json'}})).text()==='application/json');
          var body=new ReadableStream({start(controller){
            controller.enqueue(new Uint8Array([7,8]));controller.close();
          }});
          values.push(await (await fetch('/stream',{method:'POST',body,duplex:'half'})).text()==='*/*');
          try{await fetch('/invalid');values.push(false)}catch(error){values.push(error instanceof TypeError)}
          document.getElementById('out').textContent=JSON.stringify(values);
        })().catch(function(error){document.getElementById('out').textContent=String(error)});
    </script>"#;
    let mut page = Page::from_html(&client, html, &url, PageConfig::default(), 200, false);
    let output = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("out").unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while output(&page) == "pending" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
        page.run_scripts();
    }
    assert_eq!(output(&page), "[true,true,true,true]");
    server.join().unwrap();
}
