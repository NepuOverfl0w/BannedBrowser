//! Activation behavior for clicks scripts dispatch (`element.click()`, `dispatchEvent` of a
//! click MouseEvent): DOM §2.9 "dispatch" steps 5 (the activation target), 11 (legacy-pre-
//! activation behavior), 13 (legacy-canceled-activation behavior) and 14 (activation
//! behavior), with HTML's behaviors for checkboxes and radio buttons (§4.10.5.1.15–16), submit
//! and reset buttons (§4.10.6, §4.10.5.1.19–21), links (§4.6.4 "follow the hyperlink"),
//! labels (§4.10.4) and summaries (§4.11.2).
//!
//! The browser performs the default actions of the user's own (trusted) clicks itself, so
//! these run for untrusted clicks only.

use bb_dom::{InputType, NodeId};
use bb_js::{JsResult, Vm};

use crate::host::*;
use crate::navigation::Initiation;

/// What legacy-pre-activation changed, to undo if the click is canceled.
pub enum Saved {
    Nothing,
    /// A checkbox's old checkedness.
    Checkbox(bool),
    /// A radio button's old checkedness and the group member that was checked.
    Radio(bool, Option<NodeId>),
}

/// Whether element `n` of document `doc` has activation behavior.
pub fn has_activation(d: &bb_dom::Document, n: NodeId) -> bool {
    // HTML §4.10.5: an input element's activation behavior runs its type's input activation
    // behavior, so its type is the one it has when that runs. A hidden input, which isn't
    // interactive content, leaves a click to an enclosing label (§4.10.4).
    if d.is_html(n, "input") {
        return d.input_type(n) != InputType::Hidden;
    }
    crate::html::is_hyperlink(d, n) && crate::html::link_href(d, n).is_some()
        || d.is_html(n, "button")
        // A label with a labeled control (one without does nothing, so a button around it
        // stays the activation target).
        || d.is_html(n, "label") && d.labeled_control(n).is_some()
        || d.is_html(n, "summary") && d.parent(n).is_some_and(|p| d.is_html(p, "details"))
}

/// DOM §2.9 step 5: the target if it has activation behavior, else (for bubbling events) the
/// nearest ancestor that does.
pub fn target(vm: &mut Vm, h: &Host, t: NodeRef, bubbles: bool) -> JsResult<Option<NodeRef>> {
    with_doc(vm, h, t.doc, |d| {
        if has_activation(d, t.id) {
            return Some(t);
        }
        if !bubbles {
            return None;
        }
        d.ancestors(t.id).find(|&a| has_activation(d, a)).map(|a| t.with(a))
    })
}

/// Legacy-pre-activation behavior: a checkbox toggles, a radio button is checked.
pub fn pre(vm: &mut Vm, h: &Host, t: NodeRef) -> JsResult<Saved> {
    let kind = with_doc(vm, h, t.doc, |d| d.is_html(t.id, "input").then(|| d.input_type(t.id)))?;
    Ok(match kind {
        Some(InputType::Checkbox) => {
            let old = with_doc_mut(vm, h, t.doc, |d| {
                let old = d.checkedness(t.id);
                d.set_checkedness(t.id, !old);
                old
            })?;
            Saved::Checkbox(old)
        }
        Some(InputType::Radio) => with_doc_mut(vm, h, t.doc, |d| {
            let old = d.checkedness(t.id);
            let prev = d.radio_group(t.id).into_iter().find(|&r| r != t.id && d.checkedness(r));
            d.set_checkedness(t.id, true);
            Saved::Radio(old, prev)
        })?,
        _ => Saved::Nothing,
    })
}

