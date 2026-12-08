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
        let port = line
            .trim()
            .parse()
            .expect("WPT server failed to start; fetch suites and install tests/server/requirements.txt");
        // A browser's HTTP cache (bb-net's, in memory) between the pages and the server, so
        // requests' cache modes (Fetch §4.5) and the server's caching headers apply.
        let cache = Some(std::sync::Arc::new(bb_net::cache::HttpCache::in_memory(256 << 20)));
        let client =
            bb_net::Client::new(bb_net::ClientConfig { no_proxy_env: true, cache, ..Default::default() });
        assert!(TRANSPORT.set(Transport { port, client }).is_ok(), "WPT server already started");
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
    let response = server.client.fetch(outgoing).map_err(|error| error.to_string())?;
    Ok(HttpResponse {
        url: req.url,
        status: response.status,
        status_text: response.status_text,
        headers: response.headers.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect(),
        body: response.body,
        body_error: (!response.complete).then(|| "the response body ended early".to_string()),
    })
}
