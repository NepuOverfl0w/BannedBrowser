//! Focus from scripts (HTML §6.6): `focus()` and `blur()`, `document.activeElement` and
//! `ShadowRoot.activeElement` (retargeted), and the focus update steps' events (blur,
//! focusout, focus, focusin). The focused element is bb-dom's; the embedder hears about
//! changes scripts make ([`Host::focus_request`]) and tells the window about the user's.

use bb_dom::NodeId;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};
use std::rc::Rc;

use crate::class::C;
use crate::host::*;
use crate::idl::{attr, op};

type R = JsResult<Value>;

#[derive(Clone, Copy, Debug)]
pub struct FocusRequest {
    pub node: Option<NodeId>,
    pub prevent_scroll: bool,
}

fn request(h: &Host, node: Option<NodeId>, prevent_scroll: bool) {
    h.focus_request.set(Some(FocusRequest { node, prevent_scroll }));
}

/// §6.6.4 "focus update steps", simplified to the two elements: `blur` and `focusout` at the
/// old focused element, then `focus` and `focusin` at the new one (FocusEvents whose
/// relatedTarget is the other element).
pub fn update(vm: &mut Vm, h: &Host, doc: u32, old: Option<NodeId>, new: Option<NodeId>) -> JsResult<()> {
    if old == new {
        return Ok(());
    }
    // A focused child navigable is part of the old focus chain. Leaving its container
    // unfocuses the child (and nested children) before the parent's focus events.
    if doc == h.main() {
        if let Some(child) = old.and_then(|n| crate::frames::child_of(h, n)) {
            let realm = child.frames.borrow().realm;
            vm.try_in_realm(realm, |vm| {
                let old = child.docs.borrow()[child.main() as usize].focused();
                update(vm, &child, child.main(), old, None)?;
                request(&child, None, true);
                Ok::<_, Value>(())
            })
            .transpose()?;
        }
    }
    with_doc_mut(vm, h, doc, |d| d.set_focused(new))?;
    if doc == h.main() {
        crate::navigation::focus_changed(h);
    }
    h.mark_dirty();
    // HTML §6.6.4: focus in a child navigable makes its container the focused area
    // in the parent. The parent's listeners run in its own realm, not the child's.
    if doc == h.main() && new.is_some() {
        if let Some((parent, container)) = crate::frames::parent_of(h) {
            let realm = parent.frames.borrow().realm;
            vm.try_in_realm(realm, |vm| {
                let old = parent.docs.borrow()[parent.main() as usize].focused();
                update(vm, &parent, parent.main(), old, Some(container))?;
                request(&parent, Some(container), true);
                Ok::<_, Value>(())
            })
            .transpose()?;
        }
    }
    let wrap_n = |vm: &mut Vm, n: Option<NodeId>| match n {
        Some(id) => wrap(vm, h, NodeRef { doc, id }),
        None => Ok(Value::Null),
    };
    let (o, nw) = (wrap_n(vm, old)?, wrap_n(vm, new)?);
    let fire = |vm: &mut Vm, target: &Value, ty: &str, bubbles: bool, related: &Value| -> JsResult<()> {
        let e = crate::events::trusted_event(vm, h, C::FocusEvent, ty, bubbles, false);
        crate::events::set_field(vm, e, "relatedTarget", related.clone());
        crate::events::dispatch(vm, h, e, target.clone())?;
        Ok(())
    };
    if old.is_some() {
        fire(vm, &o, "blur", false, &nw)?;
        fire(vm, &o, "focusout", true, &nw)?;
    }
    // A blur listener may have moved focus elsewhere already.
    let now = with_doc(vm, h, doc, |d| d.focused())?;
    if new.is_some() && now == new {
        fire(vm, &nw, "focus", false, &o)?;
        fire(vm, &nw, "focusin", true, &o)?;
    }
    Ok(())
}

