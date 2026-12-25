//! The Origin interface (HTML §7.1.1), the links it reads, nonces, enumerated ARIA
//! attributes and members' brand checks.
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
    fn nested_browsing(&self) -> bool {
        true
    }
}

fn page(html: &str) -> Window {
    let mut window = Window::new(Url::parse("https://example.test/dir/").unwrap(), Rc::new(Offline));
    window.load_html(html);
    window.settle_frames();
    window
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{source}: {}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{source}: {result:?}");
}

const THROWS: &str = "function throws(f){try{f();return false}catch(e){return e instanceof TypeError}}";

#[test]
fn origins_compare() {
    let mut w = page("<!doctype html>");
    w.vm.run_script(THROWS).unwrap();
    for t in [
        "new Origin().opaque && !new Origin().isSameOrigin(new Origin())",
        "var o=new Origin(); o.isSameOrigin(o) && Origin.from(o).isSameOrigin(o) && o.isSameSite(o)",
        "var a=Origin.from('https://a.test/x'); !a.opaque && a.isSameOrigin(Origin.from(new URL('https://a.test:443/y')))",
        "!a.isSameOrigin(Origin.from('https://a.test:8443/')) && a.isSameSite(Origin.from('https://a.test:8443/'))",
        "!a.isSameSite(Origin.from('http://a.test/')) && !a.isSameSite(new Origin())",
        "Origin.from('data:text/plain,x').opaque",
        "Origin.from(window).isSameOrigin(Origin.from(location.href))",
        "throws(()=>Origin.from('nonsense')) && throws(()=>Origin.from({})) && throws(()=>Origin.from(location))",
        "throws(()=>Origin.from(document.body)) && throws(()=>a.isSameOrigin('https://a.test/'))",
        "throws(()=>Origin.from(new MessageEvent('message',{origin:'https://a.test'})))",
        "throws(()=>Origin()) && throws(()=>Origin.prototype.opaque)",
    ] {
        check(&mut w, t);
    }
}

#[test]
fn posted_messages_have_origins() {
    let mut w = page("<!doctype html>");
    w.vm.run_script("var got; onmessage=e=>{got=Origin.from(e)}; postMessage('x','*')").unwrap();
    w.vm.run_jobs();
    w.run_tasks();
    check(&mut w, "!got.opaque && got.isSameOrigin(Origin.from(window))");
}

#[test]
fn svg_and_mathml_links() {
    let mut w = page(
        "<!doctype html><base href='https://b.test/d/'>\
         <svg><a id=s href=x?q#f target=t></a><a id=l xlink:href=y></a></svg>\
         <math><a id=m href=z></a></math><a id=none></a>",
    );
    w.vm.run_script(THROWS).unwrap();
    w.vm.run_script("var [s,l,m]=['s','l','m'].map(x=>document.getElementById(x))").unwrap();
    for t in [
        "s instanceof SVGAElement && s instanceof SVGGraphicsElement && m instanceof MathMLAnchorElement",
        "s.href instanceof SVGAnimatedString && s.href===s.href && s.href.baseVal==='x?q#f' && s.href.animVal==='x?q#f'",
        "s.origin==='https://b.test' && s.pathname==='/d/x' && s.hash==='#f' && s.target.baseVal==='t'",
        "l.href.baseVal==='y' && l.pathname==='/d/y'",
        "l.href.baseVal='w'; !l.hasAttribute('href') && l.getAttribute('xlink:href')==='w'",
        "m.href==='https://b.test/d/z'",
        "s.port='81'; s.getAttribute('href')==='https://b.test:81/d/x?q#f'",
        "[s,l,m].every(x=>Origin.from(x).isSameSite(Origin.from('https://b.test/')))",
        "throws(()=>Origin.from(none))",
        "throws(()=>Object.getOwnPropertyDescriptor(SVGAElement.prototype,'port').get.call(document.body))",
    ] {
        check(&mut w, t);
    }
}

