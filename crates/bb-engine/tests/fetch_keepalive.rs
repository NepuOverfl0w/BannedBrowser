//! Rolling quotas and owner teardown through the real asynchronous HTTP client.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;

#[test]
fn keepalive_quota_limits_real_requests_and_transport_survives_page_drop() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let (received_tx, received_rx) = mpsc::channel();
    let (held_tx, held_rx) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let held_rx = Arc::new(Mutex::new(held_rx));
    let dropped_rx = Arc::new(Mutex::new(dropped_rx));
    let server = std::thread::spawn(move || {
        let mut threads = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        for _ in 0..5 {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing keepalive HTTP request");
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            let (tx, held, dropped) = (received_tx.clone(), held_rx.clone(), dropped_rx.clone());
            threads.push(std::thread::spawn(move || {
                let (path, body) = read_request(&socket);
                tx.send((path.clone(), body.len())).unwrap();
                match path.as_str() {
                    "/held" => held.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap(),
                    "/after-drop" => dropped.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap(),
                    "/fast" | "/small" | "/fresh" => {}
                    _ => panic!("quota-blocked request reached the server: {path}"),
                }
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
    });
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let url = Url::parse(&format!("http://{address}/")).unwrap();
    let html = r#"<!doctype html><p id=out>pending</p><script>
        (async function(){
          function send(path,size){return fetch(path,{method:'POST',keepalive:true,body:'x'.repeat(size)})}
          async function rejects(path,size){
            try{await send(path,size);return false}catch(error){return error instanceof TypeError}
          }
          var checks={};
          var first=send('/held',65535);
          var second=send('/fast',1).then(async function(){
            checks.partial=await rejects('/too-large',2);
            checks.small=(await send('/small',1)).status===200;
          });
          var full=rejects('/overflow',1).then(function(value){checks.full=value});
          await Promise.all([first,second,full]);
          checks.fresh=(await send('/fresh',65536)).status===200;
          document.getElementById('out').textContent=String(
            checks.partial && checks.small && checks.full && checks.fresh);
          fetch('/after-drop',{method:'POST',keepalive:true,body:'after owner teardown'});
        })().catch(function(error){document.getElementById('out').textContent=String(error)});
    </script>"#;
    let mut page = Page::from_html(&client, html, &url, PageConfig::default(), 200, false);
    let output = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("out").unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut requests = Vec::new();
    let mut held_released = false;
    while output(&page) == "pending" && Instant::now() < deadline {
        page.run_scripts();
        for request in received_rx.try_iter() {
            if request.0 == "/small" && !held_released {
                held_tx.send(()).unwrap();
                held_released = true;
            }
            requests.push(request);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(output(&page), "true");
    drop(page);
    drop(client);
    // The final response is not sent until after the Page and its VM are gone.
    dropped_tx.send(()).unwrap();
    server.join().unwrap();
    requests.extend(received_rx.try_iter());
    requests.sort();
    assert_eq!(
        requests,
        [
            ("/after-drop".into(), 20),
            ("/fast".into(), 1),
            ("/fresh".into(), 65536),
            ("/held".into(), 65535),
            ("/small".into(), 1),
        ]
    );
}

fn read_request(socket: &TcpStream) -> (String, Vec<u8>) {
    // An accepted socket inherits the listener's non-blocking mode on Windows.
    socket.set_nonblocking(false).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut reader = BufReader::new(socket);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let path = first.split_whitespace().nth(1).unwrap().to_string();
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap()
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (path, body)
}
