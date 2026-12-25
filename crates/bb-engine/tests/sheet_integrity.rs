//! Style sheet links' integrity and crossorigin attributes, over real sockets: a sheet that was
//! changed on its way, or that another origin doesn't share, doesn't apply.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;

/// Serve `#name{color:#010203}` at /name.css (with Access-Control-Allow-Origin, except for
/// "unshared") and a script at /script.js. Returns the origin.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                if reader.read_line(&mut request).is_err() {
                    return;
                }
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let path = request.split(' ').nth(1).unwrap_or("/");
                let name = path.trim_start_matches('/').split('.').next().unwrap_or("");
                let (ty, body) = if path == "/script.js" {
                    ("text/javascript", SCRIPT.to_string())
                } else {
                    ("text/css", format!("#{name}{{color:#010203}}"))
                };
                let cors = if name == "unshared" { "" } else { "Access-Control-Allow-Origin: *\r\n" };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\n{cors}Content-Length: {}\r\n\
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
    let (own, cdn) = (serve(), serve());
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
