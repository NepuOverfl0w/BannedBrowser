//! The HTML parsing and insertion methods (HTML §8.5.2): `setHTML()`, `appendHTML()`,
//! `prependHTML()` and their Unsafe forms on Element and ShadowRoot; `beforeHTML()`,
//! `afterHTML()`, `replaceWithHTML()` and their Unsafe forms on Element and CharacterData
//! (the NonDocumentTypeChildNode mixin); and `Document.parseHTML()` /
//! `Document.parseHTMLUnsafe()`. The safe forms always sanitize (with the built-in safe
//! default unless options give a sanitizer, and never keeping script-capable markup); the
//! Unsafe ones sanitize only when given a sanitizer, and run scripts only with
//! `runScripts`. Sanitizing is in `sanitizer.rs`; the streaming methods are in `html_stream.rs`.

use bb_dom::{Document, Namespace, NodeData, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::op;
use crate::sanitizer::SanitizerInput;
use crate::trusted_types::{From, Input};

type R = JsResult<Value>;

/// Safe (sanitizes always, keeps no script) or Unsafe.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Safe,
    Unsafe,
}

/// Where the parsed nodes go.
#[derive(Clone, Copy)]
enum Position {
    /// Replace all children ("filter and set HTML").
    Set,
    Append,
    Prepend,
    Before,
    After,
    ReplaceWith,
}

/// The converted options dictionary: SetHTMLOptions (`sanitizer`, "default" when absent)
/// or SetHTMLUnsafeOptions (`runScripts`, `sanitizer`), members in WebIDL order.
pub(crate) struct Options {
    pub(crate) sanitizer: Option<SanitizerInput>,
    pub(crate) run_scripts: bool,
    /// They are a TrustedHTMLParserOptions object's (see `trusted_types.rs`).
    pub(crate) trusted: bool,
}

/// The options argument of a method: a TrustedHTMLParserOptions object, for an Unsafe one, or a
/// dictionary.
pub(crate) fn options_argument(vm: &mut Vm, v: &Value, mode: Mode) -> JsResult<Options> {
    match crate::trusted_types::parser_options(vm, v).filter(|_| mode == Mode::Unsafe) {
        Some(options) => Ok(options),
        None => convert_options(vm, v, mode),
    }
}

pub(crate) fn convert_options(vm: &mut Vm, v: &Value, mode: Mode) -> JsResult<Options> {
    if !matches!(v, Value::Object(_) | Value::Null | Value::Undefined) {
        return vm.type_error("the options must be a dictionary");
    }
    let run_scripts = match mode {
        Mode::Unsafe => {
            let r = dict_get(vm, v, "runScripts")?;
            vm.to_boolean(&r)
        }
        Mode::Safe => false,
    };
    let s = dict_get(vm, v, "sanitizer")?;
    let sanitizer =
        if s.is_undefined() { None } else { Some(crate::sanitizer::convert_input(vm, &s, true)?) };
    Ok(Options { sanitizer, run_scripts, trusted: false })
}

/// The element whose template contents `frag` is, if it is a template's contents.
fn template_host(d: &Document, frag: NodeId) -> Option<NodeId> {
    (0..d.len() as u32).map(NodeId).find(|&n| d.template_of(n) == Some(frag))
}

/// HTML §13.4 "parser context element" of an insertion target: an element is its own, a
/// shadow root's is its host, and template contents' is their template.
pub(crate) fn context_of(d: &Document, target: NodeId) -> Option<NodeId> {
    if d.element(target).is_some() {
        return Some(target);
    }
    if let Some(info) = d.shadow_info(target) {
        return Some(info.host);
    }
    template_host(d, target)
}

pub(crate) fn is_html_element(d: &Document, n: NodeId) -> bool {
    d.is_html(n, "html")
}

