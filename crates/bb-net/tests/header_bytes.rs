//! RFC 9110 field values are bytes, not implicitly UTF-8 encoded Unicode.
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use bb_net::{Client, ClientConfig, NetErrorKind, Request};
use bb_url::Url;

#[test]
fn http1_preserves_non_ascii_request_and_response_field_bytes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nX-Raw: \xa0\x80\xe9\xff\xa0 \t\r\nConnection: close\r\n\r\n").unwrap();
        request
    });
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let mut request = Request::get(Url::parse(&format!("http://{address}/")).unwrap());
    request.timeout = Duration::from_secs(5);
    request.headers.append("X-Raw", "caf\u{c3}\u{a9}\u{ff}");
    let response = client.fetch(request).unwrap();
    assert_eq!(response.headers.get("x-raw"), Some("\u{a0}\u{80}\u{e9}\u{ff}\u{a0}"));
    let request = server.join().unwrap();
    assert!(request
        .windows(b"X-Raw: caf\xc3\xa9\xff\r\n".len())
        .any(|bytes| bytes == b"X-Raw: caf\xc3\xa9\xff\r\n"));
}

#[test]
fn invalid_fields_fail_before_opening_a_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    for (name, value) in
        [("x-test", "\u{100}"), ("x-test", "value\r\ninjected: yes"), ("x-test\r\ninjected", "value")]
    {
        let mut request = Request::get(url.clone());
        request.headers.append(name, value);
        assert_eq!(client.fetch(request).unwrap_err().kind, NetErrorKind::Protocol);
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
}

#[test]
fn hpack_preserves_every_octet_in_a_field_value() {
    let bytes: Vec<u8> = (0..=255).collect();
    let block = bb_net::h2::hpack::encode_bytes(&[(b"x-raw", &bytes)]);
    let fields = bb_net::h2::hpack::Decoder::new(4096, 65536).decode(&block).unwrap();
    assert_eq!(fields, vec![(b"x-raw".to_vec(), bytes)]);
}

#[test]
fn redirect_locations_decode_utf8_bytes_before_url_parsing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut redirected = Vec::new();
        for response in [
            &b"HTTP/1.1 302 Found\r\nLocation: /caf\xc3\xa9\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            redirected = request;
            socket.write_all(response).unwrap();
        }
        redirected
    });
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let mut request = Request::get(Url::parse(&format!("http://{address}/")).unwrap());
    request.timeout = Duration::from_secs(5);
    let response = client.fetch(request).unwrap();
    assert_eq!(response.url.pathname(), "/caf%C3%A9");
    assert!(server.join().unwrap().starts_with(b"GET /caf%C3%A9 HTTP/1.1\r\n"));
}
