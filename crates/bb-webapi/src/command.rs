//! Invoker commands (HTML §4.10.6, the button element's `command` and `commandfor`
//! attributes): a button with a `commandfor` element fires a cancelable CommandEvent at it
//! when activated and then runs the built-in command (showing, hiding or toggling a popover);
//! a custom command (`--name`) only fires the event.

use bb_dom::{Document, NodeId};
use bb_js::vm::heap::ObjRef;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::*;
use crate::idl::attr;
use crate::popover::{check, hide, kind, show, Kind};

/// The command attribute's keywords this engine knows.
const KEYWORDS: &[&str] =
    &["toggle-popover", "show-popover", "hide-popover", "close", "request-close", "show-modal"];

/// The `command` attribute's state: a known keyword (lowercase), a custom command (`--…`,
/// kept as written), or None for the Unknown state.
fn command(d: &Document, n: NodeId) -> Option<String> {
    let v = d.attr(n, "command")?;
    if v.starts_with("--") {
        return Some(v.to_string());
    }
    let l = v.to_ascii_lowercase();
    KEYWORDS.contains(&l.as_str()).then_some(l)
}

/// The button's commandfor-associated element.
fn target(h: &Host, d: &Document, n: NodeRef) -> Option<NodeId> {
    crate::popover::attr_element(&h.command_targets.borrow(), d, n, "commandfor")
}

/// Whether button `n` has a form owner and isn't an explicit `type=button`: it submits or resets,
/// or (in the Auto state) does nothing, rather than run its command.
fn in_form(d: &Document, n: NodeId) -> bool {
    d.is_html(n, "button")
        && d.form_owner(n).is_some()
        && !d.attr(n, "type").is_some_and(|t| t.eq_ignore_ascii_case("button"))
}

/// The popover that button `n`'s command shows or hides, if it has such a command.
pub(crate) fn popover_target(h: &Host, d: &Document, n: NodeRef) -> Option<NodeId> {
    if !d.is_html(n.id, "button") || d.is_disabled(n.id) || in_form(d, n.id) {
        return None;
    }
    let command = d.attr(n.id, "command")?.to_ascii_lowercase();
    matches!(command.as_str(), "toggle-popover" | "show-popover" | "hide-popover").then(|| target(h, d, n))?
}

/// The button activation behavior's command steps for button `n` whose event's target was
/// `event_target`: with a `commandfor` element, the command; otherwise the popover target
/// attribute activation behavior.
pub fn activate(vm: &mut Vm, h: &Host, n: NodeRef, event_target: Option<NodeRef>) -> JsResult<()> {
    if with_doc(vm, h, n.doc, |d| in_form(d, n.id))? {
        return Ok(());
    }
    let info = with_doc(vm, h, n.doc, |d| {
        if !d.is_html(n.id, "button") || d.is_disabled(n.id) {
            return None;
        }
        let t = target(h, d, n)?;
        // Popover commands apply to any HTML element (acting on popovers); dialog commands
        // only to dialogs.
        let dialog_command =
            matches!(command(d, n.id).as_deref(), Some("close" | "request-close" | "show-modal"));
        let html = d.element(t).is_some_and(|e| e.ns == bb_dom::Namespace::Html)
            && (!dialog_command || d.is_html(t, "dialog"));
        Some((t, command(d, n.id), kind(d, t), html))
    })?;
    let Some((t, cmd, popover_kind, html)) = info else {
        return crate::popover::activate(vm, h, n, event_target);
    };
    // The Unknown state does nothing.
    let Some(cmd) = cmd else { return Ok(()) };
    let custom = cmd.starts_with("--");
    let is_popover = popover_kind != Kind::None;
    let popover_command = matches!(cmd.as_str(), "toggle-popover" | "show-popover" | "hide-popover");
    // A built-in command fires only at an element it applies to.
    if !custom && !html {
        return Ok(());
    }
    let target = n.with(t);
    let e = crate::events::trusted_event(vm, h, C::CommandEvent, "command", false, true);
    crate::events::set_field(vm, e, "command", js(&cmd));
    let src = wrap(vm, h, n)?;
    crate::events::set_field(vm, e, "source", src);
    let tv = wrap(vm, h, target)?;
    let proceed = crate::events::dispatch(vm, h, e, tv)?;
    if !proceed || custom || !with_doc(vm, h, n.doc, |d| d.is_connected(t))? {
        return Ok(());
    }
    // A dialog's command steps.
    if matches!(cmd.as_str(), "show-modal" | "close" | "request-close") {
        return crate::dialog::command(vm, h, target, &cmd, n);
    }
    if !(is_popover && popover_command) {
        return Ok(());
    }
    match cmd.as_str() {
        "hide-popover" => {
            if check(vm, h, target, true, false, None)? {
                hide(vm, h, target, true, true, false, None)?;
            }
        }
        "show-popover" => {
            if check(vm, h, target, false, false, None)? {
                show(vm, h, target, false, Some(n.id))?;
            }
        }
        _ => {
            if check(vm, h, target, false, false, None)? {
                show(vm, h, target, false, Some(n.id))?;
            } else if check(vm, h, target, true, false, None)? {
                hide(vm, h, target, true, true, false, None)?;
            }
        }
    }
    Ok(())
}

/// HTMLButtonElement's `command` and `commandForElement`.
pub fn setup_button(vm: &mut Vm, proto: ObjRef) {
    // command reflects, limited to the known keywords and custom commands ("" otherwise).
    attr(
        vm,
        proto,
        "command",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLButtonElement)?;
            Ok(js(&with_doc(vm, &h, n.doc, |d| command(d, n.id))?.unwrap_or_default()))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::HTMLButtonElement)?;
            crate::mutation::set_or_remove(vm, &h, n, "command", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "commandForElement",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLButtonElement)?;
            let t = with_doc(vm, &h, n.doc, |d| target(&h, d, n))?;
            wrap_opt(vm, &h, t.map(|t| n.with(t)))
        },
        Some(|vm, c| {
            // HTML §2.6.2 reflected Element: null removes the attribute; an element sets it
            // to the empty string and becomes the explicitly set attr-element.
            let v = c.arg(0);
            let (h, n) = this_node(vm, &c.this, C::HTMLButtonElement)?;
            if v.is_nullish() {
                crate::mutation::set_or_remove(vm, &h, n, "commandfor", None)?;
                h.command_targets.borrow_mut().remove(&n.pack());
                return Ok(Value::Undefined);
            }
            let is_element =
                matches!(vm.host_data(&v), Some((c, _)) if crate::class::implements(c, C::Element));
            let Some(t) = node_of(vm, &v).filter(|_| is_element) else {
                return vm.type_error("commandForElement must be an Element or null");
            };
            crate::mutation::set_or_remove(vm, &h, n, "commandfor", Some(""))?;
            h.command_targets.borrow_mut().insert(n.pack(), t.pack());
            Ok(Value::Undefined)
        }),
    );
}

/// Setting the `commandfor` content attribute clears the explicitly set element.
pub fn attribute_changed(h: &Host, n: NodeRef, local: &str) {
    if local == "commandfor" {
        h.command_targets.borrow_mut().remove(&n.pack());
    }
}