/// Legacy-canceled-activation behavior: put the checkedness back.
pub fn canceled(vm: &mut Vm, h: &Host, t: NodeRef, saved: &Saved) -> JsResult<()> {
    match *saved {
        Saved::Checkbox(old) => with_doc_mut(vm, h, t.doc, |d| d.set_checkedness(t.id, old)),
        Saved::Radio(old, prev) => with_doc_mut(vm, h, t.doc, |d| {
            if !old {
                d.set_checkedness(t.id, false);
                if let Some(p) = prev {
                    d.set_checkedness(p, true);
                }
            }
        }),
        Saved::Nothing => Ok(()),
    }
}

fn connected(d: &bb_dom::Document, n: NodeId) -> bool {
    d.is_connected(n)
}

fn fire(vm: &mut Vm, h: &Host, t: NodeRef, ty: &str, cancelable: bool) -> JsResult<bool> {
    let e = crate::events::trusted_event(vm, h, crate::class::C::Event, ty, true, cancelable);
    // Only `input` is a composed UI event; HTML fires change and reset uncomposed.
    if ty != "input" {
        crate::events::uncomposed(vm, e);
    }
    let target = wrap(vm, h, t)?;
    crate::events::dispatch(vm, h, e, target)
}

/// Whether `n` is interactive content (HTML §3.2.5.2.7).
fn interactive(d: &bb_dom::Document, n: NodeId) -> bool {
    let Some(name) = d.element(n).filter(|e| e.ns == bb_dom::Namespace::Html).map(|e| e.name.as_str()) else {
        return false;
    };
    match name {
        "button" | "details" | "embed" | "iframe" | "label" | "select" | "textarea" => true,
        "a" => d.attr(n, "href").is_some(),
        "audio" | "video" => d.attr(n, "controls").is_some(),
        "img" => d.attr(n, "usemap").is_some(),
        "input" => d.input_type(n) != InputType::Hidden,
        _ => false,
    }
}

