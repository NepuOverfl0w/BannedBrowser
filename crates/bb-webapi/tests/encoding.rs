//! Encoding §7: label validation, streaming decoder state and encodeInto's WebIDL types.
use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};
use std::rc::Rc;

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn eval(source: &str) -> bool {
    eval_encoding(source, encoding_rs::UTF_8)
}

fn eval_encoding(source: &str, encoding: &'static encoding_rs::Encoding) -> bool {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.host.docs.borrow_mut()[0].encoding = encoding;
    matches!(
        window.vm.run_script(source).unwrap_or_else(|error| panic!("script failed: {error:?}")),
        Value::Bool(true)
    )
}

#[test]
fn html_hyperlinks_use_document_encoding_but_the_url_api_uses_utf8() {
    assert!(eval_encoding(
        r#"
        var a=document.createElement('a');
        a.href='https://example.test/あ?あ#あ';
        var href=a.href;
        a.search='い';
        var image=document.createElement('img');
        image.src='https://example.test/?あ';
        href==='https://example.test/%E3%81%82?%82%A0#%E3%81%82' &&
        // HTML §4.6.4: the search setter is the basic URL parser's query state, so UTF-8
        // (WPT html/infrastructure/urls/resolving-urls/query-encoding: "<a>.search").
        a.search==='?%E3%81%84' &&
        image.src==='https://example.test/?%82%A0' &&
        new URL('https://example.test/?あ').search==='?%E3%81%82'
    "#,
        encoding_rs::SHIFT_JIS
    ));
}

#[test]
fn invalid_hyperlink_protocol_is_a_colon_and_href_stays_raw() {
    assert!(eval(
        r#"
        ['a','area'].every(function(tag) {
            var a=document.createElement(tag);
            if(a.protocol!==':' || a.href!=='')return false;
            a.href='http://[invalid';
            return a.protocol===':' && a.href==='http://[invalid' &&
                   a.host==='' && a.pathname==='' && a.search==='';
        })
    "#
    ));
}

#[test]
fn labels_strip_only_ascii_whitespace() {
    assert!(eval(
        r#"
        var spaces=['\v','\u00a0','\u1680','\u2000','\u2028','\ufeff'];
        var rejected=spaces.every(function(s) {
            return [s+'utf-8', 'utf-8'+s, s+'utf-8'+s].every(function(label) {
                try { new TextDecoder(label); return false }
                catch(e) { return e instanceof RangeError }
            });
        });
        rejected && new TextDecoder('\t\n\f\r UTF-8 ').encoding === 'utf-8'
    "#
    ));
}

#[test]
fn streaming_preserves_multibyte_and_bom_state() {
    assert!(eval(
        r#"
        var d=new TextDecoder();
        var a=d.decode(new Uint8Array([0xef]),{stream:true});
        var b=d.decode(new Uint8Array([0xbb,0xbf,0xf0,0x9f]),{stream:true});
        var c=d.decode(new Uint8Array([0x92,0xa9]),{stream:true});
        var e=d.decode(new Uint8Array([0xef,0xbb,0xbf]));
        a==='' && b==='' && c==='\ud83d\udca9' && e==='\ufeff'
            && d.decode(new Uint8Array([0xef,0xbb,0xbf,65]))==='A'
    "#
    ));
}

#[test]
fn streaming_preserves_shift_state_and_flushes_incomplete_sequences() {
    assert!(eval(
        r#"
        var d=new TextDecoder('iso-2022-jp');
        d.decode(new Uint8Array([27,36]),{stream:true})==='' &&
        d.decode(new Uint8Array([66,36]),{stream:true})==='' &&
        d.decode(new Uint8Array([34]),{stream:true})==='\u3042' &&
        d.decode()==='' &&
        d.decode(new Uint8Array([65]))==='A' &&
        new TextDecoder().decode(new Uint8Array([0xe2]))==='\ufffd'
    "#
    ));
}

#[test]
fn fatal_flush_throws_and_a_new_decode_resets_state() {
    assert!(eval(
        r#"
        var d=new TextDecoder('utf-8',{fatal:true}), threw=false;
        d.decode(new Uint8Array([0xe2]),{stream:true});
        try { d.decode() } catch(e) { threw=e instanceof TypeError }
        threw && d.decode(new Uint8Array([65]))==='A'
    "#
    ));
}

#[test]
fn fatal_streaming_errors_reset_bom_handling() {
    assert!(eval(
        r#"
        var d=new TextDecoder('utf-8',{fatal:true});
        d.decode(new Uint8Array([239,187,191]),{stream:true});
        try { d.decode(new Uint8Array([255,65]),{stream:true}) } catch(e) {}
        d.decode(new Uint8Array([239,187,191,66]))==='B'
    "#
    ));
}

#[test]
fn encode_into_requires_uint8_and_preserves_the_tail() {
    assert!(eval(
        r#"
        var e=new TextEncoder(), brands=[Int8Array,Uint8ClampedArray,Uint16Array,Float32Array,BigInt64Array];
        var rejects=brands.every(function(C) {
            try { e.encodeInto('x',new C(8)); return false }
            catch(err) { return err instanceof TypeError }
        });
        var out=new Uint8Array([9,9,9,9,9,9]), view=out.subarray(1,5);
        var r=e.encodeInto('\ud83d\udca9x',view);
        rejects && r.read===2 && r.written===4 &&
            out.join(',')==='9,240,159,146,169,9'
    "#
    ));
}

#[test]
fn encode_into_and_decode_accept_shared_memory() {
    assert!(eval(
        r#"
        var buffer=new SharedArrayBuffer(8), all=new Uint8Array(buffer);
        all.fill(7);
        var r=new TextEncoder().encodeInto('ab',new Uint8Array(buffer,2,4));
        r.read===2 && r.written===2 && all.join(',')==='7,7,97,98,7,7,7,7' &&
            new TextDecoder().decode(new Uint8Array(buffer,2,2))==='ab'
    "#
    ));
}

#[test]
fn encode_into_a_detached_uint8_array_reports_zero_capacity() {
    assert!(eval(
        r#"
        var buffer=new ArrayBuffer(8), view=new Uint8Array(buffer);
        new MessageChannel().port1.postMessage(buffer,[buffer]);
        var result=new TextEncoder().encodeInto('abc',view);
        buffer.byteLength===0 && result.read===0 && result.written===0
    "#
    ));
}

#[test]
fn decode_copies_no_bytes_from_detached_and_out_of_bounds_sources() {
    assert!(eval(
        r#"
        var b=new ArrayBuffer(8), ta=new Uint8Array(b,2,4), dv=new DataView(b,1,4);
        new MessageChannel().port1.postMessage(b,[b]);
        var d=new TextDecoder();
        var detached=[b,ta,dv].every(function(v){return d.decode(v)===''});
        var r=new ArrayBuffer(8,{maxByteLength:16});
        var rt=new Uint8Array(r,2,4), rd=new DataView(r,2,4);
        r.resize(1);
        detached && d.decode(rt)==='' && d.decode(rd)===''
    "#
    ));
}
