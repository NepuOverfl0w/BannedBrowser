//! Fetch §4.1 "should response to request be blocked due to its MIME type?": a script-inserted
//! script whose response is audio, image, video or text/csv fails to load.
use std::rc::Rc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

/// Serves `self.ran = (self.ran || '') + '<mime>;'` with the MIME type named by the query.
struct Host;
impl Embedder for Host {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no parser-inserted scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        let mime = request.url.query().unwrap_or("").replace("%2F", "/");
        Ok(HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), mime.clone())],
            body: format!("self.ran = (self.ran || '') + '{mime};';").into_bytes(),
            body_error: None,
            timing: None,
        })
    }
}

#[test]
fn scripts_with_media_or_csv_types_are_network_errors() {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Host));
    w.load_html("<!doctype html><body>");
    w.vm.run_script(
        "var events = []; var left = 6;\
         for (var mime of ['image/png', 'audio/ogg; codecs=x', 'VIDEO/mp4', 'text/csv', 'text/plain', 'text/html']) {\
           var s = document.createElement('script');\
           s.onload = (m => () => { events.push('load ' + m); left--; })(mime);\
           s.onerror = (m => () => { events.push('error ' + m); left--; })(mime);\
           s.src = 's.js?' + mime;\
           document.body.appendChild(s);\
         }",
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        w.vm.run_jobs();
        w.run_tasks();
        if matches!(w.vm.run_script("left === 0"), Ok(Value::Bool(true))) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out");
    }
    let got = match w.vm.run_script("events.sort().join('|') + ' ran ' + self.ran") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        got,
        "error VIDEO/mp4|error audio/ogg; codecs=x|error image/png|error text/csv|load text/html|load text/plain \
         ran text/plain;text/html;"
    );
}
