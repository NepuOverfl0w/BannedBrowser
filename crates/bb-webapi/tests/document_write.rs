//! `document.write` puts its text at the insertion point (HTML §8.4.3): the parser stops
//! there after each call, whatever the text ends with.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

/// The body's markup after parsing `html`, without its scripts.
fn body(html: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    w.load_html(&format!("<!doctype html><body>{html}"));
    let r = w.vm.run_script(
        "document.querySelectorAll('script').forEach(function(s) { s.remove(); }); document.body.innerHTML",
    );
    match r {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => panic!("{html}: {v:?}"),
        Err(e) => panic!("{html}: {}", w.vm.describe(&e)),
    }
}

#[test]
fn writes_stay_before_the_input_after_the_script() {
    for (script, want) in [
        ("document.write('text '); document.write('<b>x</b>');", "text <b>x</b><i></i>"),
        ("document.write('  '); document.write('<b></b>');", "  <b></b><i></i>"),
        ("document.write('a'); document.write('b'); document.write('');", "ab<i></i>"),
        // A tag, an attribute, a character reference and a comment split between writes.
        ("document.write('<b cla'); document.write('ss=x>y</b>');", "<b class=\"x\">y</b><i></i>"),
        ("document.write('&am'); document.write('p;z');", "&amp;z<i></i>"),
        ("document.write('<!'); document.write('--c--'); document.write('>');", "<!--c--><i></i>"),
        // What a write made is in the document when it returns.
        (
            "document.write('t<b id=q>'); document.write(document.getElementById('q') ? 'yes' : 'no');\
             document.write('</b>');",
            "t<b id=\"q\">yes</b><i></i>",
        ),
        // A script written by a script writes at its own place.
        (
            "document.write('1<script>document.write(\"2 \"); document.write(\"3\");<\\/script>4 ');\
             document.write('5');",
            "12 34 5<i></i>",
        ),
    ] {
        assert_eq!(body(&format!("<script>{script}</script><i></i>")), want, "{script}");
    }
}