/// HTMLOrSVGElement.focus() (§6.6.5): the focusing steps for the element (its focus delegate
/// for a delegating shadow host).
fn focus(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    // WebIDL dictionary conversion happens before the focusing steps, including getters.
    let options = c.args.first().cloned().unwrap_or(Value::Undefined);
    let (prevent_scroll, visible) = if options.is_nullish() {
        (false, None)
    } else {
        let visible = vm.get_value_prop(&options, &Value::str("focusVisible"))?;
        let prevent = vm.get_value_prop(&options, &Value::str("preventScroll"))?;
        (vm.to_boolean(&prevent), (!matches!(visible, Value::Undefined)).then(|| vm.to_boolean(&visible)))
    };
    let (target, old, connected) =
        with_doc(vm, &h, n.doc, |d| (d.focus_target(n.id), d.focused(), d.is_connected(n.id)))?;
    let mut target = match target {
        Some(t) if connected && rendered(vm, &h, n.with(t))? => Some(t),
        _ => None,
    };
    // A label that can't take focus itself forwards it to its labeled control, as other
    // engines do (the "platform's label behavior" of HTML §4.10.4).
    if target.is_none() && connected {
        let control = with_doc(vm, &h, n.doc, |d| {
            if d.is_html(n.id, "label") {
                d.labeled_control(n.id).and_then(|c| d.focus_target(c))
            } else {
                None
            }
        })?;
        if let Some(c) = control {
            if rendered(vm, &h, n.with(c))? {
                target = Some(c);
            }
        }
    }
    let Some(t) = target else { return Ok(Value::Undefined) };
    update(vm, &h, n.doc, old, Some(t))?;
    if let Some(visible) = visible {
        with_doc_mut(vm, &h, n.doc, |d| d.set_focus_visible(visible))?;
        h.mark_dirty();
    }
    if n.doc == h.main() {
        // §6.6.5 step 5: the element is scrolled into view, unless it is in view already.
        if !prevent_scroll && with_doc(vm, &h, n.doc, |d| d.focused())? == Some(t) {
            crate::scroll::reveal(vm, &h, t)?;
        }
        request(&h, with_doc(vm, &h, h.main(), |d| d.focused())?, true);
    }
    Ok(Value::Undefined)
}

/// HTML §6.6.4 "focusing steps" for `n` run by the user agent's own algorithms (popovers):
/// its focus target, if it is a rendered focusable area.
pub fn focusing_steps(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let (target, old, connected) =
        with_doc(vm, h, n.doc, |d| (d.focus_target(n.id), d.focused(), d.is_connected(n.id)))?;
    let Some(t) = target else { return Ok(()) };
    if !connected || !rendered(vm, h, n.with(t))? {
        return Ok(());
    }
    update(vm, h, n.doc, old, Some(t))?;
    if n.doc == h.main() {
        request(h, with_doc(vm, h, h.main(), |d| d.focused())?, false);
    }
    Ok(())
}

/// The focusing steps for element `n`, which a fragment names, with the viewport as the
/// fallback target; sequential focus navigation goes on from it (HTML §7.4.6.4).
pub fn fragment_target(vm: &mut Vm, h: &Host, n: NodeId) -> JsResult<()> {
    let main = h.main();
    let (target, old) = with_doc(vm, h, main, |d| (d.focus_target(n), d.focused()))?;
    let target = match target {
        Some(t) if rendered(vm, h, NodeRef { doc: main, id: t })? => Some(t),
        _ => None,
    };
    if old != target {
        update(vm, h, main, old, target)?;
        request(h, with_doc(vm, h, main, |d| d.focused())?, true);
    }
    with_doc_mut(vm, h, main, |d| d.set_focus_start(Some(n)))
}

/// HTML §6.6.3 sequential focus navigation in window `h` (Tab, or Shift+Tab when not
/// `forward`): the next (or previous) element in the document's sequential focus navigation
/// order after the focused one gets focus; past the end, focus goes to the viewport.
pub fn sequential_navigation(vm: &mut Vm, h: &Host, forward: bool) -> JsResult<()> {
    let doc = h.main();
    let pairs = crate::popover::invoked(h);
    let (order, current, positions) = with_doc(vm, h, doc, |d| {
        let include = |n: NodeId| rendered_in(h, d, n);
        let popover_of = |n: NodeId| pairs.iter().find(|&&(i, _)| i == n).map(|&(_, p)| p);
        let invoked = |n: NodeId| pairs.iter().any(|&(_, p)| p == n);
        let order = d.sequential_focus_order(&include, &popover_of, &invoked);
        // Flat tree positions, to start from a focused element that isn't in the order.
        let mut positions = std::collections::HashMap::new();
        let mut stack = vec![bb_dom::Document::ROOT];
        while let Some(n) = stack.pop() {
            positions.insert(n, positions.len());
            stack.extend(d.flat_children(n).into_iter().rev());
        }
        (order, d.focused().or(d.focus_start()), positions)
    })?;
    let next = match current.and_then(|c| order.iter().position(|&x| x == c)) {
        Some(i) if forward => order.get(i + 1).copied(),
        Some(i) => i.checked_sub(1).and_then(|j| order.get(j).copied()),
        None => match current.and_then(|c| positions.get(&c).copied()) {
            // From an element outside the order: the next one after it in the flat tree.
            Some(pos) if forward => {
                order.iter().copied().find(|x| positions.get(x).is_some_and(|&p| p > pos))
            }
            Some(pos) => order.iter().rev().copied().find(|x| positions.get(x).is_some_and(|&p| p < pos)),
            None if forward => order.first().copied(),
            None => order.last().copied(),
        },
    };
    let old = with_doc(vm, h, doc, |d| d.focused())?;
    update(vm, h, doc, old, next)?;
    request(h, with_doc(vm, h, doc, |d| d.focused())?, false);
    if next.is_some() {
        with_doc_mut(vm, h, doc, |d| d.set_focus_visible(true))?;
    }
    Ok(())
}

