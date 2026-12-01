//! Scoped custom element registries (HTML §4.13.4, DOM §4.9): definitions belong to a
//! registry, and elements, shadow roots and documents each have one (or none).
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

fn window() -> Window {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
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
fn definitions_belong_to_their_registry() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var r = new CustomElementRegistry(); class A extends HTMLElement {}\
         r.define('x-a', A);\
         var x = []; try { r.define('x-b', class extends HTMLElement {}, {extends: 'p'}); } catch (e) { x.push(e.name); }\
         [r.get('x-a') === A, customElements.get('x-a'), r.getName(A), customElements.getName(A),\
          document.customElementRegistry === customElements, x.join()].join(' ')",
    );
    assert_eq!(out, "true  x-a  true NotSupportedError");
}

#[test]
fn elements_take_the_registry_they_are_created_with() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var r = new CustomElementRegistry(); var made = [];\
         r.define('x-a', class extends HTMLElement { constructor() { super(); made.push('scoped'); } });\
         var scoped = document.createElement('x-a', {customElementRegistry: r});\
         var global = document.createElement('x-a');\
         var none = document.createElement('x-a', {customElementRegistry: null});\
         var errors = [];\
         try { document.createElement('x-a', {customElementRegistry: r, is: 'y'}); } catch (e) { errors.push(e.name); }\
         try { document.importNode(global, {customElementRegistry: null}); } catch (e) { errors.push(e.name); }\
         [made.join(), scoped.customElementRegistry === r, global.customElementRegistry === customElements,\
          none.customElementRegistry, document.implementation.createHTMLDocument('').createElement('x-a').customElementRegistry,\
          errors.join()].join(' ')",
    );
    assert_eq!(out, "scoped true true   NotSupportedError,TypeError");
}

#[test]
fn a_scoped_shadow_root_parses_and_upgrades_with_its_registry() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var r = new CustomElementRegistry(); var log = [];\
         class X extends HTMLElement { constructor() { super(); log.push(this.id); } }\
         var host = document.createElement('div');\
         var shadow = host.attachShadow({mode: 'open', customElementRegistry: r});\
         document.body.append(host);\
         shadow.innerHTML = '<x-a id=a></x-a><x-a id=b></x-a>';\
         r.define('x-a', X);\
         [log.join(), shadow.customElementRegistry === r, shadow.firstChild instanceof X,\
          host.attachShadow === undefined, document.createElement('x-a') instanceof X].join(' ')",
    );
    // Defining in the scoped registry upgrades its elements only.
    assert_eq!(out, "a,b true true false false");
}

#[test]
fn initialize_gives_null_registries_one_for_good() {
    let mut w = window();
    w.load_html(
        "<!doctype html><body><div id=host><template shadowrootmode=open shadowrootclonable \
         shadowrootcustomelementregistry><x-a></x-a></template></div>",
    );
    let out = eval(
        &mut w,
        "var shadow = host.shadowRoot; var r = new CustomElementRegistry();\
         var before = [shadow.customElementRegistry, shadow.firstChild.customElementRegistry].join();\
         var clone = host.cloneNode(true);\
         r.initialize(clone.shadowRoot);\
         var after = [clone.shadowRoot.customElementRegistry === r, clone.shadowRoot.firstChild.customElementRegistry === r,\
                      shadow.customElementRegistry];\
         var err; try { customElements.initialize(new Document()); } catch (e) { err = e.name; }\
         [before, after.join(), err, host.getHTML({serializableShadowRoots: true})].join(' | ')",
    );
    assert_eq!(out, ", | true,true, | NotSupportedError | ");
    let html = eval(
        &mut w,
        "var d = document.createElement('div'); d.attachShadow({mode: 'open', serializable: true, customElementRegistry: null});\
         d.getHTML({serializableShadowRoots: true})",
    );
    assert_eq!(html, "<template shadowrootmode=\"open\" shadowrootserializable=\"\" shadowrootcustomelementregistry=\"\"></template>");
}

#[test]
fn a_custom_element_inserted_into_another_document_is_adopted_and_connected() {
    let mut w = window();
    let out = eval(
        &mut w,
        "var calls = [];\
         customElements.define('x-a', class extends HTMLElement {\
           connectedCallback() { calls.push('connected'); }\
           adoptedCallback(o, n) { calls.push('adopted', o === document, n === doc); }\
         });\
         var doc = document.implementation.createHTMLDocument('');\
         var x = document.createElement('x-a');\
         doc.documentElement.appendChild(x);\
         [calls.join(), x.customElementRegistry].join(' ')",
    );
    // DOM §4.2.3 insert step 7.7: connectedCallback for a custom element whatever its
    // (now null) registry.
    assert_eq!(out, "adopted,true,true,connected ");
}
