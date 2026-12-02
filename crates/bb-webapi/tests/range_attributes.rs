//! DOM §5: an Attr is a separate, zero-length root even while it has an owner.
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
    window.load_html("<!doctype html><body><div id=owner x=value></div></body>");
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn tree_mutations_and_attribute_attachment_do_not_move_attribute_boundaries() {
    check(
        r#"
        var owner=document.getElementById('owner'), attr=owner.getAttributeNode('x'), range=new Range();
        range.selectNodeContents(attr);
        document.body.prepend(document.createElement('p'));
        owner.remove();owner.removeAttributeNode(attr);
        attr.value='changed';document.body.append(owner);owner.setAttributeNode(attr);
        document.body.moveBefore(owner,document.body.firstChild);
        range.startContainer===attr && range.endContainer===attr && range.commonAncestorContainer===attr &&
          range.startOffset===0 && range.endOffset===0 && range.collapsed && attr.value==='changed' &&
          range.toString()==='' && !range.intersectsNode(owner)
    "#,
    );
}

#[test]
fn changing_between_attr_and_child_tree_roots_resets_both_boundaries() {
    check(
        r#"
        var a=document.createAttribute('a'), b=document.createAttribute('b'), range=new Range();
        range.selectNodeContents(a);
        range.setEnd(b,0);
        var changed=range.startContainer===b && range.endContainer===b;
        var failed=false;
        try{range.setStart(a,1)}catch(error){failed=error.name==='IndexSizeError'}
        var unchanged=range.startContainer===b && range.endContainer===b;
        range.setEnd(document.body,1);
        var tree=range.startContainer===document.body && range.endContainer===document.body && range.startOffset===1;
        range.setStart(a,0);range.setStartBefore(document.getElementById('owner'));
        changed && failed && unchanged && tree && range.startContainer===document.body &&
          range.endContainer===document.body && range.startOffset===0 && range.endOffset===0
    "#,
    );
}

#[test]
fn attribute_adoption_changes_fragment_owner_document_without_changing_identity() {
    check(
        r#"
        var attr=document.getElementById('owner').getAttributeNode('x'), range=new Range();
        range.selectNodeContents(attr);
        var other=document.implementation.createHTMLDocument('other');
        other.adoptNode(attr);
        var clone=range.cloneRange(), fragment=range.cloneContents(), extracted=range.extractContents();
        range.deleteContents();
        range.startContainer===attr && clone.endContainer===attr && attr.ownerDocument===other &&
          fragment.ownerDocument===other && extracted.ownerDocument===other &&
          fragment.childNodes.length===0 && extracted.childNodes.length===0
    "#,
    );
}

#[test]
fn attribute_insertion_errors_leave_source_nodes_and_ranges_unchanged() {
    check(
        r#"
        var attr=document.createAttribute('x'), range=new Range(), child=document.getElementById('owner'), failures=0;
        range.selectNodeContents(attr);
        for(var operation of [function(){range.insertNode(child)},function(){range.surroundContents(child)},
          function(){range.insertNode(attr)}]){
          try{operation()}catch(error){if(error.name==='HierarchyRequestError')failures++}
        }
        var invalid=false;
        try{range.surroundContents(document)}catch(error){invalid=error.name==='InvalidNodeTypeError'}
        failures===3 && invalid && child.parentNode===document.body && range.startContainer===attr &&
          range.collapsed && range.startOffset===0
    "#,
    );
}

#[test]
fn selections_do_not_expose_a_document_placeholder_for_an_attr_root() {
    check(
        r#"
        var selection=getSelection(), range=new Range(), attr=document.createAttribute('x');
        range.selectNodeContents(document.body);selection.addRange(range);
        range.selectNodeContents(attr);
        var retained=selection.anchorNode===attr && selection.focusNode===attr &&
          selection.anchorOffset===0 && selection.focusOffset===0 && selection.toString()==='' &&
          !selection.containsNode(document.body,true);
        selection.collapseToEnd();
        var collapsed=selection.getRangeAt(0).startContainer===attr && selection.anchorNode===attr;
        selection.extend(document.body,0);
        var extended=selection.anchorNode===document.body && selection.focusNode===document.body && selection.isCollapsed;
        selection.removeAllRanges();selection.addRange(range);
        retained && collapsed && extended && selection.rangeCount===0
    "#,
    );
}

