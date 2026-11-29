//! HTML §6.6 focus fixup across shadow-tree mutations.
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

fn check(source: &str) {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    w.load_html("<!doctype html><body></body>");
    let result = w.vm.run_script(source);
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn blur_on_a_delegating_host_does_not_blur_its_slotted_light_child() {
    check(
        r#"
        var host=document.body.appendChild(document.createElement('div'));
        var root=host.attachShadow({mode:'open',delegatesFocus:true});
        root.innerHTML='<input><slot></slot>';
        var slotted=host.appendChild(document.createElement('input'));
        slotted.focus(); host.blur();
        var kept=document.activeElement===slotted && root.activeElement===null;
        host.focus();
        kept && document.activeElement===host && root.activeElement===root.firstChild
    "#,
    );
}

#[test]
fn moving_a_focused_node_clears_every_old_host_focus_flag() {
    check(
        r#"
        ['open','closed'].every(function(mode) {
            var a=document.body.appendChild(document.createElement('div'));
            var ar=a.attachShadow({mode:mode});
            var b=ar.appendChild(document.createElement('div'));
            var br=b.attachShadow({mode:mode});
            var input=br.appendChild(document.createElement('input'));
            input.focus();
            if(!a.matches(':focus')||!b.matches(':focus'))return false;
            document.body.appendChild(input);
            return !a.matches(':focus')&&!b.matches(':focus')&&
                !input.matches(':focus')&&document.activeElement===document.body;
        })
    "#,
    );
}