/// Activation behavior of `t` for an event whose target was `origin`.
pub fn activate(
    vm: &mut Vm,
    h: &Host,
    t: NodeRef,
    saved: &Saved,
    origin: Option<NodeRef>,
    trusted: bool,
) -> JsResult<()> {
    enum What {
        Changed,
        Submit(NodeId),
        Reset(NodeId),
        /// Its target, its link types and its `download` attribute.
        Link(String, String, Option<String>),
        Label,
        Summary(NodeId),
        Nothing,
    }
    let what = with_doc(vm, h, t.doc, |d| {
        let n = t.id;
        let is_input = d.is_html(n, "input");
        let ty = if is_input { Some(d.input_type(n)) } else { None };
        let button_type = d.is_html(n, "button").then(|| d.button_type(n));
        match (ty, button_type) {
            (Some(InputType::Checkbox), _) => What::Changed,
            (Some(InputType::Radio), _) => {
                if matches!(saved, Saved::Radio(false, _)) {
                    What::Changed
                } else {
                    What::Nothing
                }
            }
            (Some(InputType::Submit | InputType::Image), _) | (None, Some("submit")) if !d.is_disabled(n) => {
                d.form_owner(n).map_or(What::Nothing, What::Submit)
            }
            (Some(InputType::Reset), _) | (None, Some("reset")) if !d.is_disabled(n) => {
                d.form_owner(n).map_or(What::Nothing, What::Reset)
            }
            // HTML §4.6.4 "cannot navigate": only an `a` element may be disconnected.
            _ if crate::html::is_hyperlink(d, n) && d.is_html(n, "area") && !connected(d, n) => What::Nothing,
            // §4.6.4 "get an element's target".
            _ if crate::html::is_hyperlink(d, n) => {
                let base = || {
                    d.descendants(bb_dom::Document::ROOT)
                        .filter(|&x| d.is_html(x, "base"))
                        .find_map(|x| d.attr(x, "target"))
                };
                What::Link(
                    d.attr(n, "target").or_else(base).unwrap_or("").to_string(),
                    d.attr(n, "rel").unwrap_or("").to_string(),
                    d.attr(n, "download").map(str::to_string),
                )
            }
            // HTML §4.10.4: for events targeted at interactive content descendants of the
            // label (or their descendants) the label does nothing.
            _ if d.is_html(n, "label") => {
                let inside_interactive = origin.filter(|o| o.doc == t.doc).is_some_and(|o| {
                    std::iter::once(o.id)
                        .chain(d.ancestors(o.id))
                        .take_while(|&a| a != n)
                        .any(|a| interactive(d, a))
                });
                if inside_interactive {
                    What::Nothing
                } else {
                    What::Label
                }
            }
            _ if d.is_html(n, "summary") => d.parent(n).map_or(What::Nothing, What::Summary),
            _ => What::Nothing,
        }
    })?;
    match what {
        What::Changed => {
            // HTML §4.10.5.1.15: input then change, if the element is still connected.
            if with_doc(vm, h, t.doc, |d| connected(d, t.id))? {
                fire(vm, h, t, "input", false)?;
                fire(vm, h, t, "change", false)?;
            }
        }
        What::Submit(form) => {
            // HTML §4.10.21.3 "submit" from a submitter: the submit event, then the embedder
            // submits (only the window's document submits).
            if t.doc == h.main() {
                crate::forms::request_submit(vm, h, t.with(form), Some(t), trusted)?;
            }
        }
        What::Reset(form) => {
            if fire(vm, h, t.with(form), "reset", true)? {
                crate::forms::reset(vm, h, t.with(form))?;
            }
        }
        What::Link(target, rel, download) => {
            // §4.6.4 "follow the hyperlink". A fragment navigation is done at once.
            // TODO(HTML §4.6.5): "download the hyperlink"; it is followed like any other,
            // unless the sandboxed downloads browsing context flag stops the download.
            let window = crate::frames::doc_window(h, t.doc);
            if download.is_some()
                && window.as_ref().is_some_and(|w| crate::sandbox::has(w, crate::sandbox::DOWNLOADS))
            {
                h.console.borrow_mut().push("the sandbox blocked a download".into());
                return Ok(());
            }
            if let Some(w) = window {
                if let Some(u) = crate::html::link_url(vm, h, t)?.0 {
                    let by = Initiation { download, ..Initiation::by_element(t, trusted) };
                    crate::auxiliary::follow_hyperlink(vm, &w, u, &target, &rel, by);
                }
            }
        }
        What::Label => {
            // §4.10.4: the labeled control gets a click.
            // A disabled control gets no click (as for click(), HTML §6.5.3).
            let control = with_doc(vm, h, t.doc, |d| d.labeled_control(t.id).filter(|&c| !d.is_disabled(c)))?;
            // A label whose control is a non-interactive labelable element (meter, output,
            // progress, a form-associated custom element) gets that click back: like other
            // engines, a label's click doesn't run label activation again while it is going on.
            thread_local!(static ACTIVATING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
            if let Some(c) = control.filter(|_| !ACTIVATING.with(|a| a.get())) {
                // The user's clicks give it the focus as well, as in other engines.
                if trusted {
                    crate::focus::focusing_steps(vm, h, t.with(c))?;
                }
                ACTIVATING.with(|a| a.set(true));
                let r = crate::events::fire_synthetic_click(vm, h, t.with(c));
                ACTIVATING.with(|a| a.set(false));
                r?;
            }
        }
        What::Summary(details) => {
            let open = with_doc(vm, h, t.doc, |d| d.attr(details, "open").is_some())?;
            let el = t.with(details);
            crate::mutation::set_or_remove(vm, h, el, "open", if open { None } else { Some("") })?;
        }
        What::Nothing => {}
    }
    // HTML §6.12.3: a button's popover target attribute activation behavior (after its
    // form behavior: a submit button with a form owner has no popover target element).
    let button = with_doc(vm, h, t.doc, |d| d.is_html(t.id, "button") || d.is_html(t.id, "input"))?;
    if button {
        crate::command::activate(vm, h, t, origin)?;
    }
    Ok(())
}
