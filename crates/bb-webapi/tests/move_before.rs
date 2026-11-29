//! DOM §4.2.3: state-preserving moves are not remove/insert emulation.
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

fn window(html: &str) -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html(html);
    window.settle_frames();
    window
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn moving_focus_across_shadow_trees_updates_hosts_without_focus_events() {
    let mut window = window("<!doctype html><body></body>");
    check(
        &mut window,
        r#"
        var a=document.body.appendChild(document.createElement('div'));
        var b=document.body.appendChild(document.createElement('div'));
        var ar=a.attachShadow({mode:'open'}), br=b.attachShadow({mode:'open'});
        ar.innerHTML='<input>';
        var input=ar.firstChild, events=[];
        input.focus();
        input.onblur=input.onfocus=function(e){events.push(e.type)};
        br.moveBefore(input,null);
        document.activeElement===b && br.activeElement===input &&
          !a.matches(':focus') && b.matches(':focus') && input.matches(':focus-visible') &&
          events.length===0 && input===br.firstChild
    "#,
    );
}

#[test]
fn moves_update_live_ranges_iterators_and_mutation_records() {
    let mut window =
        window("<!doctype html><div id=a><span id=x>text</span><i id=y></i></div><div id=b></div>");
    check(
        &mut window,
        r#"
        var a=document.getElementById('a'), b=document.getElementById('b');
        var x=document.getElementById('x'), y=document.getElementById('y');
        var range=document.createRange();range.selectNodeContents(x.firstChild);
        var it=document.createNodeIterator(a,NodeFilter.SHOW_ELEMENT);
        it.nextNode();it.nextNode();
        var observer=new MutationObserver(function(){});
        observer.observe(a,{childList:true,subtree:true,characterData:true});
        observer.observe(b,{childList:true});
        b.moveBefore(x,null);
        x.firstChild.data='changed';
        var records=observer.takeRecords();
        range.startContainer===a && range.startOffset===0 &&
          range.endContainer===a && range.endOffset===0 && it.nextNode()===y &&
          records.length===3 && records[0].target===a &&
          records[0].removedNodes[0]===x && records[1].target===b &&
          records[1].addedNodes[0]===x && records[2].type==='characterData'
    "#,
    );
}

#[test]
fn frame_documents_and_globals_survive_a_move_of_their_ancestor() {
    let mut window =
        window("<!doctype html><div id=a><iframe id=f srcdoc='<p>child</p>'></iframe></div><div id=b></div>");
    check(
        &mut window,
        r#"
        var a=document.getElementById('a'), b=document.getElementById('b'), f=document.getElementById('f');
        var before=f.contentWindow, doc=f.contentDocument;
        before.token={alive:true};
        b.moveBefore(a,null);
        f.contentWindow===before && f.contentDocument===doc &&
          f.contentWindow.token.alive && doc.body.textContent==='child'
    "#,
    );
    window.run_tasks();
    check(&mut window, "f.contentWindow===before && f.contentDocument===doc && f.contentWindow.token.alive");
}

#[test]
fn custom_move_callbacks_replace_fallback_pairs_and_run_in_element_order() {
    let mut window = window("<!doctype html><div id=destination></div>");
    check(
        &mut window,
        r#"
        var log=[];
        customElements.define('x-outer',class extends HTMLElement {
          connectedCallback(){log.push('outer connect:'+this.isConnected)}
          disconnectedCallback(){log.push('outer disconnect:'+this.isConnected)}
        });
        customElements.define('x-inner',class extends HTMLElement {
          connectedMoveCallback(){log.push('inner move:'+this.isConnected)}
          connectedCallback(){log.push('inner connect')}
          disconnectedCallback(){log.push('inner disconnect')}
        });
        var outer=document.createElement('x-outer'), inner=document.createElement('x-inner');
        outer.append(inner);document.body.append(outer);log=[];
        document.getElementById('destination').moveBefore(outer,null);
        log.join(',')==='outer disconnect:true,outer connect:true,inner move:true'
    "#,
    );
}

#[test]
fn validation_is_atomic_and_shared_disconnected_roots_can_move() {
    let mut window = window("<!doctype html><body></body>");
    check(
        &mut window,
        r#"
        var root=document.createElement('div'), a=document.createElement('div'), b=document.createElement('div');
        root.append(a,b);
        var bad=0;
        try{a.moveBefore(root,null)}catch(e){if(e.name==='HierarchyRequestError')bad++}
        try{a.moveBefore(b,root)}catch(e){if(e.name==='NotFoundError')bad++}
        try{a.moveBefore(b)}catch(e){if(e instanceof TypeError)bad++}
        var unchanged=root.firstChild===a && root.lastChild===b;
        a.moveBefore(b,undefined);
        var key=Symbol.unscopables;
        bad===3 && unchanged && a.firstChild===b &&
          !('moveBefore' in document.createTextNode('text')) &&
          Element.prototype[key].moveBefore===true &&
          Object.getPrototypeOf(Element.prototype[key])===null
    "#,
    );
}

#[test]
fn moving_a_started_script_does_not_execute_it_again() {
    let mut window = window("<!doctype html><div id=a></div><div id=b></div>");
    check(
        &mut window,
        r#"
        var runs=0, script=document.createElement('script');
        script.textContent='runs++';
        document.getElementById('a').append(script);
        document.getElementById('b').moveBefore(script,null);
        runs===1
    "#,
    );
}

#[test]
fn selected_options_observe_only_the_final_tree_during_moves() {
    let mut window = window(
        "<!doctype html><select><option>A</option><option>B</option><option selected>C</option></select>",
    );
    check(
        &mut window,
        r#"
        var select=document.querySelector('select'), [a,b,c]=select.options;
        select.moveBefore(c,a);
        var reordered=select.selectedIndex===0 && c.selected && !a.selected && !b.selected;
        document.body.moveBefore(c,null);
        var removed=c.selected && a.selected && !b.selected;
        select.moveBefore(c,a);
        reordered && removed && c.selected && !a.selected && !b.selected && select.selectedIndex===0
    "#,
    );
}

#[test]
fn form_attribute_lookup_is_tree_scoped_and_uses_the_first_id_match() {
    let mut window = window("<!doctype html><div id=container></div>");
    check(
        &mut window,
        r#"
        var container=document.getElementById('container');
        container.innerHTML='<form id=owner></form><div></div>';
        var form=container.firstChild, root=container.lastChild.attachShadow({mode:'open'});
        root.innerHTML='<span id=owner></span><form id=owner></form><input form=owner>';
        var blocker=root.firstChild, shadowForm=blocker.nextSibling, input=root.lastChild;
        var before=input.form===null;
        root.moveBefore(blocker,null);
        var first=input.form===shadowForm;
        container.moveBefore(input,null);
        var out=input.form===form;
        root.moveBefore(input,blocker);
        before && first && out && input.form===shadowForm
    "#,
    );
}

#[test]
fn moving_a_parser_associated_control_resets_its_form_owner() {
    let mut window = window("<!doctype html><form id=a><div><input></div></form><form id=b></form>");
    check(
        &mut window,
        r#"
        var a=document.getElementById('a'), b=document.getElementById('b');
        var subtree=a.firstChild, input=subtree.firstChild;
        var before=input.form===a;
        input.value='edited';
        b.moveBefore(subtree,null);
        before && input.form===b && input.value==='edited'
    "#,
    );
}
