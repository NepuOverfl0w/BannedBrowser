//! Content Security Policy over real sockets: what a page's policies refuse isn't requested or
//! used, with scripts on and off, and its window reports each violation once.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;

/// What is at a path: its type, headers and body.
type Resource = (&'static str, &'static str, String);

/// Requests: the path, and the body of a POST.
type Requests = Arc<Mutex<Vec<(String, String)>>>;

struct Server {
    origin: String,
    requests: Requests,
}

impl Server {
    /// Serve what `at` says; `/to?URL` redirects to URL.
    fn new(at: impl Fn(&str) -> Option<Resource> + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Requests::default();
        let (log, at) = (requests.clone(), Arc::new(at));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let (log, at) = (log.clone(), at.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    if reader.read_line(&mut request).is_err() {
                        return;
                    }
                    let mut line = String::new();
                    let mut length = 0;
                    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap();
                        }
                        line.clear();
                    }
                    let mut body = vec![0; length];
                    let _ = reader.read_exact(&mut body);
                    let path = request.split(' ').nth(1).unwrap_or("/").to_string();
                    log.lock().unwrap().push((path.clone(), String::from_utf8_lossy(&body).into_owned()));
                    let (status, ty, headers, body) = match (path.strip_prefix("/to?"), at(&path)) {
                        (Some(to), _) => {
                            ("302 Found", "text/plain", format!("Location: {to}\r\n"), String::new())
                        }
                        (_, Some((ty, headers, body))) => ("200 OK", ty, headers.to_string(), body),
                        _ => ("404 Not Found", "text/plain", String::new(), String::new()),
                    };
                    let length = body.len();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: {ty}\r\n{headers}Content-Length: {length}\r\n\
                         Connection: close\r\n\r\n{body}"
                    );
                });
            }
        });
        Server { origin, requests }
    }

    fn got(&self, path: &str) -> bool {
        self.requests.lock().unwrap().iter().any(|(p, _)| p == path)
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("{}{path}", self.origin)).unwrap()
    }
}

/// `#name{color:#010203}` at /name.css, an image at /*.svg, and a page elsewhere.
fn common(path: &str) -> Option<Resource> {
    if let Some(name) = path.strip_suffix(".css") {
        return Some(("text/css", "", format!("#{}{{color:#010203}}", &name[1..])));
    }
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'/>";
    path.ends_with(".svg").then(|| ("image/svg+xml", "", svg.to_string()))
}

fn client() -> Client {
    Client::new(ClientConfig { no_proxy_env: true, ..Default::default() })
}

fn config(scripting: bool) -> PageConfig {
    PageConfig { viewport: (800.0, 600.0), scripting, ..Default::default() }
}

fn applies(page: &Page, id: &str) -> bool {
    let color = page.styles.get(page.doc.get_element_by_id(id).unwrap()).unwrap().color;
    color == bb_css::Rgba { r: 1, g: 2, b: 3, a: 255 }
}

/// The titles of the pages in `page`'s frames.
fn titles(page: &Page) -> Vec<String> {
    page.frames.iter().map(|f| f.page.title.clone()).collect()
}

