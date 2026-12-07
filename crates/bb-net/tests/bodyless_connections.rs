//! Late illegal payloads after bodyless responses must not poison the pool.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

use bb_net::{Client, ClientConfig, Request};
use bb_url::Url;

#[test]
fn bodyless_responses_retire_connections_before_delayed_unsolicited_bytes() {
    for (method, status) in [("GET", 204), ("GET", 304), ("HEAD", 200)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (sent, ready) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            first.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            read_request(&first);
            write!(first, "HTTP/1.1 {status} OK\r\nContent-Length: 5\r\n\r\n").unwrap();
            first.flush().unwrap();
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            // Even a valid-looking unsolicited response must not become the
            // response to a later request on the same origin.
            let _ = first.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nforged");
            listener.set_nonblocking(true).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut second = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline, "bodyless connection was reused");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            // An accepted socket inherits the listener's non-blocking mode on Windows.
            second.set_nonblocking(false).unwrap();
            second.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            read_request(&second);
            second
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nreal")
                .unwrap();
        });
        let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
        let url = Url::parse(&format!("http://{addr}/")).unwrap();
        let mut request = Request::get(url.clone());
        request.method = method.into();
        request.timeout = Duration::from_secs(5);
        let response = client.fetch(request).unwrap();
        assert_eq!(response.status, status);
        assert!(response.body.is_empty());
        sent.send(()).unwrap();
        let mut request = Request::get(url);
        request.timeout = Duration::from_secs(5);
        let response = client.fetch(request).unwrap();
        assert_eq!(response.body, b"real");
        server.join().unwrap();
    }
}

fn read_request(stream: &std::net::TcpStream) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
    }
}

/// A body that breaks after the head (a malformed chunk, or the connection closing short of
/// Content-Length) still gives the response: its head and the bytes that arrived, marked
/// incomplete, so the Fetch layer can error the body stream (and not cache it).
#[test]
fn bodies_that_break_after_the_head_are_incomplete_responses() {
    let cases: [&[u8]; 2] = [
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\nzz\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello",
    ];
    for reply in cases {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            read_request(&s);
            s.write_all(reply).unwrap();
        });
        let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
        let mut request = Request::get(Url::parse(&format!("http://{addr}/")).unwrap());
        request.timeout = Duration::from_secs(5);
        let response = client.fetch(request).expect("the head arrived");
        assert_eq!(response.status, 200);
        assert!(!response.complete);
        assert_eq!(response.body, b"hello");
        server.join().unwrap();
    }
}
