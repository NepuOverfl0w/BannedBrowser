//! Processing instructions from script and from parsers: createProcessingInstruction()'s
//! target is an XML Name (DOM §4.5), and an XML document with no document element keeps
//! the PIs before the parse error.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Page;

impl Embedder for Page {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
}

fn eval(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body>");
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn targets_must_be_xml_names() {
    let out = eval(
        "var r = [];\
         for (var t of [':', 'xml:fail', 'a.b-c', 'A\\u00aa', 'A\\u00d7', '\\ud800', '\\ufffe', '1a', '']) {\
           try { r.push(document.createProcessingInstruction(t, 'x').target); } catch (e) { r.push(e.name); }\
         }\
         r.join()",
    );
    assert_eq!(
        out,
        ":,xml:fail,a.b-c,InvalidCharacterError,InvalidCharacterError,InvalidCharacterError,\
         InvalidCharacterError,InvalidCharacterError,InvalidCharacterError"
    );
}

#[test]
fn an_xml_document_without_a_root_keeps_its_prolog() {
    let out = eval(
        "var d = new DOMParser().parseFromString('<?t a=\"b\"?>', 'application/xml');\
         [d.firstChild.nodeType, d.firstChild.getAttribute('a'), d.documentElement.localName,\
          d.childNodes.length].join()",
    );
    assert_eq!(out, "7,b,parsererror,2");
}
