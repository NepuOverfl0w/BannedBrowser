//! Constraint patterns must actually finish matching, not disappear on a budget.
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

#[test]
fn nested_patterns_reject_invalid_text_and_still_accept_matching_text() {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html(r#"<!doctype html><input id=control pattern="(\d+)*$">"#);
    let result = window.vm.run_script(r#"
        var control=document.getElementById('control');
        control.value='12345678901234567890123456789123456789z';
        var invalid=control.validity.patternMismatch && control.matches(':invalid') && !control.checkValidity();
        control.value='12345678901234567890123456789123456789';
        invalid && !control.validity.patternMismatch && control.checkValidity()
    "#);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}
