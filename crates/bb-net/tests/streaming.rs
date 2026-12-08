//! Streamed responses over HTTP/1.1 (`Request::stream`): the head goes to the sink as soon as
//! it arrives and the body piece by piece, for chunked, Content-Length and close-delimited
//! bodies; a sink that returns false stops the fetch; a content-coded body is decoded and
//! handed over at the end; redirects the fetch follows aren't streamed; data: URLs stream
//! whole.
use bb_net::{Client, ClientConfig, NetErrorKind, Request, StreamPart};
use bb_url::Url;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Serve each connection with `script`: (bytes to send, then milliseconds to wait) steps,
/// after reading the request head. Returns the server's base URL.
fn serve(scripts: Vec<Vec<(&'static [u8], u64)>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for script in scripts {
            let Ok((mut s, _)) = listener.accept() else { return };
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if s.read(&mut b).unwrap_or(0) == 0 {
                    break;
                }
                head.push(b[0]);
            }
            for (bytes, wait) in script {
                if s.write_all(bytes).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(wait));
            }
        }
    });
    format!("http://127.0.0.1:{port}")
}

type Log = Arc<Mutex<Vec<(u128, String)>>>;

fn streamed(url: &str) -> (Result<bb_net::Response, bb_net::NetError>, Vec<(u128, String)>) {
    let log: Log = Arc::default();
    let sink_log = log.clone();
    let start = Instant::now();
    let mut req = Request::get(Url::parse(url).unwrap());
    req.stream = Some(Arc::new(move |part: StreamPart<'_>| {
        let what = match part {
            StreamPart::Head(r) => format!("head {} {}", r.status, r.url.pathname()),
            StreamPart::Data(d) => String::from_utf8_lossy(d).into_owned(),
        };
        let stop = what.contains("stop");
        sink_log.lock().unwrap().push((start.elapsed().as_millis(), what));
        !stop
    }));
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let r = client.fetch(req);
    let events = log.lock().unwrap().clone();
    (r, events)
}

fn text(events: &[(u128, String)]) -> String {
    events.iter().skip(1).map(|(_, s)| s.as_str()).collect()
}

#[test]
fn chunked_content_length_and_close_delimited_bodies_stream() {
    let base = serve(vec![
        vec![
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", 0),
            (b"4\r\none \r\n", 300),
            (b"4\r\ntwo \r\n", 300),
            (b"5\r\nthree\r\n0\r\n\r\n", 0),
        ],
        vec![(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nfirst", 300), (b"end", 0)],
        vec![(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nopen ", 300), (b"ended", 0)],
    ]);
    let (r, events) = streamed(&format!("{base}/chunked"));
    let r = r.unwrap();
    assert!(r.streamed && r.body.is_empty() && r.complete);
    assert_eq!(events[0].1, "head 200 /chunked");
    assert_eq!(text(&events), "one two three");
    // The head and the first chunk came before the server sent the rest (600 ms later).
    assert!(events[0].0 < 250 && events[1].0 < 250, "{events:?}");
    assert!(events.last().unwrap().0 >= 500, "{events:?}");

    let (r, events) = streamed(&format!("{base}/length"));
    assert!(r.unwrap().complete);
    assert_eq!(text(&events), "firstend");
    assert!(events[1].0 < 250, "{events:?}");

    let (_, events) = streamed(&format!("{base}/close"));
    assert_eq!(text(&events), "open ended");
    assert!(events[1].0 < 250, "{events:?}");
}

#[test]
fn a_sink_stops_the_fetch() {
    let base = serve(vec![vec![
        (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", 0),
        (b"4\r\nstop\r\n", 3000),
        (b"0\r\n\r\n", 0),
    ]]);
    let started = Instant::now();
    let (r, events) = streamed(&format!("{base}/x"));
    assert_eq!(r.unwrap_err().kind, NetErrorKind::Cancelled);
    assert_eq!(text(&events), "stop");
    assert!(started.elapsed() < Duration::from_millis(2000));
}

#[test]
fn coded_bodies_redirects_and_data_urls() {
    let mut gz = flate2_gzip(b"zipped text");
    let gz: &'static [u8] = Box::leak(std::mem::take(&mut gz).into_boxed_slice());
    let head: &'static [u8] = Box::leak(
        format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", gz.len())
            .into_bytes()
            .into_boxed_slice(),
    );
    let base = serve(vec![
        vec![(head, 0), (gz, 0)],
        vec![(b"HTTP/1.1 302 Found\r\nLocation: /there\r\nContent-Length: 4\r\n\r\nskip", 0)],
        vec![(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nthere", 0)],
    ]);
    let (_, events) = streamed(&format!("{base}/gz"));
    assert_eq!(text(&events), "zipped text");
    // Only the final response streams.
    let (r, events) = streamed(&format!("{base}/here"));
    assert_eq!(r.unwrap().url.pathname(), "/there");
    assert_eq!(events.iter().map(|e| e.1.as_str()).collect::<Vec<_>>(), ["head 200 /there", "there"]);
    let (_, events) = streamed("data:text/plain,inline");
    assert_eq!(text(&events), "inline");
}

/// A gzip member for `data` (stored blocks: no compressor needed in the test).
fn flate2_gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    out.push(1); // final stored block
    out.extend_from_slice(&(data.len() as u16).to_le_bytes());
    out.extend_from_slice(&(!(data.len() as u16)).to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}