#[test]
fn surround_contents_performs_extraction_and_replacement_before_insertion_errors() {
    check(
        r#"
        var range=new Range(), attr=document.createAttribute('x'), owner=document.getElementById('owner');
        var wrapper=document.createElement('span');wrapper.append(document.createTextNode('removed'));
        range.selectNodeContents(attr);
        var first=false;
        try{range.surroundContents(wrapper)}catch(error){first=error.name==='HierarchyRequestError'}
        owner.textContent='extract me';range.selectNodeContents(owner);
        var second=false;
        try{range.surroundContents(attr)}catch(error){second=error.name==='HierarchyRequestError'}
        first && wrapper.childNodes.length===0 && second && owner.childNodes.length===0 && range.collapsed
    "#,
    );
}

#[test]
fn a_node_of_another_document_is_adopted_where_insertion_puts_it() {
    // surroundContents() selects newParent where it ended up after adoption, and
    // insertAdjacentElement() returns the inserted element itself.
    check(
        "var other = document.implementation.createHTMLDocument('');\
         var p = other.createElement('p'); p.textContent = 'old';\
         owner.textContent = 'abc';\
         var r = document.createRange(); r.setStart(owner.firstChild, 1); r.setEnd(owner.firstChild, 2);\
         r.surroundContents(p);\
         var q = other.createElement('q');\
         var back = owner.insertAdjacentElement('beforeend', q);\
         p.ownerDocument === document && p.parentNode === owner && p.textContent === 'b'\
           && r.startContainer === owner && r.startOffset === 1 && r.endOffset === 2\
           && back === q && q.parentNode === owner",
    );
}

#[test]
fn webidl_argument_counts_default_tojson_and_window_aliases() {
    check(
        "var e = []; for (var f of [() => new URLSearchParams().get(), () => URL.canParse(), () => document.createTextNode('x').substringData(1)]) {\
           try { f(); e.push('ok'); } catch (x) { e.push(x.name); } }\
         var j = new DOMRect(1, 2, NaN, 4).toJSON();\
         e.join() === 'TypeError,TypeError,TypeError'\
           && Object.keys(j).join() === 'x,y,width,height,top,right,bottom,left'\
           && Number.isNaN(j.left) && Number.isNaN(new DOMRect(1, 2, NaN, 4).right) && j.top === 2\
           && webkitURL === URL && SVGMatrix === DOMMatrix && SVGPoint === DOMPoint && SVGRect === DOMRect\
           && DOMMatrix.fromMatrix.length === 0 && Object.keys(new DOMPoint(1).toJSON()).join() === 'x,y,z,w'",
    );
}

#[test]
fn device_orientation_and_motion_events_are_constructible_without_sensors() {
    check(
        "var o = new DeviceOrientationEvent('deviceorientation', {alpha: 1, absolute: true});\
         var m = new DeviceMotionEvent('devicemotion', {acceleration: {x: 1}, rotationRate: {gamma: 2}, interval: 16});\
         var bad; try { new DeviceOrientationEvent('x', {beta: NaN}); } catch (e) { bad = e.name; }\
         var c = document.createEvent('devicemotionevent');\
         o.alpha === 1 && o.beta === null && o.absolute === true\
           && m.acceleration instanceof DeviceMotionEventAcceleration && m.acceleration.x === 1 && m.acceleration.y === null\
           && m.accelerationIncludingGravity === null && m.rotationRate.gamma === 2 && m.interval === 16\
           && bad === 'TypeError' && c instanceof DeviceMotionEvent && c.type === ''",
    );
}
