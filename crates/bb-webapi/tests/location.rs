//! The Location interface (HTML §7.2.4): its [LegacyUnforgeable] members, its immutable
//! prototype, and ancestorOrigins.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::net::{HttpRequest, HttpResponse};
use bb_webapi::{Embedder, Window};

struct Pages;

impl Embedder for Pages {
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
        Ok(HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/html".into())],
            body: b"<!doctype html><iframe></iframe>".to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

fn window() -> Window {
    let mut w = Window::new(Url::parse("https://example.test/page.html").unwrap(), Rc::new(Pages));
    w.load_html("<!doctype html><body>");
    w
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn location_is_a_platform_object_with_unforgeable_members() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var d = Object.getOwnPropertyDescriptor(location, 'href');\
         var t = Object.getOwnPropertyDescriptor(location, 'toString');\
         var v = Object.getOwnPropertyDescriptor(location, 'valueOf');\
         [location instanceof Location, Object.getPrototypeOf(location) === Location.prototype,\
          typeof d.get, typeof d.set, d.configurable, d.enumerable, t.writable, t.configurable,\
          v.value === Object.prototype.valueOf, v.enumerable,\
          Object.getOwnPropertyDescriptor(location, Symbol.toPrimitive).value,\
          String(location) === location.href, 'href' in Location.prototype].join(' ')",
    );
    assert_eq!(out, "true true function function false true false false true false  true false");
}

#[test]
fn location_keeps_its_prototype_and_stays_extensible() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var r = [];\
         r.push(Reflect.setPrototypeOf(location, {}), Reflect.setPrototypeOf(location, Location.prototype));\
         try { Object.setPrototypeOf(location, null); r.push('set'); } catch (e) { r.push(e.name); }\
         r.push(Reflect.preventExtensions(location), Object.isExtensible(location));\
         try { Object.freeze(location); r.push('frozen'); } catch (e) { r.push(e.name); }\
         try { new Location(); r.push('made'); } catch (e) { r.push(e.name); }\
         r.join(' ')",
    );
    assert_eq!(out, "false true TypeError false true TypeError TypeError");
}

#[test]
fn ancestor_origins_lists_the_ancestors_documents_origins() {
    let mut w = window();
    assert_eq!(eval(&mut w, "String(location.ancestorOrigins.length)"), "0");
    eval(&mut w, "var f = document.createElement('iframe'); document.body.appendChild(f); f.src = 'https://other.test/a.html';");
    w.settle_frames();
    eval(&mut w, "var g = document.createElement('iframe'); g.referrerPolicy = 'no-referrer'; document.body.appendChild(g);");
    let out = eval(
        &mut w,
        "var nested = f.contentWindow;\
         var mine = g.contentWindow.location.ancestorOrigins;\
         [mine.length, mine[0], mine.item(0), mine.contains('null'), mine === g.contentWindow.location.ancestorOrigins,\
          mine instanceof g.contentWindow.DOMStringList, String(mine[1]), mine.item(1)].join(' ')",
    );
    assert_eq!(out, "1 null null true true true undefined ");
    // Without the policy, the parent's origin.
    let out = eval(
        &mut w,
        "var k = document.createElement('iframe'); document.body.appendChild(k);\
         Array.from(k.contentWindow.location.ancestorOrigins).join(',')",
    );
    assert_eq!(out, "https://example.test");
}
