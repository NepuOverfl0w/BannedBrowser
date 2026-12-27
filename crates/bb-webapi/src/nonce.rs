//! Cryptographic nonces (HTML §3.2.6.4): an element's `nonce` content attribute sets its
//! [[CryptographicNonce]] slot, which is what the IDL attribute and CSP see. In a document
//! with a header-delivered CSP the content attribute is emptied when the element is
//! inserted, so that CSS selectors can't read the nonce out.
//!
//! The slot is kept only for an element whose nonce differs from its content attribute.

use bb_dom::NodeId;
use bb_js::vm::heap::NativeCall;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::{js, rstr, this_node, with_doc, Host, NodeRef};

fn get(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    let v = of(vm, &h, n)?;
    Ok(js(&v))
}

/// `n`'s [[CryptographicNonce]].
pub(crate) fn of(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<String> {
    if let Some(v) = h.internals.borrow().nonces.get(&n.pack()) {
        return Ok(v.clone());
    }
    with_doc(vm, h, n.doc, |d| d.attr(n.id, "nonce").unwrap_or_default().to_string())
}

fn set(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let v = rstr(vm, &c.arg(0))?;
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    h.internals.borrow_mut().nonces.insert(n.pack(), v);
    Ok(Value::Undefined)
}

pub fn setup(vm: &mut Vm, proto: bb_js::vm::heap::ObjRef) {
    crate::idl::attr(vm, proto, "nonce", get, Some(set));
}

/// The attribute change steps: the slot is the attribute's value again.
pub fn attribute_changed(h: &Host, n: NodeRef) {
    h.internals.borrow_mut().nonces.remove(&n.pack());
}

/// The nonce of element `n` of window `h`'s document `d`, for an embedder that has the document.
pub fn of_element(h: &Host, d: &bb_dom::Document, n: bb_dom::NodeId) -> String {
    let hidden = h.internals.borrow().nonces.get(&NodeRef { doc: h.main(), id: n }.pack()).cloned();
    hidden.unwrap_or_else(|| d.attr(n, "nonce").unwrap_or_default().to_string())
}

/// The cloning steps: a copy has its original's nonce.
pub fn cloned(h: &Host, pairs: &[(NodeRef, NodeRef)]) {
    let nonces = &mut h.internals.borrow_mut().nonces;
    if nonces.is_empty() {
        return;
    }
    for (a, b) in pairs {
        if let Some(v) = nonces.get(&a.pack()).cloned() {
            nonces.insert(b.pack(), v);
        }
    }
}

/// [`connected`] for the nodes the document's parser made. It may also have given the `html`
/// and `body` elements attributes of a repeated tag ("if the attribute is not already
/// present … add", HTML §13.2.6.4.7), which mustn't be readable either.
pub fn parsed(vm: &mut Vm, h: &Host, nodes: &[NodeId]) -> JsResult<()> {
    if !h.integrity_policies.borrow().header_csp {
        return Ok(());
    }
    let roots = with_doc(vm, h, h.main(), |d| {
        let html = d.document_element();
        let body = html.into_iter().flat_map(|x| d.children(x)).find(|&x| d.is_html(x, "body"));
        html.into_iter().chain(body).filter(|x| !nodes.contains(x)).collect::<Vec<_>>()
    })?;
    connected(vm, h, &roots, false)?;
    connected(vm, h, nodes, false)
}

/// Whenever an element "becomes browsing-context connected" (of `nodes`, in the window's
/// document; with `descendants`, theirs too): its nonce is hidden.
pub fn connected(vm: &mut Vm, h: &Host, nodes: &[NodeId], descendants: bool) -> JsResult<()> {
    if !h.integrity_policies.borrow().header_csp {
        return Ok(());
    }
    let found: Vec<(NodeRef, String)> = with_doc(vm, h, h.main(), |d| {
        let has = |x: NodeId| {
            let v = d.attr(x, "nonce").filter(|v| !v.is_empty())?;
            Some((NodeRef { doc: h.main(), id: x }, v.to_string()))
        };
        nodes
            .iter()
            .filter(|&&n| d.is_connected(n))
            .flat_map(|&n| if descendants { d.shadow_including_descendants(n) } else { vec![n] })
            .filter_map(has)
            .collect()
    })?;
    for (n, attr) in found {
        let v = h.internals.borrow().nonces.get(&n.pack()).cloned().unwrap_or(attr);
        crate::mutation::set_or_remove(vm, h, n, "nonce", Some(""))?;
        h.internals.borrow_mut().nonces.insert(n.pack(), v);
    }
    Ok(())
}
