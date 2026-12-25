//! Style sheet links' integrity and crossorigin attributes, over real sockets: a sheet that was
//! changed on its way, or that another origin doesn't share, doesn't apply.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;

/// Serve `#name{color:#010203}` at /name.css (with Access-Control-Allow-Origin, except for
/// "unshared"), a script at /script.js and `page` at /page (with `headers`, as sheets
/// in /signed/ have); the bodies of POSTs
/// go to `posts`. Returns the origin.
fn serve(page: &'static str, headers: &'static str, posts: Option<Sender<String>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let posts = posts.clone();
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
                if let Some(posts) = posts.filter(|_| request.starts_with("POST ")) {
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let path = request.split(' ').nth(1).unwrap_or("/");
                    let _ = posts.send(format!("{path} {}", String::from_utf8(body).unwrap()));
                }
                let path = request.split(' ').nth(1).unwrap_or("/");
                let name = path.rsplit('/').next().and_then(|f| f.split('.').next()).unwrap_or("");
                let (ty, body) = if path == "/script.js" {
                    ("text/javascript", SCRIPT.to_string())
                } else if path == "/page" {
                    ("text/html", page.to_string())
                } else {
                    ("text/css", format!("#{name}{{color:#010203}}"))
                };
                let extra = if path == "/page" || path.starts_with("/signed/") { headers } else { "" };
                let cors = if name == "unshared" { "" } else { "Access-Control-Allow-Origin: *\r\n" };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\n{extra}{cors}Content-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    origin
}

const SCRIPT: &str = r#"document.getElementById("ran").textContent+="1""#;

