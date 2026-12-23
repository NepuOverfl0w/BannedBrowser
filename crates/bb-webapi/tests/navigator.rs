//! HTML §8.9.1 Navigator as an interface, its plugin arrays, and the Document members of
//! HTML §3.1.3 and §6.8.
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

fn check(url: &str, source: &str) {
    let mut window = Window::new(Url::parse(url).unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><body>");
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{source}: {result:?}");
}

#[test]
fn navigator_members_are_brand_checked_prototype_attributes() {
    check(
        "https://example.test/",
        r#"
        var d = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent');
        var threw = false;
        try { d.get.call({}); } catch (e) { threw = e instanceof TypeError; }
        navigator instanceof Navigator && clientInformation === navigator && threw &&
          typeof d.get === 'function' && !Object.hasOwn(navigator, 'userAgent') &&
          navigator.languages === navigator.languages && Object.isFrozen(navigator.languages) &&
          navigator.plugins instanceof PluginArray && navigator.plugins.length === 0 &&
          navigator.plugins.namedItem('PDF Viewer') === null && navigator.mimeTypes.length === 0 &&
          navigator.userActivation instanceof UserActivation && !navigator.userActivation.isActive &&
          typeof navigator.registerProtocolHandler === 'function' &&
          external instanceof External && external.IsSearchProviderInstalled() === undefined
    "#,
    );
}

#[test]
fn protocol_handlers_are_secure_context_only() {
    check(
        "http://example.test/",
        "!('registerProtocolHandler' in navigator) && navigator.userAgent.length > 0",
    );
}

#[test]
fn document_visibility_design_mode_and_commands() {
    check(
        "https://example.test/",
        r#"
        var other = document.implementation.createHTMLDocument('');
        document.designMode = 'ON';
        var on = document.designMode;
        document.designMode = 'bogus';
        /^\d\d\/\d\d\/\d{4} \d\d:\d\d:\d\d$/.test(document.lastModified) &&
          document.visibilityState === 'visible' && !document.hidden &&
          other.visibilityState === 'hidden' && other.hidden && on === 'on' &&
          document.designMode === 'on' && other.designMode === 'off' &&
          document.execCommand('bold') === false && document.queryCommandSupported('bold') === false &&
          document.queryCommandValue('bold') === ''
    "#,
    );
}