#[test]
fn clicked_links_navigate_the_frames_they_name() {
    let mut w = page(
        "<!doctype html><iframe name=Fr srcdoc='<p>x'></iframe><a id=a href='about:blank#1' target=Fr></a>\
         <svg><a id=s href='about:blank#2' target=Fr></a></svg><a id=n href='about:blank#3' target=none></a>",
    );
    for (id, want) in [("a", "about:blank#1"), ("n", "about:blank#1"), ("s", "about:blank#2")] {
        w.vm.run_script(&format!(
            "document.getElementById('{id}').dispatchEvent(new MouseEvent('click',{{bubbles:true}}))"
        ))
        .unwrap();
        w.run_tasks();
        w.settle_frames();
        check(&mut w, &format!("frames[0].location.href==='{want}'"));
    }
}

#[test]
fn enumerated_aria_attributes() {
    let mut w = page("<!doctype html><div id=d></div>");
    for t in [
        "d.ariaBusy===null",
        "d.ariaBusy='TRUE'; d.ariaBusy==='true' && d.getAttribute('aria-busy')==='TRUE'",
        "d.ariaBusy='junk'; d.ariaBusy==='false'",
        "d.ariaBusy=null; d.ariaBusy===null && !d.hasAttribute('aria-busy')",
        "d.ariaCurrent='junk'; d.ariaCurrent==='true'",
        "d.ariaPressed='Mixed'; d.ariaPressed==='mixed'",
        "d.ariaPressed='junk'; d.ariaPressed===null",
        "d.ariaLabel='Any Text'; d.ariaLabel==='Any Text'",
    ] {
        check(&mut w, t);
    }
}

#[test]
fn nonces_without_a_header_policy_stay_readable() {
    let mut w = page("<!doctype html><div id=d nonce=abc></div>");
    for t in [
        "d.nonce==='abc' && d.getAttribute('nonce')==='abc'",
        "d.nonce='x'; d.nonce==='x' && d.getAttribute('nonce')==='abc' && d.cloneNode().nonce==='x'",
        "d.setAttribute('nonce','y'); d.nonce==='y'",
        "d.removeAttribute('nonce'); d.nonce===''",
    ] {
        check(&mut w, t);
    }
}

#[test]
fn a_header_policy_hides_nonces() {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    let csp = [("Content-Security-Policy".to_string(), "img-src 'none'".to_string())];
    bb_webapi::integrity_policy::declare(&w.host, &csp);
    w.load_html(
        "<!doctype html><script>class N extends HTMLElement{};customElements.define('n-n',N)</script>\
         <div id=d nonce=abc></div><n-n id=n nonce=def></n-n>",
    );
    for t in [
        "d.nonce==='abc' && d.getAttribute('nonce')==='' && !document.querySelector('[nonce=abc]')",
        "n.nonce==='def' && n.getAttribute('nonce')===''",
        "var x=document.createElement('p'); x.setAttribute('nonce','q'); x.getAttribute('nonce')==='q'",
        "document.body.append(x); x.nonce==='q' && x.getAttribute('nonce')===''",
        "x.remove(); x.nonce==='q' && x.cloneNode().nonce==='q'",
    ] {
        check(&mut w, t);
    }
}

#[test]
fn members_check_their_object() {
    let mut w = page("<!doctype html><link id=l rel=icon sizes='16x16 32x32'>");
    w.vm.run_script(THROWS).unwrap();
    for t in [
        "l.sizes instanceof DOMTokenList && l.sizes.length===2 && l.sizes.contains('32x32')",
        "l.sizes='any'; l.getAttribute('sizes')==='any' && l.sizes[0]==='any'",
        "throws(()=>VideoTrackList.prototype.length) && throws(()=>HTMLOutputElement.prototype.type)",
        "throws(()=>document.createElement('select').options.remove())",
        "throws(()=>new DataTransfer().setDragImage({},0,0))",
    ] {
        check(&mut w, t);
    }
}
