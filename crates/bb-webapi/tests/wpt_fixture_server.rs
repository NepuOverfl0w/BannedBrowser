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
        })
        .unwrap()
    };
    let response = get("/common/get-host-info.sub.js");
    assert_eq!(response.status, 200);
    let script = String::from_utf8(response.body).unwrap();
    assert!(script.contains("var HTTPS_PUBLIC_PORT = '443'"));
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
    // A template error must yield an actual 500 response, not a silent timeout.
    assert_eq!(get("/common/blank.html?pipe=unknownpipe").status, 500);
}
