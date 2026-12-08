//! HTML frame navigation, document decoding and load-event regressions.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

struct Fixtures;

impl Embedder for Fixtures {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
    fn fetch_sync(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let mut body = b"<!doctype html><p>".to_vec();
        body.extend([0x82, 0xa0]);
        body.extend(b"</p>");
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/html".into())],
            body,
            body_error: None,
            timing: None,
        })
    }
    fn decode_html(
        &self,
        bytes: &[u8],
        _: &str,
        parent_encoding: Option<&'static encoding_rs::Encoding>,
    ) -> (String, &'static encoding_rs::Encoding) {
        bb_net::encoding::decode_html_with_parent(bytes, None, parent_encoding)
    }
}

#[test]
fn sibling_frame_navigations_deliver_each_load_event() {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Fixtures));
    window.load_html("<!doctype html><body></body>");
    window
        .vm
        .run_script(
            r#"
        var loaded=0, navigated=0;
        for(var i=0;i<170;i++) {
            var frame=document.createElement('iframe');
            frame.src='/frame';
            frame.onload=function() { loaded++; if(this.contentDocument.body)navigated++; };
            document.body.appendChild(frame);
        }
    "#,
        )
        .unwrap();
    window.settle_frames();
    assert!(matches!(window.vm.run_script("loaded===170 && navigated===170"), Ok(Value::Bool(true))));
    assert_eq!(window.host.frames.borrow().children.len(), 170);
}

#[test]
fn same_origin_frames_inherit_parent_encoding_but_other_origins_do_not() {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Fixtures));
    window.host.docs.borrow_mut()[0].encoding = encoding_rs::SHIFT_JIS;
    window.load_html(
        "<!doctype html><iframe src='/same'></iframe><iframe src='https://other.test/cross'></iframe>",
    );
    window.settle_frames();
    let children = bb_webapi::frames::children(&window.host);
    assert_eq!(children.len(), 2);
    let docs = children[0].1.docs.borrow();
    let same = &docs[children[0].1.main() as usize];
    assert_eq!(same.encoding, encoding_rs::SHIFT_JIS);
    assert_eq!(same.text_content(same.body().unwrap()), "あ");
    let other = &docs[children[1].1.main() as usize];
    assert_eq!(other.encoding, encoding_rs::WINDOWS_1252);
}
