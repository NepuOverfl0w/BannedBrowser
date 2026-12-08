//! Fetch Metadata request headers (Fetch Metadata §2) on script and element requests, and
//! the document's referrer policy as the default for its requests (Fetch §4.1 step 8).
use std::cell::RefCell;
use std::rc::Rc;

use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

#[derive(Default)]
struct Network(RefCell<Vec<HttpRequest>>);
impl Embedder for Network {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    /// Same site when the last two host labels match (a stand-in for the Public Suffix List).
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        let site = |u: &Url| {
            let host = u.hostname();
            let labels: Vec<&str> = host.rsplit('.').take(2).collect();
            (u.scheme().to_string(), labels.join("."))
        };
        site(a) == site(b)
    }
    /// `/bounce` redirects to another site, which redirects back; everything else is a 200.
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let location = match request.url.href().as_str() {
            "https://example.test/bounce" => Some("https://other.test/back"),
            "https://other.test/back" => Some("https://example.test/final"),
            _ => None,
        };
        let response = HttpResponse {
            url: request.url.clone(),
            status: if location.is_some() { 302 } else { 200 },
            status_text: "OK".into(),
            headers: location.map(|l| vec![("location".into(), l.into())]).unwrap_or_default(),
            body: vec![],
            body_error: None,
            timing: None,
        };
        self.0.borrow_mut().push(request);
        Ok(response)
    }
}

fn header<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// (URL, Sec-Fetch-Site, Sec-Fetch-Mode, Sec-Fetch-Dest) of every request sent.
fn sent(network: &Network) -> Vec<String> {
    network
        .0
        .borrow()
        .iter()
        .map(|r| {
            let h = |n| header(r, n).unwrap_or("-");
            format!(
                "{} {} {} {}",
                r.url.href(),
                h("sec-fetch-site"),
                h("sec-fetch-mode"),
                h("sec-fetch-dest")
            )
        })
        .collect()
}

#[test]
fn requests_carry_site_mode_and_destination() {
    let network = Rc::new(Network::default());
    let mut window = Window::new(Url::parse("https://example.test/page").unwrap(), network.clone());
    window.load_html("<!doctype html><body>");
    window
        .vm
        .run_script(
            "fetch('/same');\
             fetch('https://www.example.test/sub');\
             fetch('https://other.test/x', {mode: 'no-cors', headers: {'Sec-Fetch-Site': 'same-origin'}});\
             fetch('http://insecure.test/x', {mode: 'no-cors'});\
             fetch('/bounce', {mode: 'no-cors'});\
             var x = new XMLHttpRequest(); x.open('GET', '/xhr'); x.send();\
             new Image().src = '/i.png';",
        )
        .unwrap();
    for _ in 0..4 {
        window.vm.run_jobs();
        window.run_tasks();
    }
    let mut got = sent(&network);
    got.sort();
    assert_eq!(
        got,
        [
            "http://insecure.test/x - - -",
            "https://example.test/bounce same-origin no-cors empty",
            // The URL list went through another site, so the request stays cross-site.
            "https://example.test/final cross-site no-cors empty",
            "https://example.test/i.png same-origin no-cors image",
            "https://example.test/same same-origin cors empty",
            "https://example.test/xhr same-origin cors empty",
            "https://other.test/back cross-site no-cors empty",
            "https://other.test/x cross-site no-cors empty",
            "https://www.example.test/sub same-site cors empty",
        ]
    );
}

#[test]
fn the_document_referrer_policy_is_the_default_for_its_requests() {
    let network = Rc::new(Network::default());
    let mut window = Window::new(Url::parse("https://example.test/page").unwrap(), network.clone());
    window.load_html("<!doctype html><meta name=referrer content=never><body>");
    window.vm.run_script("fetch('/a'); fetch('/b', {referrerPolicy: 'unsafe-url'});").unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    let requests = network.0.borrow();
    let policies: Vec<&str> = requests.iter().map(|r| r.referrer_policy.as_str()).collect();
    // `never` is a legacy keyword for no-referrer (HTML §4.2.5.3).
    assert_eq!(policies, ["no-referrer", "unsafe-url"]);
}