/// A press of the primary pointer button at `target` in window `h` (the runner's input; the
/// browser does this itself): its nearest flat tree inclusive ancestor that is a click
/// focusable area takes focus, or else focus goes to the viewport (HTML §6.6.1 "click
/// focusable"; what a press focuses is the user agent's).
pub fn pointer_pressed(vm: &mut Vm, h: &Host, target: NodeId) -> JsResult<()> {
    let doc = h.main();
    let next = with_doc(vm, h, doc, |d| {
        let mut cur = Some(target);
        while let Some(x) = cur {
            if let Some(t) = d.focus_target(x) {
                if rendered_in(h, d, t) {
                    return Some(t);
                }
            }
            cur = d.flat_parent(x);
        }
        None
    })?;
    let old = with_doc(vm, h, doc, |d| d.focused())?;
    if next.is_some() && old == next {
        return Ok(());
    }
    update(vm, h, doc, old, next)?;
    request(h, with_doc(vm, h, doc, |d| d.focused())?, true);
    with_doc_mut(vm, h, doc, |d| d.set_focus_visible(false))?;
    Ok(())
}

/// blur() (§6.6.5): if the element is focused, focus moves to the viewport.
fn blur(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    // The element itself, or (a host with delegatesFocus) the focused element inside it.
    let (focused, ours) = with_doc(vm, &h, n.doc, |d| {
        let f = d.focused();
        let delegating =
            d.shadow_root(n.id).and_then(|r| d.shadow_info(r)).is_some_and(|i| i.delegates_focus);
        let ours = f == Some(n.id)
            || (delegating
                && d.shadow_root(n.id).is_some_and(|root| {
                    f.is_some_and(|f| d.is_shadow_including_inclusive_ancestor(root, f))
                }));
        (f, ours)
    })?;
    if !ours {
        return Ok(Value::Undefined);
    }
    update(vm, &h, n.doc, focused, None)?;
    if n.doc == h.main() {
        request(&h, None, true);
    }
    Ok(Value::Undefined)
}

pub fn setup_element(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "focus", 0, focus);
    op(vm, proto, "blur", 0, blur);
}

/// DocumentOrShadowRoot.activeElement (§6.6.6): the focused element retargeted against the
/// document or shadow root; for a document with nothing focused, its body (or document
/// element).
pub fn active_element(vm: &mut Vm, h: &Host, root: NodeRef) -> R {
    let (focused, is_doc, fallback) = with_doc(vm, h, root.doc, |d| {
        let is_doc = root.id == bb_dom::Document::ROOT;
        (d.focused(), is_doc, if is_doc { d.body().or_else(|| d.document_element()) } else { None })
    })?;
    let Some(f) = focused else { return wrap_opt(vm, h, fallback.map(|x| root.with(x))) };
    // Retarget against the root: the shadow host the focus is inside, up to this tree.
    let candidate = with_doc(vm, h, root.doc, |d| {
        let mut n = f;
        loop {
            let r = d.tree_root(n);
            if r == root.id {
                return Some(n);
            }
            match d.shadow_host(r) {
                Some(host) => n = host,
                None => return None,
            }
        }
    })?;
    match candidate {
        Some(x) => wrap(vm, h, root.with(x)),
        None if is_doc => wrap_opt(vm, h, fallback.map(|x| root.with(x))),
        None => Ok(Value::Null),
    }
}

/// The focused element was removed from the document: focus goes to the viewport, without
/// events (§6.6.4 "focus fixup rule").
pub fn removed(vm: &mut Vm, h: &Host, doc: u32) {
    let gone = with_doc(vm, h, doc, |d| d.focused().is_some_and(|f| !d.is_connected(f))).unwrap_or(false);
    if gone {
        let _ = with_doc_mut(vm, h, doc, |d| d.set_focused(None));
        if doc == h.main() {
            request(h, None, true);
        }
        h.mark_dirty();
    }
}

/// HTML §6.6.4 "focus fixup rule" for document `doc`: a focused element that is no longer
/// a focusable area (disconnected, disabled, inert or not being rendered) loses focus to
/// the viewport, with the blur events. Returns whether it did.
pub fn fixup(vm: &mut Vm, h: &Host, doc: u32) -> JsResult<bool> {
    let focused = with_doc(vm, h, doc, |document| document.focused())?;
    let Some(node) = focused else { return Ok(false) };
    let focusable =
        with_doc(vm, h, doc, |document| document.is_focusable(node) && document.is_connected(node))?;
    if focusable && rendered(vm, h, NodeRef { doc, id: node })? {
        return Ok(false);
    }
    update(vm, h, doc, focused, None)?;
    if doc == h.main() {
        request(h, None, true);
    }
    Ok(true)
}

