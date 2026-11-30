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

fn raw_response(bytes: &[u8]) -> Result<bb_net::Response, bb_net::NetError> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let bytes = bytes.to_vec();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        // A client may close as soon as it detects an invalid field.
        let _ = socket.write_all(&bytes);
    });
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let mut request = Request::get(Url::parse(&format!("http://{address}/")).unwrap());
    request.timeout = Duration::from_secs(5);
    let response = client.fetch(request);
    server.join().unwrap();
    response
}

#[test]
fn http1_rejects_nul_in_the_response_head_and_trailers() {
    for field in [&b"X-Test: x\0x\r\n"[..], b"X-Test: first\r\n x\0x\r\n", b"X\0Test: value\r\n"] {
        let mut response = b"HTTP/1.1 200 OK\r\n".to_vec();
        response.extend_from_slice(field);
        response.extend_from_slice(b"Content-Length: 0\r\nConnection: close\r\n\r\n");
        assert_eq!(raw_response(&response).unwrap_err().kind, NetErrorKind::Protocol, "{field:?}");

        let mut response =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n".to_vec();
        response.extend_from_slice(field);
        response.extend_from_slice(b"\r\n");
        assert_eq!(raw_response(&response).unwrap_err().kind, NetErrorKind::Protocol, "{field:?}");
    }
    for response in [
        &b"HTTP/1.1 200 bad\0reason\r\nContent-Length: 0\r\n\r\n"[..],
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Test: value\r\n",
    ] {
        assert_eq!(raw_response(response).unwrap_err().kind, NetErrorKind::Protocol);
    }
}

#[test]
fn http1_skips_or_repairs_malformed_field_lines_as_browsers_do() {
    // (line, the X-Test value browsers end up with)
    for (field, expected) in [
        (&b"X-Test: x\rx\r\n"[..], Some("x x")),
        (b"X Test: value\r\n", None),
        (b"X-Test : value\r\n", Some("value")),
        (b"X-Test\t: value\r\n", Some("value")),
        (b"X-\xff: value\r\n", None),
        (b": value\r\n", None),
        (b"Missing-colon\r\n", None),
        (b" orphan-continuation\r\n", None),
        (b"Bad Name: one\r\n folded\r\n", None),
    ] {
        let mut response = b"HTTP/1.1 200 OK\r\n".to_vec();
        response.extend_from_slice(field);
        response.extend_from_slice(b"X-After: kept\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let r = raw_response(&response).unwrap_or_else(|e| panic!("{field:?}: {e:?}"));
        assert_eq!(r.headers.get("x-test"), expected, "{field:?}");
        assert_eq!(r.headers.get("x-after"), Some("kept"), "{field:?}");
        assert!(r.headers.iter().all(|(k, _)| !k.contains(' ') && !k.is_empty()), "{field:?}");

        let mut response =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n".to_vec();
        response.extend_from_slice(field);
        response.extend_from_slice(b"\r\n");
        assert!(raw_response(&response).is_ok(), "trailer {field:?}");
    }
    // A bare CR in the status line reads as SP.
    let r = raw_response(b"HTTP/1.1\r200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    assert_eq!(r.status, 200);
}

#[test]
fn http1_unfolds_only_the_last_duplicate_field_and_preserves_obs_text() {
    let response = raw_response(
        b"HTTP/1.1 200 OK\r\nSet-Cookie: first=1\r\nSet-Cookie: second=2;\r\n\tPath=/\r\n\
          X-Test: \tvalue\twith\tspaces \t\r\nX-Bytes: \x80\xff\r\nContent-Length: 0\r\n\r\n",
    )
    .unwrap();
    assert_eq!(response.headers.get_all("set-cookie").collect::<Vec<_>>(), ["first=1", "second=2; Path=/"]);
    assert_eq!(response.headers.get("x-test"), Some("value\twith\tspaces"));
    assert_eq!(response.headers.get("x-bytes"), Some("\u{80}\u{ff}"));
    let response = raw_response(b"HTTP/1.0 200 OK\nX-Legacy: \x0b\x0c\x01\x7f\nContent-Length: 0\n").unwrap();
    assert_eq!(response.headers.get("x-legacy"), Some("\u{b}\u{c}\u{1}\u{7f}"));
}

#[test]
fn randomized_response_field_bytes_never_panic_and_match_control_byte_rules() {
    let mut seed = 0x1941u64;
    for _ in 0..256 {
        let mut value = Vec::new();
        for _ in 0..16 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            // Exclude physical line breaks, tested separately above.
            value.push(match seed as u8 {
                b'\r' | b'\n' => b'x',
                byte => byte,
            });
        }
        let valid = !value.contains(&0);
        let mut response = b"HTTP/1.1 200 OK\r\nX-Random: ".to_vec();
        response.extend_from_slice(&value);
        response.extend_from_slice(b"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let result = raw_response(&response);
        assert_eq!(result.is_ok(), valid, "{value:?}: {result:?}");
    }
}
