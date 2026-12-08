//! Exercise the fixture bridge itself so upstream configuration errors fail
//! immediately, rather than timing out across thousands of WPT files.
#[path = "support/wpt_server.rs"]
mod wpt_server;

use std::path::Path;

use bb_url::Url;
use bb_webapi::net::HttpRequest;

#[test]
fn pinned_server_serves_substitutions_python_pipes_and_errors() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/wpt");
    let _server = wpt_server::Server::start(&root);
    let get = |path: &str| {
        wpt_server::fetch(HttpRequest {
            method: "GET".into(),
            url: Url::parse(&format!("https://web-platform.test{path}")).unwrap(),
            headers: vec![],
            body: None,
            credentials: bb_webapi::net::Credentials::Omit,
            allowed_origin: None,
            redirect: bb_webapi::net::RedirectMode::Follow,
            cache: bb_webapi::net::CacheMode::Default,
            referrer: None,
            referrer_policy: String::new(),
            keepalive: false,
            site_for_cookies: None,
        })
        .unwrap()
    };
    let response = get("/common/get-host-info.sub.js");
    assert_eq!(response.status, 200);
    let script = String::from_utf8(response.body).unwrap();
    assert!(script.contains("var HTTP_PORT = '8000'"));
    assert!(script.contains("var HTTPS_PORT = '8443'"));
    assert!(script.contains("var HTTPS_PUBLIC_PORT = '8443'"));
    for (secure, port) in [(false, 8000), (true, 8443)] {
        let origin = Url::parse(wpt_server::origin(secure)).unwrap();
        assert_eq!(origin.port(), Some(port));
        assert!(script.contains(&format!("var {}_PORT = '{port}'", if secure { "HTTPS" } else { "HTTP" })));
        assert_eq!(origin.origin().serialize(), wpt_server::origin(secure));
    }
    assert!(script.contains("var ORIGINAL_HOST = 'web-platform.test'"));
    assert!(script.contains("var OTHER_HOST = 'www2.web-platform.test'"));
    assert!(script.contains("'www2.not-web-platform.test'"));
    assert!(!script.contains("{{"));

    let response = get("/common/blank.html?pipe=status(201)|header(X-Fixture,actual)");
    assert_eq!(response.status, 201);
    assert!(response
        .headers
        .iter()
        .any(|(key, value)| key.eq_ignore_ascii_case("X-Fixture") && value == "actual"));

    let response = get("/common/redirect.py?location=/common/blank.html");
    assert_eq!(response.status, 302);
    assert!(response
        .headers
        .iter()
        .any(|(key, value)| key.eq_ignore_ascii_case("location") && value == "/common/blank.html"));
    assert_eq!(get("/common/missing-bb-fixture").status, 404);
    // Default logical ports must remain visible to upstream location[port]
    // substitutions, although the browser URL serializer omits them.
    for (scheme, port) in
        [("http", 80), ("https", 443), ("http", 8000), ("https", 8443), ("http", 8001), ("https", 8444)]
    {
        for path in [
            "/FileAPI/url/multi-global-origin-serialization.sub.html",
            "/FileAPI/url/unicode-origin.sub.html",
        ] {
            let response = wpt_server::fetch(HttpRequest {
                method: "GET".into(),
                url: Url::parse(&format!("{scheme}://web-platform.test:{port}{path}")).unwrap(),
                headers: vec![],
                body: None,
                credentials: bb_webapi::net::Credentials::Omit,
                allowed_origin: None,
                redirect: bb_webapi::net::RedirectMode::Follow,
                cache: bb_webapi::net::CacheMode::Default,
                referrer: None,
                referrer_policy: String::new(),
                keepalive: false,
                site_for_cookies: None,
            })
            .unwrap();
            assert_eq!(response.status, 200, "{scheme} {path}: {}", String::from_utf8_lossy(&response.body));
            let document = String::from_utf8(response.body).unwrap();
            assert!(!document.contains("{{"));
            assert!(document.contains(&format!(":{port}/FileAPI/")), "{document}");
        }
    }
    // A template error must yield an actual 500 response, not a silent timeout.
    assert_eq!(get("/common/blank.html?pipe=unknownpipe").status, 500);
}
