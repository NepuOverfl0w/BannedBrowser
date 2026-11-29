//! HTML fragment parsing upgrades defined elements before the API returns,
//! including when the destination is disconnected.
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

fn check(source: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><body></body>");
    let result = window.vm.run_script(source);
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn disconnected_inner_html_constructs_after_replacement_and_attaches_internals() {
    check(
        r#"
        var calls=[], container=document.createElement('div');
        customElements.define('x-control',class extends HTMLElement {
          static formAssociated=true;
          constructor(){super();calls.push(this.parentNode===container && this.id==='control')}
        });
        container.innerHTML='<x-control id=control form=owner></x-control>';
        var control=container.firstChild, internals=control.attachInternals();
        calls.length===1 && calls[0] && internals.form===null && control.matches(':defined')
    "#,
    );
}

#[test]
fn connected_inner_html_constructs_once_and_before_connected_callback() {
    check(
        r#"
        var calls=[], container=document.body.appendChild(document.createElement('div'));
        customElements.define('x-marker',class extends HTMLElement {
          constructor(){super();calls.push('construct:'+this.parentNode.id)}
          connectedCallback(){calls.push('connected:'+this.parentNode.id)}
          disconnectedCallback(){calls.push('disconnected')}
        });
        container.id='container';
        container.innerHTML='<x-marker></x-marker>';
        calls.join(',')==='construct:container,connected:container'
    "#,
    );
}

#[test]
fn shadow_inner_html_and_unsafe_html_upgrade_disconnected_descendants() {
    check(
        r#"
        var calls=[], host=document.createElement('div'), root=host.attachShadow({mode:'open'});
        customElements.define('x-marker',class extends HTMLElement {
          constructor(){super();calls.push(this.parentNode===root)}
        });
        root.innerHTML='<x-marker></x-marker>';
        root.setHTMLUnsafe('<x-marker></x-marker>');
        var other=document.createElement('div');
        other.setHTMLUnsafe('<x-marker></x-marker>');
        calls.length===3 && calls[0] && calls[1] && !calls[2] &&
          root.firstChild.matches(':defined') && other.firstChild.matches(':defined')
    "#,
    );
}

#[test]
fn outer_html_and_adjacent_html_construct_in_the_final_parent() {
    check(
        r#"
        var calls=[], container=document.createElement('div');
        customElements.define('x-marker',class extends HTMLElement {
          constructor(){super();calls.push(this.parentNode===container)}
        });
        container.innerHTML='<span></span>';
        container.firstChild.outerHTML='<x-marker></x-marker>';
        container.insertAdjacentHTML('beforeend','<x-marker></x-marker>');
        calls.length===2 && calls[0] && calls[1]
    "#,
    );
}

#[test]
fn contextual_fragments_upgrade_but_nested_template_contents_stay_inert() {
    check(
        r#"
        var calls=0;
        class Marker extends HTMLElement {constructor(){super();calls++}}
        customElements.define('x-marker',Marker);
        var range=document.createRange();range.selectNodeContents(document.body);
        var fragment=range.createContextualFragment('<x-marker></x-marker><template><x-marker></x-marker></template>');
        var marker=fragment.firstChild, template=marker.nextSibling;
        var before=calls===1 && marker instanceof Marker && !(template.content.firstChild instanceof Marker);
        var other=document.createElement('template');
        other.innerHTML='<x-marker></x-marker>';
        before && calls===1 && !(other.content.firstChild instanceof Marker)
    "#,
    );
}

#[test]
fn customized_builtins_upgrade_after_the_whole_fragment_is_parsed() {
    check(
        r#"
        var constructed=0, container=document.createElement('div');
        class Button extends HTMLButtonElement {
          constructor(){super();constructed++;this.sawSibling=this.nextSibling.id==='after'}
        }
        customElements.define('x-button',Button,{extends:'button'});
        container.innerHTML='<button is="x-button"></button><span id=after></span>';
        constructed===1 && container.firstChild instanceof Button && container.firstChild.sawSibling
    "#,
    );
}

#[test]
fn failing_fragment_constructor_does_not_prevent_later_upgrades() {
    check(
        r#"
        var errors=0, constructed=0, container=document.createElement('div');
        window.onerror=function(){errors++;return true};
        customElements.define('x-failed',class extends HTMLElement {
          constructor(){super();throw new Error('expected constructor failure')}
        });
        class Good extends HTMLElement {constructor(){super();constructed++}}
        customElements.define('x-good',Good);
        container.innerHTML='<x-failed></x-failed><x-good></x-good>';
        errors===1 && constructed===1 && container.lastChild instanceof Good &&
          !container.firstChild.matches(':defined') && container.lastChild.matches(':defined')
    "#,
    );
}
