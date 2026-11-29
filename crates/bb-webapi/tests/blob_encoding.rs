//! Blob.text() uses UTF-8; FileReader keeps its independent encoding rules.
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

fn check(setup: &str, assertion: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.vm.run_script(setup).unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    let result = window.vm.run_script(assertion);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn blob_text_rejects_utf16_sniffing_and_ignores_charset() {
    check(
        r#"
        var texts=[];
        for(var bytes of [[255,254,97,0],[254,255,0,97]]){
          new Blob([new Uint8Array(bytes)],{type:'text/plain;charset=utf-16le'})
            .text().then(function(value){texts.push(value)});
        }
    "#,
        r#"texts.length===2 && texts[0]==='\ufffd\ufffda\0' && texts[1]==='\ufffd\ufffd\0a'"#,
    );
}

#[test]
fn blob_text_strips_only_one_leading_utf8_bom() {
    check(
        r#"
        var text;
        new Blob([new Uint8Array([239,187,191,239,187,191,97,239,187,191])])
          .text().then(function(value){text=value});
    "#,
        r#"text==='\ufeffa\ufeff'"#,
    );
}

#[test]
fn file_reader_text_still_honors_boms_and_legacy_labels() {
    check(
        r#"
        var bom=new FileReader(), legacy=new FileReader();
        bom.readAsText(new Blob([new Uint8Array([255,254,97,0])]),'windows-1252');
        legacy.readAsText(new Blob([new Uint8Array([128])]),'windows-1252');
    "#,
        r#"bom.result==='a' && legacy.result==='\u20ac'"#,
    );
}