/// Links: (element id and sheet name, which server, attributes, whether it applies). The
/// digests were computed with Python's hashlib over the bytes served.
#[rustfmt::skip]
const LINKS: &[(&str, &str, &str, bool)] = &[
    ("good", "OWN", r#"integrity="sha256-F3zS2XlmYgU4GLyqtyFIl27wFxzWfZVB/hP+ZA45wNI=""#, true),
    ("changed", "OWN", r#"integrity="sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=""#, false),
    ("unknown", "OWN", r#"integrity="sha1-abc sha256-...""#, true),
    ("plain", "CDN", r#""#, true),
    ("nocors", "CDN", r#"integrity="sha256-fOcoN8qbYq0gxep92Q2KJ3SONOyCOKKqijdVpcf8nLo=""#, false),
    ("shared", "CDN", r#"crossorigin integrity="sha256-ReNGhT5BlNPp+B3D6yAsxQqRVhjt+wpjeMqBcU+A6qI=""#, true),
    ("sharedbad", "CDN", r#"crossorigin integrity="sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=""#, false),
    ("unshared", "CDN", r#"crossorigin integrity="sha256-DtLz6DoTvq4aaR+6TKdU0bPtlNWRsHqWHRI4XQN1jQw=""#, false),
    ("off", "OWN", r#"disabled"#, false),
    ("alternate", "OWN", r#"rel="alternate stylesheet" title=t"#, false),
    ("enabled", "OWN", r#"rel="alternate stylesheet" title=t disabled"#, true),
];

#[test]
fn changed_and_unshared_style_sheets_do_not_apply() {
    let (own, cdn) = (serve("", "", None), serve("", "", None));
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let mut html = String::from("<!doctype html><p id=ran></p>");
    for (id, server, attrs, _) in LINKS {
        let origin = if *server == "OWN" { &own } else { &cdn };
        let rel = if attrs.contains("rel=") { "" } else { "rel=stylesheet" };
        html += &format!("<link id=l-{id} {rel} href='{origin}/{id}.css' {attrs}><p id={id}>x</p>");
    }
    html += r#"
        <script src=/script.js integrity="sha256-epo/EDkOg+1vZC5vQ2Jogi75VZq+gOhQxVc8G1+k+d4="></script>
        <script src=/script.js integrity="sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="></script>
        <script>document.getElementById("l-enabled").disabled = false;</script>"#;
    let url = Url::parse(&format!("{own}/page")).unwrap();
    let config = PageConfig { viewport: (800.0, 600.0), ..Default::default() };
    let page = Page::from_html(&client, &html, &url, config, 200, false);
    let by_id = |id: &str| page.doc.get_element_by_id(id).unwrap();
    for (id, _, attrs, applies) in LINKS {
        let color = page.styles.get(by_id(id)).unwrap().color;
        assert_eq!(color == bb_css::Rgba { r: 1, g: 2, b: 3, a: 255 }, *applies, "{id}: {attrs}");
    }
    assert_eq!(page.doc.text_content(by_id("ran")), "1", "only the script that matches its digest ran");
}

#[test]
fn an_integrity_policy_blocks_the_pages_sheets_and_reports_them() {
    let (tx, posts) = channel();
    let origin = serve(
        "<!doctype html><link rel=stylesheet href=/bare.css><p id=bare>x</p>\
         <link rel=stylesheet href=/checked.css crossorigin integrity='sha256-5fKvXmcnVHVL895ZfAHdYkf7C0OTXsoR8ypdN5SNJEA='><p id=checked>x</p>\
         <style>@import url(/imported.css);</style><p id=imported>x</p>",
        "Integrity-Policy: blocked-destinations=(style), endpoints=(main)\r\n\
         Reporting-Endpoints: main=\"/reports\"\r\n",
        Some(tx),
    );
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let url = Url::parse(&format!("{origin}/page")).unwrap();
    for scripting in [true, false] {
        let config = PageConfig { viewport: (800.0, 600.0), scripting, ..Default::default() };
        let mut page = Page::load(&client, &url, config);
        let color =
            |page: &Page, id: &str| page.styles.get(page.doc.get_element_by_id(id).unwrap()).unwrap().color;
        let set = bb_css::Rgba { r: 1, g: 2, b: 3, a: 255 };
        assert_ne!(color(&page, "bare"), set, "no integrity (scripting: {scripting})");
        assert_eq!(color(&page, "checked"), set, "integrity (scripting: {scripting})");
        assert_ne!(color(&page, "imported"), set, "an @import can't have integrity");
        if !scripting {
            continue;
        }
        // The report comes in the page's own time.
        let mut report = None;
        for _ in 0..500 {
            page.run_scripts();
            if let Ok(r) = posts.recv_timeout(Duration::from_millis(10)) {
                report = Some(r);
                break;
            }
        }
        let report = report.expect("a report was sent");
        assert!(report.starts_with("/reports [{\"age\":"), "{report}");
        for part in [
            "\"type\":\"integrity-violation\"".to_string(),
            format!("\"url\":\"{url}\"", url = url.href()),
            format!("\"blockedURL\":\"{origin}/bare.css\""),
            "\"destination\":\"style\"".to_string(),
            "\"reportOnly\":false".to_string(),
        ] {
            assert!(report.contains(&part), "{part} in {report}");
        }
        assert!(!report.contains("checked.css"), "{report}");
    }
}

#[test]
fn a_sheet_that_is_not_what_its_digest_says_is_not_used() {
    // (The digest of "#good{color:#010203}".)
    let headers = "Unencoded-Digest: sha-256=:F3zS2XlmYgU4GLyqtyFIl27wFxzWfZVB/hP+ZA45wNI=:\r\n";
    let page = "<!doctype html><link rel=stylesheet href=/signed/good.css><p id=good>x</p>\
                <link rel=stylesheet href=/signed/bad.css><p id=bad>x</p>";
    let origin = serve(page, headers, None);
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    for scripting in [true, false] {
        let config = PageConfig { viewport: (800.0, 600.0), scripting, ..Default::default() };
        let url = Url::parse(&format!("{origin}/")).unwrap();
        let page = Page::from_html(&client, page, &url, config, 200, false);
        let color = |id: &str| page.styles.get(page.doc.get_element_by_id(id).unwrap()).unwrap().color;
        let set = bb_css::Rgba { r: 1, g: 2, b: 3, a: 255 };
        assert_eq!(color("good"), set, "scripting: {scripting}");
        assert_ne!(color("bad"), set, "scripting: {scripting}");
    }
}
