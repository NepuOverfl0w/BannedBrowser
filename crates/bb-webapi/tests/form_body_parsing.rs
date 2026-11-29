//! Fetch §5.3 form body parsing preserves byte order and multipart framing.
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
fn multipart_preserves_boms_binary_files_and_boundary_prefixes() {
    check(
        r#"
        var form, error, fileBytes;
        var body='preamble\r\n--bound \t\r\nContent-Disposition: form-data; name="text"\r\n\r\n' +
          '\ufefffirst\r\n--bound-prefix\r\nlast\ufeff\r\n--bound\r\n' +
          'Content-Disposition: form-data; name="file"; filename="a;b.bin"\r\nContent-Type: application/octet-stream\r\n\r\n';
        var start=new TextEncoder().encode(body), end=new TextEncoder().encode('\r\n--bound-- \t\r\nepilogue');
        var bytes=new Uint8Array(start.length+3+end.length);
        bytes.set(start);bytes.set([0,255,128],start.length);bytes.set(end,start.length+3);
        new Response(bytes,{headers:{'content-type':'multipart/form-data; boundary="bound"'}})
          .formData().then(function(value){form=value;return form.get('file').arrayBuffer()})
          .then(function(value){fileBytes=new Uint8Array(value)},function(value){error=value});
    "#,
        r#"
        error===undefined && form.get('text')==='\ufefffirst\r\n--bound-prefix\r\nlast\ufeff' &&
          form.get('file') instanceof File && form.get('file').name==='a;b.bin' &&
          form.get('file').type==='application/octet-stream' && fileBytes.join(',')==='0,255,128'
    "#,
    );
}

#[test]
fn malformed_delimiter_suffixes_and_incomplete_parts_reject() {
    check(
        r#"
        var rejected=0;
        var bodies=['--bound--junk\r\n','x--bound--',
          '--bound\r\nContent-Disposition: form-data; name="x"\r\n\r\nvalue',
          '--bound\r\nContent-Disposition: form-data; name="x"\r\n\r\nvalue\r\n--bound--junk'];
        for(var body of bodies){
          new Response(body,{headers:{'content-type':'multipart/form-data; boundary=bound'}})
            .formData().catch(function(error){if(error instanceof TypeError)rejected++});
        }
    "#,
        "rejected===4",
    );
}

#[test]
fn urlencoded_splits_and_percent_decodes_bytes_before_utf8_decoding() {
    check(
        r#"
        var form, error;
        var bytes=new Uint8Array([239,187,191,120,61,37,69,50,130,37,65,67,43,37,50,66,38,122,61,255]);
        new Response(bytes,{headers:{'content-type':'application/x-www-form-urlencoded; charset=utf-16le'}})
          .formData().then(function(value){form=value},function(value){error=value});
    "#,
        r#"error===undefined && form.get('\ufeffx')==='\u20ac +' && form.get('z')==='\ufffd'"#,
    );
}

#[test]
fn empty_formdata_serializes_as_a_valid_closing_delimiter_and_roundtrips() {
    check(
        r#"
        var text, form;
        var response=new Response(new FormData()), type=response.headers.get('content-type');
        response.text().then(function(value){
          text=value;return new Response(value,{headers:{'content-type':type}}).formData();
        }).then(function(value){form=value});
    "#,
        r#"text.startsWith('--') && text.endsWith('--\r\n') && Array.from(form).length===0"#,
    );
}