/// HTML §6.6 moving steps: preserve focus synchronously; a moved focused area
/// which becomes inert, disabled or non-rendered is fixed up in a later task.
pub fn moved(vm: &mut Vm, h: &Host, doc: u32) -> JsResult<()> {
    let focused = with_doc_mut(vm, h, doc, |document| {
        document.refresh_focus_chain();
        document.focused()
    })?;
    if focused.is_none() {
        return Ok(());
    }
    let callback = bb_js::vm::realm::native_with(
        vm,
        "",
        0,
        |vm, call| {
            let doc = match crate::idl::callee_slots(vm, call.callee).first() {
                Some(Value::Number(doc)) => *doc as u32,
                _ => return Ok(Value::Undefined),
            };
            let h = host(vm)?;
            fixup(vm, &h, doc)?;
            Ok(Value::Undefined)
        },
        false,
        vec![Value::Number(doc as f64)],
    );
    h.tasks.borrow_mut().push_back(Task::Call(Value::Object(callback), Value::Undefined, vec![]));
    Ok(())
}

/// HTML §6.6.2: an inert or non-rendered element is not a focusable area.
fn rendered(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<bool> {
    with_doc(vm, h, n.doc, |d| rendered_in(h, d, n.id))
}

fn rendered_in(h: &Host, d: &bb_dom::Document, n: NodeId) -> bool {
    // (Inertness looks at the ancestors itself.)
    if d.is_inert(n) {
        return false;
    }
    let mut cur = Some(n);
    while let Some(x) = cur {
        if h.embedder
            .computed_style(d, x)
            .iter()
            .any(|(k, v)| (k == "display" && v == "none") || (x == n && k == "visibility" && v != "visible"))
        {
            return false;
        }
        cur = d.flat_parent(x);
    }
    true
}

/// HTML §6.6.7 "flush autofocus candidates": process once a focusable candidate is
/// available. An existing focus or fragment target consumes autofocus without stealing it.
pub fn autofocus(vm: &mut Vm, h: &Rc<Host>) -> JsResult<()> {
    // §6.6.7 step 3: the sandboxed automatic features browsing context flag.
    if h.autofocus_processed.get() || crate::sandbox::has(h, crate::sandbox::AUTOMATIC_FEATURES) {
        return Ok(());
    }
    let top = {
        let mut top = h.clone();
        while let Some((p, _)) = crate::frames::parent_of(&top) {
            top = p;
        }
        top
    };
    if top.docs.borrow()[top.main() as usize].focused().is_some()
        || top.docs.borrow()[top.main() as usize].target().is_some()
    {
        h.autofocus_processed.set(true);
        return Ok(());
    }
    let candidates = with_doc(vm, h, h.main(), |d| {
        d.shadow_including_descendants(bb_dom::Document::ROOT)
            .into_iter()
            .filter(|&n| d.attr(n, "autofocus").is_some() && d.is_connected(n))
            .filter_map(|n| d.focus_target(n))
            .collect::<Vec<_>>()
    })?;
    for n in candidates {
        if rendered(vm, h, NodeRef { doc: h.main(), id: n })? {
            h.autofocus_processed.set(true);
            let old = h.docs.borrow()[h.main() as usize].focused();
            update(vm, h, h.main(), old, Some(n))?;
            request(h, h.docs.borrow()[h.main() as usize].focused(), false);
            break;
        }
    }
    Ok(())
}

/// HTML §7.2.6.10.5 "potentially reset the focus": to the document's autofocus delegate, or
/// to its viewport.
pub fn reset(vm: &mut Vm, h: &Rc<Host>) -> JsResult<()> {
    let candidates = with_doc(vm, h, h.main(), |d| {
        d.descendants(bb_dom::Document::ROOT)
            .filter(|&n| d.attr(n, "autofocus").is_some())
            .filter_map(|n| d.focus_target(n))
            .collect::<Vec<_>>()
    })?;
    let mut target = None;
    for n in candidates {
        if rendered(vm, h, NodeRef { doc: h.main(), id: n })? {
            target = Some(n);
            break;
        }
    }
    let old = with_doc(vm, h, h.main(), |d| d.focused())?;
    if old == target {
        return Ok(());
    }
    update(vm, h, h.main(), old, target)?;
    request(h, with_doc(vm, h, h.main(), |d| d.focused())?, true);
    Ok(())
}

pub fn setup_document(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "activeElement",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            active_element(vm, &h, n)
        },
        None,
    );
}
