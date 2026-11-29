//! Fetch §2.9: block restricted ports before DNS/proxy/transport, also after redirects.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

use bb_net::{Client, ClientConfig, NetErrorKind, Request};
use bb_url::Url;

#[test]
fn restricted_ports_fail_as_policy_errors_without_dns() {
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    for port in [0, 21, 25, 6667, 10080] {
        let request = Request::get(Url::parse(&format!("http://must-not-resolve.invalid:{port}/")).unwrap());
        assert_eq!(client.fetch(request).unwrap_err().kind, NetErrorKind::Blocked);
    }
}

#[test]
fn a_redirect_cannot_bypass_port_blocking() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://must-not-resolve.invalid:25/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let mut request = Request::get(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap());
    request.timeout = Duration::from_secs(5);
    let result = client.fetch(request);
    server.join().unwrap();
    assert_eq!(result.unwrap_err().kind, NetErrorKind::Blocked);
}
