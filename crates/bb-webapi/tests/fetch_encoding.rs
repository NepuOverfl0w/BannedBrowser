//! Fetch Body decoding is UTF-8 regardless of a MIME charset or UTF-16 BOM.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_sync(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        Ok(HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "application/json; charset=utf-16le".into())],
            body: vec![0xff, 0xfe, b'{', 0, b'}', 0],
            body_error: None,
            timing: None,
        })
    }
}

fn check(setup: &str, assertion: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.vm.run_script(setup).unwrap();
    window.vm.run_jobs();
    window.run_tasks();
    let result = window.vm.run_script(assertion);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn utf16_boms_do_not_change_fetch_text_or_json_decoding() {
    check(r#"
        var texts=[], failures=0;
        for(var bytes of [new Uint8Array([255,254,123,0,125,0]),new Uint8Array([254,255,0,123,0,125])]){
          new Response(bytes).text().then(function(value){texts.push(value)});
          new Response(bytes).json().catch(function(error){if(error instanceof SyntaxError)failures++});
        }
    "#,"texts.length===2 && texts[0]==='\\ufffd\\ufffd{\\0}\\0' && texts[1]==='\\ufffd\\ufffd\\0{\\0}' && failures===2");
}

#[test]
fn only_one_leading_utf8_bom_is_stripped_and_mime_charset_is_ignored() {
    check(
        r#"
        var text;
        new Response(new Uint8Array([239,187,191,239,187,191,97,239,187,191]),
          {headers:{'content-type':'text/plain;charset=utf-16le'}}).text().then(function(value){text=value});
    "#,
        "text==='\\ufeffa\\ufeff'",
    );
}

#[test]
fn streamed_json_uses_the_same_utf8_only_decoding() {
    check(
        r#"
        var rejected=false, response=new Response(new Uint8Array([255,254,123,0,125,0]));
        var stream=response.body;
        response.json().catch(function(error){rejected=error instanceof SyntaxError});
    "#,
        "rejected && stream.locked && response.bodyUsed",
    );
}

#[test]
fn xhr_json_is_utf8_only_but_text_keeps_its_own_bom_policy() {
    check(
        r#"
        var text=new XMLHttpRequest();text.open('GET','/utf16',false);text.send();
        var json=new XMLHttpRequest();json.open('GET','/utf16');json.responseType='json';json.send();
    "#,
        "text.responseText==='{}' && text.response==='{}' && json.response===null",
    );
}
