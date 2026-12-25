//! Transport to the pinned WPT server: fixture execution is upstream code, not
//! a collection of test-specific responses. Browser algorithms stay in Rust.
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};

static TRANSPORT: OnceLock<Transport> = OnceLock::new();

/// Match wptserve's primary ports. Pinned fixtures concatenate explicit ports
/// into expected URLs, so default 80/443 would conflict with URL serialization.
pub fn origin(secure: bool) -> &'static str {
    if secure {
        "https://web-platform.test:8443"
    } else {
        "http://web-platform.test:8000"
    }
}

struct Transport {
    port: u16,
    /// The fixture server's pywebsocket3 port (WPT's websockets/handlers).
    ws_port: u16,
    client: bb_net::Client,
}

pub struct Server {
    child: Child,
}

impl Server {
    pub fn start(root: &Path) -> Self {
        let python = std::env::var_os("PYTHON").unwrap_or_else(|| {
            if cfg!(windows) {
                "python".into()
            } else {
                "python3".into()
            }
        });
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/server/wptserver.py");
        let child = Command::new(python)
            .arg("-u")
            .arg(script)
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start pinned WPT fixture server; install tests/server/requirements.txt");
        let mut server = Self { child };
        let mut line = String::new();
        BufReader::new(server.child.stdout.as_mut().expect("WPT stdout"))
            .read_line(&mut line)
            .expect("read WPT server startup");
        let mut ports = line.split_whitespace().map(str::parse::<u16>);
        let (Some(Ok(port)), Some(Ok(ws_port))) = (ports.next(), ports.next()) else {
            panic!("WPT server failed to start; fetch suites and install tests/server/requirements.txt");
        };
        // A browser's HTTP cache (bb-net's, in memory) between the pages and the server, so
        // requests' cache modes (Fetch §4.5) and the server's caching headers apply.
        let cache = Some(std::sync::Arc::new(bb_net::cache::HttpCache::in_memory(256 << 20)));
        let client =
            bb_net::Client::new(bb_net::ClientConfig { no_proxy_env: true, cache, ..Default::default() });
        assert!(TRANSPORT.set(Transport { port, ws_port, client }).is_ok(), "WPT server already started");
        server
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Closing stdin requests graceful shutdown, including the stash subprocess.
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

pub fn fetch(req: HttpRequest) -> Result<HttpResponse, String> {
    let server = TRANSPORT.get().ok_or("WPT fixture server is not running")?;
    let logical = req.url.clone();
    let outgoing = outgoing(server, req)?;
    let start = std::time::Instant::now();
    let response = server.client.fetch(outgoing).map_err(|error| error.to_string())?;
    Ok(web_response(logical, response, start))
}

/// bb-net's phase instants as offsets from `start`, when the request was handed over.
fn net_timing(start: std::time::Instant, resp: &bb_net::Response) -> bb_webapi::net::NetTiming {
    let t = &resp.timing;
    let ms =
        |i: Option<std::time::Instant>| i.map(|i| i.saturating_duration_since(start).as_secs_f64() * 1000.0);
    bb_webapi::net::NetTiming {
        domain_lookup_start: ms(t.domain_lookup_start),
        domain_lookup_end: ms(t.domain_lookup_end),
        connect_start: ms(t.connect_start),
        connect_end: ms(t.connect_end),
        secure_connection_start: ms(t.secure_connection_start),
        request_start: ms(t.request_start),
        response_start: ms(t.response_start),
        response_end: ms(t.response_end),
        encoded_body_size: if resp.cache == bb_net::cache::CacheStatus::Network {
            t.encoded_body_size
        } else {
            resp.body.len() as u64
        },
        cache: match resp.cache {
            bb_net::cache::CacheStatus::Network => bb_webapi::net::CacheState::Network,
            bb_net::cache::CacheStatus::Hit => bb_webapi::net::CacheState::Local,
            bb_net::cache::CacheStatus::Revalidated => bb_webapi::net::CacheState::Validated,
        },
        protocol: match resp.version {
            "HTTP/2" => "h2",
            "HTTP/1.1" => "http/1.1",
            "HTTP/1.0" => "http/1.0",
            _ => "",
        }
        .to_string(),
    }
}

/// bb-net's response to the bridge as the logical URL's.
fn web_response(url: Url, response: bb_net::Response, start: std::time::Instant) -> HttpResponse {
    let timing = Some(net_timing(start, &response));
    HttpResponse {
        url,
        status: response.status,
        status_text: response.status_text,
        headers: response.headers.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect(),
        body: response.body,
        body_error: (!response.complete).then(|| "the response body ended early".to_string()),
        timing,
    }
}

/// `fetch`, with the response handed to `sink` as it arrives (bb-net's `Request::stream`);
/// the contract of `WorkerNet::fetch_streaming`.
#[allow(dead_code)] // wpt_fixture_server.rs shares this module without streaming.
pub fn fetch_streaming(
    req: HttpRequest,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    sink: Box<dyn FnMut(bb_webapi::net::StreamEvent<'_>) -> bool + Send>,
) -> Result<(), String> {
    let server = TRANSPORT.get().ok_or("WPT fixture server is not running")?;
    let logical = req.url.clone();
    let mut outgoing = outgoing(server, req)?;
    outgoing.cancel = bb_net::CancelToken::from_flag(cancel);
    let start = std::time::Instant::now();
    let sink = std::sync::Mutex::new(sink);
    outgoing.stream = Some(std::sync::Arc::new(move |part: bb_net::StreamPart<'_>| {
        let Ok(mut sink) = sink.lock() else { return false };
        match part {
            bb_net::StreamPart::Head(r) => {
                let mut head = web_response(logical.clone(), r.clone(), start);
                head.body_error = None;
                sink(bb_webapi::net::StreamEvent::Head(Box::new(head)))
            }
            bb_net::StreamPart::Data(d) => sink(bb_webapi::net::StreamEvent::Data(d)),
        }
    }));
    match server.client.fetch(outgoing) {
        Ok(r) if !r.complete => Err("the response body ended early".into()),
        Ok(_) => Ok(()),
        Err(e) if e.kind == bb_net::NetErrorKind::Cancelled => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// The bridge request for `req`.
fn outgoing(server: &Transport, req: HttpRequest) -> Result<bb_net::Request, String> {
    let mut local = Url::parse(&format!("http://127.0.0.1:{}/", server.port)).map_err(|e| e.to_string())?;
    // The bridge routes by X-BB-WPT-URL; the loopback path names the logical origin too, so
    // the HTTP cache keeps each origin's responses apart.
    local.set_pathname(&format!("/{}/{}{}", req.url.scheme(), req.url.host_with_port(), req.url.pathname()));
    local.set_search(&req.url.search());
    // The Referer header a browser sends (Referrer Policy §8.3, as bb-net does), for the
    // logical URL: the bridge's own loopback address would change what is cross-origin.
    let policy = bb_net::referrer::Policy::parse(&req.referrer_policy).unwrap_or_default();
    let referer =
        req.referrer.as_ref().and_then(|source| bb_net::referrer::determine(source, &req.url, policy));
    let mut outgoing = bb_net::Request::get(local);
    if let Some(r) = referer {
        outgoing.headers.set("Referer", &r.href());
    }
    outgoing.method = req.method;
    outgoing.body = req.body;
    outgoing.credentials = false;
    outgoing.follow_redirects = false;
    outgoing.cache_mode = match req.cache {
        bb_webapi::net::CacheMode::Default => bb_net::cache::CacheMode::Default,
        bb_webapi::net::CacheMode::NoStore => bb_net::cache::CacheMode::NoStore,
        bb_webapi::net::CacheMode::Reload => bb_net::cache::CacheMode::Reload,
        bb_webapi::net::CacheMode::NoCache => bb_net::cache::CacheMode::NoCache,
        bb_webapi::net::CacheMode::ForceCache => bb_net::cache::CacheMode::ForceCache,
        bb_webapi::net::CacheMode::OnlyIfCached => bb_net::cache::CacheMode::OnlyIfCached,
    };
    outgoing.timeout = std::time::Duration::from_secs(15);
    for (name, value) in req.headers {
        // bb-net's client drops a Cookie header from requests it sends without its own
        // credentials; the bridge restores the runner's cookies from this one.
        let name = if name.eq_ignore_ascii_case("cookie") { "X-BB-WPT-Cookie".to_string() } else { name };
        outgoing.headers.append(&name, &value);
    }
    outgoing.headers.set("X-BB-WPT-URL", &req.url.href_without_fragment());
    outgoing.headers.set("Host", &req.url.host_with_port());
    Ok(outgoing)
}

/// A WebSocket connection to a logical `ws:`/`wss:` URL on the fixture server's WebSocket
/// ports (8888, 8889): loopback transport to its pywebsocket3, as the HTTP bridge is (TLS
/// is not tested). `cookie` is the Cookie header to send; `store` is given the handshake
/// response's Set-Cookie values when the connection is announced.
#[allow(dead_code)] // wpt_fixture_server.rs shares this module without WebSockets.
pub fn websocket(
    req: &bb_webapi::websocket::Request,
    cookie: Option<String>,
    store: Box<dyn FnOnce(Vec<String>) + Send>,
) -> Result<(Box<dyn bb_webapi::websocket::Connection>, bb_webapi::websocket::Established), String> {
    let server = TRANSPORT.get().ok_or("WPT fixture server is not running")?;
    let host = req.url.host().map(|h| h.serialize()).unwrap_or_default();
    let wpt_host = host == "web-platform.test"
        || host.ends_with(".web-platform.test")
        || host == "not-web-platform.test"
        || host.ends_with(".not-web-platform.test");
    if !wpt_host || !matches!(req.url.port(), Some(8888 | 8889)) {
        return Err(format!("cannot connect to {}", req.url.host_with_port()));
    }
    let tcp = std::net::TcpStream::connect(("127.0.0.1", server.ws_port)).map_err(|e| e.to_string())?;
    let mut hs = bb_net::ws::Handshake::new(req.url.clone(), req.origin.clone());
    hs.protocols = req.protocols.clone();
    hs.cancel = bb_net::CancelToken::from_flag(req.cancel.clone());
    hs.timeout = std::time::Duration::from_secs(15);
    let mut extra = bb_net::Headers::new();
    if let Some(c) = cookie {
        extra.set("Cookie", &c);
    }
    if let Some(a) = hs.authorization() {
        extra.set("Authorization", &a);
    }
    let (socket, est) = bb_net::ws::handshake(Box::new(tcp), &hs, bb_net::USER_AGENT, &extra, &mut |_| {})
        .map_err(|e| e.to_string())?;
    let set_cookies: Vec<String> = est.headers.get_all("set-cookie").map(str::to_string).collect();
    let est = bb_webapi::websocket::Established {
        protocol: est.protocol,
        extensions: est.extensions,
        on_open: Some(Box::new(move || store(set_cookies))),
    };
    Ok((Box::new(NetSocket(socket)), est))
}

/// bb-net's WebSocket as bb-webapi's connection (as bb-engine adapts it).
struct NetSocket(bb_net::ws::Socket);

impl bb_webapi::websocket::Connection for NetSocket {
    fn run(
        self: Box<Self>,
        next: &mut dyn FnMut() -> Result<Option<bb_webapi::websocket::Command>, ()>,
        emit: &mut dyn FnMut(bb_webapi::websocket::ConnectionEvent),
    ) {
        use bb_net::ws::{Event, Outgoing};
        use bb_webapi::websocket::{Command, ConnectionEvent};
        let mut next = || {
            next().map(|c| {
                c.map(|c| match c {
                    Command::Text(s) => Outgoing::Text(s),
                    Command::Binary(b) => Outgoing::Binary(b),
                    Command::Close(code, reason) => Outgoing::Close(code, reason),
                    Command::Fail => Outgoing::Fail,
                })
            })
        };
        self.0.run(&mut next, &mut |e| {
            emit(match e {
                Event::Message { text, data } => ConnectionEvent::Message { text, data },
                Event::Sent(n) => ConnectionEvent::Sent(n),
                Event::ClosingStarted => ConnectionEvent::ClosingStarted,
                Event::Closed { clean, code, reason, failed } => {
                    ConnectionEvent::Closed { clean, code, reason, failed }
                }
            })
        });
    }
}