#[test]
fn what_a_policy_refuses_is_not_loaded_and_is_reported_once() {
    for scripting in [true, false] {
        let other = Server::new(common);
        let far = other.origin.clone();
        let html = format!(
            "<!doctype html><title>t</title><base href='{far}/elsewhere/'>\
             <link rel=icon href='{far}/icon.svg'>\
             <link rel=stylesheet href=/own.css><link rel=stylesheet href={far}/far.css>\
             <link rel=stylesheet nonce=n href={far}/trusted.css>\
             <link rel=stylesheet href='/to?{far}/moved.css'>\
             <style>#bare{{color:#010203}}</style>\
             <style nonce=n>@import url({far}/imported.css);@import url('/to?{far}/led.css');\
             @import url(/taken.css);#styled{{color:#010203}}\
             #styled{{background:url({far}/back.svg)}}#own{{background:url(/ground.svg)}}</style>\
             <p id=own>x<p id=far>x<p id=trusted>x<p id=moved>x<p id=bare>x<p id=imported>x<p id=led>x\
             <p id=taken>x<p id=styled>x<p id=attribute style='color:#010203'>x\
             <img src={far}/far.svg><img src=/own.svg><img src='/to?{far}/moved.svg'>"
        );
        let server = Server::new(move |path| match path {
            "/page" => Some((
                "text/html",
                "Content-Security-Policy: style-src 'self' 'nonce-n'; img-src 'self'; base-uri 'none'; \
                 report-uri /reports\r\n",
                html.clone(),
            )),
            _ => common(path),
        });
        let mut page = Page::load(&client(), &server.url("/page"), config(scripting));
        for (id, used) in [
            ("own", true),
            ("far", false),
            ("trusted", true),
            ("moved", false),
            ("bare", false),
            ("imported", false),
            ("led", false),
            ("taken", true),
            ("styled", true),
            ("attribute", false),
        ] {
            assert_eq!(applies(&page, id), used, "{id} (scripting: {scripting})");
        }
        assert_eq!(page.base_url.href(), server.url("/page").href(), "scripting: {scripting}");
        assert_eq!(page.favicon_url, None, "scripting: {scripting}");
        let moved = format!("<link rel=icon href='/to?{far}/icon.svg'>");
        let meta = "<meta http-equiv=Content-Security-Policy content=\"img-src 'self'\">";
        for (html, allowed) in [(format!("{meta}{moved}"), false), (moved, true)] {
            let page = Page::from_html(&client(), &html, &server.url("/"), config(scripting), 200, false);
            let request = page.favicon_request().unwrap();
            // (Asked before the redirect is followed, so nothing comes to the other server.)
            let to = other.url("/icon.svg");
            assert_eq!(request.redirects_to.is_none_or(|f| f(&to)), allowed, "scripting: {scripting}");
        }
        for path in ["/own.svg", "/ground.svg"] {
            assert!(server.got(path), "{path} (scripting: {scripting})");
        }
        // The page's own time: its images, and the reports.
        let end = Instant::now() + Duration::from_secs(5);
        let reports = || {
            let requests = server.requests.lock().unwrap();
            let posts = requests.iter().filter(|(p, _)| p == "/reports");
            let mut reports: Vec<String> = posts.map(|(_, body)| body.replace(&far, "FAR")).collect();
            reports.sort();
            reports
        };
        let expected = if scripting { 11 } else { 0 };
        while Instant::now() < end && reports().len() < expected {
            page.run_scripts();
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..20 {
            page.run_scripts();
            std::thread::sleep(Duration::from_millis(5));
        }
        // (Sheets are collected again when scripts have run.)
        let mut asked: Vec<String> = other.requests.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
        asked.dedup();
        assert_eq!(asked, ["/trusted.css"], "scripting: {scripting}");
        let reports = reports();
        assert_eq!(reports.len(), expected, "{reports:#?}");
        if scripting {
            for (directive, blocked) in [
                ("img-src", "FAR/icon.svg"),
                ("img-src", "FAR/back.svg"),
                ("img-src", "FAR/far.svg"),
                ("style-src-elem", "FAR/far.css"),
                ("style-src-elem", "FAR/imported.css"),
                ("style-src-elem", "inline"),
                ("style-src-attr", "inline"),
                ("base-uri", "FAR/elsewhere/"),
            ] {
                let count = reports.iter().filter(|r| {
                    r.contains(&format!("\"blocked-uri\":\"{blocked}\""))
                        && r.contains(&format!("\"effective-directive\":\"{directive}\""))
                });
                assert_eq!(count.count(), 1, "{directive} {blocked} in {reports:#?}");
            }
        }
    }
}

#[test]
fn a_meta_policy_holds_what_comes_after_it() {
    for scripting in [true, false] {
        let other = Server::new(common);
        let far = other.origin.clone();
        let html = format!(
            "<!doctype html><style>#before{{color:#010203}}</style>\
             <meta http-equiv=Content-Security-Policy content=\"style-src 'self'; img-src 'none'\">\
             <style>#after{{color:#010203}}</style><link rel=stylesheet href={far}/far.css>\
             <body><p id=before>x<p id=after>x<p id=far>x<img src={far}/a.svg>\
             <meta http-equiv=Content-Security-Policy content=\"style-src 'none'\"><p id=own>x\
             <link rel=stylesheet href=/own.css>"
        );
        let server = Server::new(common);
        let page = Page::from_html(&client(), &html, &server.url("/"), config(scripting), 200, false);
        let used: Vec<&str> =
            ["before", "after", "far", "own"].into_iter().filter(|id| applies(&page, id)).collect();
        assert_eq!(used, ["before", "own"], "scripting: {scripting}");
        assert!(other.requests.lock().unwrap().is_empty(), "scripting: {scripting}");
    }
}

#[test]
fn a_policy_and_a_response_decide_about_frames() {
    let page = |title: &str| format!("<!doctype html><title>{title}</title><p>x");
    let at = move |path: &str| {
        let (title, headers) = match path {
            "/plain" => ("plain", ""),
            "/denies" => ("denies", "X-Frame-Options: DENY\r\n"),
            "/sameorigin" => ("sameorigin", "X-Frame-Options: SAMEORIGIN\r\n"),
            "/none" => ("none", "Content-Security-Policy: frame-ancestors 'none'\r\n"),
            // (The policy decides, and not X-Frame-Options.)
            "/own" => ("own", "Content-Security-Policy: frame-ancestors 'self'\r\nX-Frame-Options: DENY\r\n"),
            "/watched" => ("watched", "Content-Security-Policy-Report-Only: frame-ancestors 'none'\r\n"),
            _ => return None,
        };
        Some(("text/html", headers, page(title)))
    };
    for scripting in [true, false] {
        let other = Server::new(at);
        let far = other.origin.clone();
        let html = format!(
            "<!doctype html><iframe src=/plain></iframe><iframe src=/denies></iframe>\
             <iframe src=/sameorigin></iframe><iframe src=/none></iframe><iframe src=/own></iframe>\
             <iframe src=/watched></iframe><iframe src={far}/plain></iframe>\
             <iframe src='/to?{far}/plain'></iframe>\
             <iframe srcdoc=\"<title>inner</title><img src={far}/a.svg><iframe src={far}/own></iframe>\"></iframe>"
        );
        let server = Server::new(move |path| match path {
            "/page" => Some((
                "text/html",
                "Content-Security-Policy: frame-src 'self'; img-src 'none'\r\n",
                html.clone(),
            )),
            _ => at(path),
        });
        let mut p = Page::load(&client(), &server.url("/page"), config(scripting));
        for _ in 0..20 {
            p.run_scripts();
            std::thread::sleep(Duration::from_millis(5));
        }
        let shown: Vec<String> = titles(&p)
            .into_iter()
            .filter(|t| ["plain", "denies", "sameorigin", "none", "own", "watched", "inner"].contains(&&**t))
            .collect();
        assert_eq!(shown, ["plain", "sameorigin", "own", "watched", "inner"], "scripting: {scripting}");
        assert!(other.requests.lock().unwrap().is_empty(), "scripting: {scripting}");
        // The user can't get past it either.
        assert!(p.navigate_frame(&client(), &[0], &other.url("/plain")));
        assert_ne!(titles(&p)[0], "plain", "scripting: {scripting}");
        assert!(other.requests.lock().unwrap().is_empty(), "scripting: {scripting}");
        assert!(p.navigate_frame(&client(), &[0], &server.url("/none")));
        assert_ne!(titles(&p)[0], "none", "scripting: {scripting}");
        assert!(p.navigate_frame(&client(), &[0], &server.url("/own")));
        assert_eq!(titles(&p)[0], "own", "scripting: {scripting}");
    }
}

#[test]
fn every_document_around_a_frame_counts() {
    for scripting in [true, false] {
        let deep = Server::new(|path| {
            let own = "Content-Security-Policy: frame-ancestors 'self'\r\n";
            (path == "/deep").then(|| ("text/html", own, "<title>deep</title>".to_string()))
        });
        let inner = format!("<title>middle</title><iframe src={}></iframe>", deep.url("/deep").href());
        let middle = Server::new(move |path| (path == "/m").then(|| ("text/html", "", inner.clone())));
        // The document of `deep` between two others.
        let html = format!("<iframe src={}></iframe>", middle.url("/m").href());
        let page = Page::from_html(&client(), &html, &deep.url("/"), config(scripting), 200, false);
        assert_eq!(titles(&page), ["middle"], "scripting: {scripting}");
        assert_ne!(titles(&page.frames[0].page), ["deep"], "scripting: {scripting}");
        assert!(deep.got("/deep"));
    }
}