/// HTML §8.5.2 "parent for HTML insertion": the parent (None if there is none) when it is
/// an element other than a template, a shadow root or template contents.
pub(crate) fn parent_for_insertion(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Option<NodeRef>> {
    let kind = with_doc(vm, h, n.doc, |d| {
        let p = d.parent(n.id)?;
        let ok = if d.is_html(p, "template") {
            false
        } else {
            d.element(p).is_some()
                || (matches!(d.node(p).data, NodeData::DocumentFragment)
                    && (d.shadow_info(p).is_some() || template_host(d, p).is_some()))
        };
        Some((p, ok))
    })?;
    match kind {
        None => Ok(None),
        Some((p, true)) => Ok(Some(n.with(p))),
        Some(_) => throw(vm, "HierarchyRequestError", "the parent can't take HTML"),
    }
}

/// HTML §8.5.2 "parse HTML for insertion" and the fragment parsing algorithm steps: None
/// when a safe method's context is a script element.
fn parse_for_insertion(
    vm: &mut Vm,
    h: &Host,
    target: NodeRef,
    html: &str,
    options: &Options,
    mode: Mode,
) -> JsResult<Option<NodeRef>> {
    let context = with_doc(vm, h, target.doc, |d| context_of(d, target.id))?;
    // Template contents whose template is gone parse as a body's children would.
    let context = match context {
        Some(c) => target.with(c),
        None => target.with(with_doc_mut(vm, h, target.doc, |d| d.create_html_element("body"))?),
    };
    if mode == Mode::Safe {
        let script = with_doc(vm, h, context.doc, |d| {
            d.element(context.id)
                .is_some_and(|e| e.name == "script" && matches!(e.ns, Namespace::Html | Namespace::Svg))
        })?;
        if script {
            return Ok(None);
        }
    }
    let config = crate::sanitizer::config_from_options(vm, options.sanitizer.as_ref(), mode == Mode::Safe)?;
    let previous = h.ce.borrow_mut().parse_target.replace(target);
    let frag = crate::html::parse_fragment_for_insertion(
        vm,
        h,
        target.doc,
        context,
        html,
        options.run_scripts,
        config.as_ref(),
    );
    h.ce.borrow_mut().parse_target = previous;
    frag.map(Some)
}

/// The steps the methods share: given the node the method is on (`this`), and for append,
/// prepend and set the insertion target, parse and insert.
fn insert_html(
    vm: &mut Vm,
    h: &Host,
    this: NodeRef,
    target: NodeRef,
    pos: Position,
    html: &str,
    options: &Options,
    mode: Mode,
) -> JsResult<()> {
    crate::ce::with_reactions(vm, h, |vm| {
        match pos {
            // "Filter and set HTML".
            Position::Set => {
                if let Some(frag) = parse_for_insertion(vm, h, target, html, options, mode)? {
                    crate::tree::replace_all(vm, h, Some(frag), target)?;
                }
            }
            // "Filter and pre-insert HTML" into the target.
            Position::Append | Position::Prepend => {
                if with_doc(vm, h, target.doc, |d| is_html_element(d, target.id))? {
                    return throw(vm, "HierarchyRequestError", "the html element can't take HTML here");
                }
                let child = match pos {
                    Position::Prepend => {
                        with_doc(vm, h, target.doc, |d| d.first_child(target.id))?.map(|c| target.with(c))
                    }
                    _ => None,
                };
                if let Some(frag) = parse_for_insertion(vm, h, target, html, options, mode)? {
                    crate::tree::pre_insert(vm, h, frag, target, child)?;
                }
            }
            // Before, after or in place of `this`, in its parent.
            Position::Before | Position::After | Position::ReplaceWith => {
                let Some(parent) = parent_for_insertion(vm, h, this)? else { return Ok(()) };
                if with_doc(vm, h, parent.doc, |d| is_html_element(d, parent.id))? {
                    return throw(vm, "HierarchyRequestError", "the html element can't take HTML here");
                }
                let next = with_doc(vm, h, this.doc, |d| d.next_sibling(this.id))?.map(|c| this.with(c));
                let Some(frag) = parse_for_insertion(vm, h, parent, html, options, mode)? else {
                    return Ok(());
                };
                match pos {
                    Position::Before => {
                        crate::tree::pre_insert(vm, h, frag, parent, Some(this))?;
                    }
                    Position::After => {
                        crate::tree::pre_insert(vm, h, frag, parent, next)?;
                    }
                    _ => {
                        crate::tree::replace(vm, h, this, frag, parent)?;
                    }
                }
            }
        }
        Ok(())
    })
}

/// The arguments of a method on `this`, an `iface`: the markup and options, which for an Unsafe
/// method Trusted Types may have a say in (as `sink`).
fn arguments(
    vm: &mut Vm,
    c: &NativeCall,
    iface: C,
    mode: Mode,
    sink: &str,
) -> JsResult<(std::rc::Rc<Host>, NodeRef, String, Options)> {
    crate::idl::require(vm, c, 1)?;
    let html = Input::from(vm, &c.arg(0))?;
    let options = options_argument(vm, &c.arg(1), mode)?;
    let (h, n) = this_node(vm, &c.this, iface)?;
    let (html, options) = match mode {
        Mode::Safe => (html.text(), options),
        Mode::Unsafe => crate::trusted_types::compliant_input_in(vm, &h, n, &html, options, sink)?,
    };
    Ok((h, n, html, options))
}

/// A method on Element or ShadowRoot that inserts into it.
fn into_method(vm: &mut Vm, c: &NativeCall, iface: C, pos: Position, mode: Mode, sink: &str) -> R {
    let (h, n, html, options) = arguments(vm, c, iface, mode, sink)?;
    // HTML §8.5.2 "target for HTML insertion": a template's contents, else the node.
    let target = with_doc(vm, &h, n.doc, |d| d.template_of(n.id))?.map_or(n, |t| n.with(t));
    insert_html(vm, &h, n, target, pos, &html, &options, mode)?;
    Ok(Value::Undefined)
}

/// A NonDocumentTypeChildNode method (on Element or CharacterData).
fn beside_method(vm: &mut Vm, c: &NativeCall, iface: C, pos: Position, mode: Mode, sink: &str) -> R {
    let (h, n, html, options) = arguments(vm, c, iface, mode, sink)?;
    insert_html(vm, &h, n, n, pos, &html, &options, mode)?;
    Ok(Value::Undefined)
}

/// Element and ShadowRoot: setHTML, appendHTML, prependHTML and the Unsafe forms.
pub fn setup_into(vm: &mut Vm, proto: ObjRef, iface: C) {
    macro_rules! method {
        ($name:literal, $pos:expr, $mode:expr) => {
            if iface == C::ShadowRoot {
                op(vm, proto, $name, 1, |vm, c| {
                    into_method(vm, &c, C::ShadowRoot, $pos, $mode, concat!("ShadowRoot ", $name))
                });
            } else {
                op(vm, proto, $name, 1, |vm, c| {
                    into_method(vm, &c, C::Element, $pos, $mode, concat!("Element ", $name))
                });
            }
        };
    }
    method!("setHTML", Position::Set, Mode::Safe);
    method!("appendHTML", Position::Append, Mode::Safe);
    method!("prependHTML", Position::Prepend, Mode::Safe);
    method!("setHTMLUnsafe", Position::Set, Mode::Unsafe);
    method!("appendHTMLUnsafe", Position::Append, Mode::Unsafe);
    method!("prependHTMLUnsafe", Position::Prepend, Mode::Unsafe);
}

/// Element and CharacterData: beforeHTML, afterHTML, replaceWithHTML and the Unsafe forms.
pub fn setup_beside(vm: &mut Vm, proto: ObjRef, iface: C) {
    macro_rules! method {
        ($name:literal, $pos:expr, $mode:expr) => {
            if iface == C::CharacterData {
                op(vm, proto, $name, 1, |vm, c| {
                    beside_method(vm, &c, C::CharacterData, $pos, $mode, concat!("Node ", $name))
                });
            } else {
                op(vm, proto, $name, 1, |vm, c| {
                    beside_method(vm, &c, C::Element, $pos, $mode, concat!("Node ", $name))
                });
            }
        };
    }
    method!("beforeHTML", Position::Before, Mode::Safe);
    method!("afterHTML", Position::After, Mode::Safe);
    method!("replaceWithHTML", Position::ReplaceWith, Mode::Safe);
    method!("beforeHTMLUnsafe", Position::Before, Mode::Unsafe);
    method!("afterHTMLUnsafe", Position::After, Mode::Unsafe);
    method!("replaceWithHTMLUnsafe", Position::ReplaceWith, Mode::Unsafe);
}

/// `Document.parseHTML(html, options)` and `Document.parseHTMLUnsafe(html, options)`
/// (HTML §8.5.2): a new HTML document with no browsing context (scripts don't run),
/// declarative shadow roots allowed, sanitized as the options say.
fn parse_document(vm: &mut Vm, c: &NativeCall, mode: Mode) -> R {
    crate::idl::require(vm, c, 1)?;
    let html = Input::from(vm, &c.arg(0))?;
    let options = match crate::trusted_types::parser_options(vm, &c.arg(1)) {
        Some(options) if mode == Mode::Unsafe => options,
        // (There is no `runScripts` for these.)
        _ => convert_options(vm, &c.arg(1), Mode::Safe)?,
    };
    let h = host(vm)?;
    let (html, options) = match mode {
        Mode::Safe => (html.text(), options),
        Mode::Unsafe => {
            let sink = "Document parseHTMLUnsafe";
            crate::trusted_types::compliant_input(vm, &h, &html, options, sink, false, From::Author)?
        }
    };
    let config = crate::sanitizer::config_from_options(vm, options.sanitizer.as_ref(), mode == Mode::Safe)?;
    let mut doc = bb_html::parse_document_with_shadow_roots(&html);
    if let Some(config) = &config {
        crate::sanitizer::sanitize(&mut doc, Document::ROOT, config);
    }
    crate::xml::install_parsed_html(vm, &h, doc)
}

pub fn setup_document_statics(vm: &mut Vm, ctor: ObjRef) {
    op(vm, ctor, "parseHTML", 1, |vm, c| parse_document(vm, &c, Mode::Safe));
    op(vm, ctor, "parseHTMLUnsafe", 1, |vm, c| parse_document(vm, &c, Mode::Unsafe));
}
