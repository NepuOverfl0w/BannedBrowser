//! The HTML streaming methods (HTML §8.5.3): `streamHTML()`, `streamAppendHTML()`,
//! `streamPrependHTML()` on Element and ShadowRoot, `streamBeforeHTML()`,
//! `streamAfterHTML()`, `streamReplaceWithHTML()` on Element and CharacterData, and their
//! Unsafe forms. Each returns a WritableStream; the strings written to it go to an HTML
//! fragment parser whose input stays open until the stream closes, and which inserts what
//! it parses straight into the target, sanitizing as it goes (HTML §13.2.6.1 "insert an
//! element at the adjusted insertion location" with an insertion target redirection map).
//!
//! The parser works on the target's document itself: for each run it is swapped into the
//! tree builder, as the document's own parser is (`loader.rs`), and the host's insertion
//! work (mutation records, custom element upgrades, slots, frames) runs for the nodes the
//! run created. Scripts parsed with `runScripts` run as they close; others never run.

use bb_dom::{Namespace, NodeId};
use bb_html::tree_builder::{InsertFilter, Pause, TreeBuilder};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::html_insert::{
    context_of, is_html_element, options_argument, parent_for_insertion, Mode, Options,
};
use crate::idl::op;

type R = JsResult<Value>;

/// A streaming method's fragment parser and what it inserts into.
pub struct StreamParser {
    tb: TreeBuilder,
    /// The target's document (the parser's document while it runs).
    doc: u32,
    /// The target parent and the reference child, as the stream began.
    target: NodeId,
    reference: Option<NodeId>,
    run_scripts: bool,
}

/// A stream's state, by id in `Host::html_streams`.
#[derive(Default)]
pub struct StreamSlot {
    /// None while the parser runs (it is taken out), and once it is done.
    parser: Option<Box<StreamParser>>,
    /// Input written while the parser was running, for that run to consume.
    pending: String,
    /// The stream closed: the input gets its "EOF" once `pending` is in.
    close: bool,
    /// HTML §13.2.4.5 "fragment parser running".
    running: bool,
    /// "Fragment parser abort requested".
    abort_requested: bool,
    /// The invalid reference child steps ran (they run once).
    invalid: bool,
    /// External defer and non-async module scripts the stream parsed (with `runScripts`):
    /// they run, in order, once it closes.
    deferred: Vec<NodeRef>,
    /// The scripts it parsed that aren't deferred: any still on its way is a pending
    /// parsing-blocking one.
    blocking: Vec<NodeRef>,
}

/// The kind of streaming method.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Set,
    Append,
    Prepend,
    Before,
    After,
    ReplaceWith,
}

fn slots(vm: &Vm, c: &NativeCall) -> (usize, ObjRef) {
    let s = crate::idl::callee_slots(vm, c.callee);
    let id = match s.first() {
        Some(Value::Number(n)) => *n as usize,
        _ => usize::MAX,
    };
    let state = match s.get(1) {
        Some(Value::Object(o)) => *o,
        _ => vm.realm.global,
    };
    (id, state)
}

/// The method steps: find the target and reference child, run "stream HTML", then remove
/// what the method replaces.
fn stream_method(vm: &mut Vm, c: &NativeCall, iface: C, kind: Kind, mode: Mode, sink: &str) -> R {
    let mut options = options_argument(vm, &c.arg(0), mode)?;
    let (h, n) = this_node(vm, &c.this, iface)?;
    if mode == Mode::Unsafe {
        options = crate::trusted_types::compliant_options_in(vm, &h, n.doc, options, sink)?;
    }
    let (target, reference) = match kind {
        Kind::Set | Kind::Append | Kind::Prepend => {
            // HTML §8.5.2 "target for HTML insertion": a template's contents, else the node.
            let target = with_doc(vm, &h, n.doc, |d| d.template_of(n.id))?.map_or(n, |t| n.with(t));
            if kind != Kind::Set && with_doc(vm, &h, target.doc, |d| is_html_element(d, target.id))? {
                return throw(vm, "HierarchyRequestError", "the html element can't take HTML here");
            }
            let reference = match kind {
                Kind::Prepend => with_doc(vm, &h, target.doc, |d| d.first_child(target.id))?,
                _ => None,
            };
            (target, reference)
        }
        Kind::Before | Kind::After | Kind::ReplaceWith => {
            // "Parent for HTML streaming".
            let parent = parent_for_insertion(vm, &h, n)?;
            let Some(parent) = parent else {
                return throw(vm, "HierarchyRequestError", "the node has no parent to take HTML");
            };
            if with_doc(vm, &h, parent.doc, |d| is_html_element(d, parent.id))? {
                return throw(vm, "HierarchyRequestError", "the html element can't take HTML here");
            }
            let reference = match kind {
                Kind::Before => Some(n.id),
                _ => with_doc(vm, &h, n.doc, |d| d.next_sibling(n.id))?,
            };
            (parent, reference)
        }
    };
    let stream = stream_html(vm, &h, target, reference, &options, mode)?;
    match kind {
        Kind::Set => crate::ce::with_reactions(vm, &h, |vm| crate::tree::replace_all(vm, &h, None, target))?,
        Kind::ReplaceWith => crate::ce::with_reactions(vm, &h, |vm| crate::tree::remove(vm, &h, n, false))?,
        _ => {}
    }
    Ok(stream)
}

/// HTML §8.5.3 "stream HTML".
fn stream_html(
    vm: &mut Vm,
    h: &Host,
    target: NodeRef,
    reference: Option<NodeId>,
    options: &Options,
    mode: Mode,
) -> R {
    // Template contents whose template is gone parse as a body's children would.
    let context = match with_doc(vm, h, target.doc, |d| context_of(d, target.id))? {
        Some(c) => c,
        None => with_doc_mut(vm, h, target.doc, |d| d.create_html_element("body"))?,
    };
    let script = with_doc(vm, h, target.doc, |d| {
        d.element(context)
            .is_some_and(|e| e.name == "script" && matches!(e.ns, Namespace::Html | Namespace::Svg))
    })?;
    if script {
        return throw(vm, "NotSupportedError", "HTML can't be streamed into a script element");
    }
    let config = crate::sanitizer::config_from_options(vm, options.sanitizer.as_ref(), mode == Mode::Safe)?;
    let mut tb = TreeBuilder::new("");
    tb.set_allow_declarative_shadow_roots(true);
    tb.set_scripting(target.doc == h.main() && crate::sandbox::scripting(h));
    tb.set_filter(config.map(|c| Box::new(crate::sanitizer::ParserFilter(c)) as Box<dyn InsertFilter>));
    {
        let Ok(mut docs) = h.docs.try_borrow_mut() else {
            return throw(vm, "InvalidStateError", "the document is busy");
        };
        let Some(d) = docs.get_mut(target.doc as usize) else {
            return throw(vm, "InvalidStateError", "the document is gone");
        };
        std::mem::swap(&mut tb.doc, d);
        tb.init_live_fragment(context, target.id, reference);
        std::mem::swap(&mut tb.doc, d);
    }
    let parser =
        StreamParser { tb, doc: target.doc, target: target.id, reference, run_scripts: options.run_scripts };
    let id = {
        let mut streams = h.html_streams.borrow_mut();
        streams.push(StreamSlot { parser: Some(Box::new(parser)), ..Default::default() });
        streams.len() - 1
    };
    let state = vm.new_object();
    let slots = vec![Value::Number(id as f64), Value::Object(state)];
    let write = realm::native_with(vm, "", 1, write, false, slots.clone());
    let close = realm::native_with(vm, "", 0, close, false, slots.clone());
    let abort = realm::native_with(vm, "", 1, abort, false, slots);
    let make = crate::streams::helper(vm, "writableSink")?;
    let stream = vm.call(
        &make,
        Value::Undefined,
        vec![Value::Object(write), Value::Object(close), Value::Object(abort)],
    )?;
    crate::idl::json_field(vm, state, "stream", stream.clone())?;
    Ok(stream)
}

/// The write algorithm (throwing rejects the write).
fn write(vm: &mut Vm, c: NativeCall) -> R {
    let (id, state) = slots(vm, &c);
    let h = host(vm)?;
    let chunk = match rstr(vm, &c.arg(0)) {
        Ok(s) => s,
        Err(e) => {
            abort_parser(vm, &h, id);
            return Err(e);
        }
    };
    // A reference child moved or removed before this chunk.
    if reference_gone(&h, id) {
        invalid_reference(vm, &h, id, state)?;
    }
    write_error(vm, state)?;
    if let Some(slot) = h.html_streams.borrow_mut().get_mut(id) {
        slot.pending.push_str(&chunk);
    }
    run(vm, &h, id, state)?;
    write_error(vm, state)?;
    Ok(Value::Undefined)
}

/// Rethrow the stream's write error, if it has one.
fn write_error(vm: &mut Vm, state: ObjRef) -> JsResult<()> {
    let e = vm.get(state, &PropKey::lit("error"))?;
    if e.is_undefined() {
        Ok(())
    } else {
        Err(e)
    }
}

/// The close algorithm: the "EOF" goes in, and the returned promise settles once the parser
/// stops (or rejects if the stream errors while closing).
fn close(vm: &mut Vm, c: NativeCall) -> R {
    let (id, state) = slots(vm, &c);
    let h = host(vm)?;
    let promise = vm.new_promise(None);
    crate::idl::json_field(vm, state, "closePromise", Value::Object(promise))?;
    if let Some(slot) = h.html_streams.borrow_mut().get_mut(id) {
        slot.close = true;
    }
    run(vm, &h, id, state)?;
    Ok(Value::Object(promise))
}

/// The abort algorithm.
fn abort(vm: &mut Vm, c: NativeCall) -> R {
    let (id, _) = slots(vm, &c);
    let h = host(vm)?;
    abort_parser(vm, &h, id);
    Ok(Value::Undefined)
}

/// Whether the stream's reference child is no longer a child of its target.
fn reference_gone(h: &Host, id: usize) -> bool {
    let streams = h.html_streams.borrow();
    let Some(p) = streams.get(id).and_then(|s| s.parser.as_ref()) else { return false };
    if streams[id].invalid {
        return false;
    }
    let Some(r) = p.reference else { return false };
    let Ok(docs) = h.docs.try_borrow() else { return false };
    docs.get(p.doc as usize).is_some_and(|d| d.parent(r) != Some(p.target))
}

/// The invalid reference child steps: the stream errors with a "HierarchyRequestError",
/// the close promise (if any) rejects, and the parser aborts.
fn invalid_reference(vm: &mut Vm, h: &Host, id: usize, state: ObjRef) -> JsResult<()> {
    {
        let mut streams = h.html_streams.borrow_mut();
        let Some(slot) = streams.get_mut(id) else { return Ok(()) };
        if slot.invalid {
            return Ok(());
        }
        slot.invalid = true;
    }
    let error = crate::exception::make(vm, "HierarchyRequestError", "the reference child moved away");
    crate::idl::json_field(vm, state, "error", error.clone())?;
    let stream = vm.get(state, &PropKey::lit("stream"))?;
    let error_writable = crate::streams::helper(vm, "errorWritable")?;
    vm.call(&error_writable, Value::Undefined, vec![stream, error.clone()])?;
    if let Value::Object(p) = vm.get(state, &PropKey::lit("closePromise"))? {
        vm.reject_promise(p, error);
        crate::idl::json_field(vm, state, "closePromise", Value::Undefined)?;
    }
    abort_parser(vm, h, id);
    Ok(())
}

/// HTML §13.2.6.5 "abort a fragment parser": deferred while it runs; its open scripts
/// never run, nor do its pending parsing-blocking ones, which no longer block rendering.
fn abort_parser(vm: &mut Vm, h: &Host, id: usize) {
    let mut blocking = Vec::new();
    let parser = {
        let mut streams = h.html_streams.borrow_mut();
        let Some(slot) = streams.get_mut(id) else { return };
        if slot.running {
            slot.abort_requested = true;
            None
        } else {
            slot.pending.clear();
            slot.deferred.clear();
            blocking.append(&mut slot.blocking);
            slot.parser.take()
        }
    };
    let Some(mut p) = parser else { return };
    for s in blocking {
        crate::loader::cancel_script(h, s);
    }
    let open = p.tb.abort();
    let doc = p.doc;
    let scripts: Vec<u64> = with_doc(vm, h, doc, |d| {
        open.into_iter().filter(|&n| d.is_html(n, "script")).map(|n| NodeRef { doc, id: n }.pack()).collect()
    })
    .unwrap_or_default();
    h.started_scripts.borrow_mut().extend(scripts);
}

/// HTML §13.2.6.5 "run a fragment parser": parse what has been written (and the "EOF" once
/// the stream closed), inserting into the target as it goes.
fn run(vm: &mut Vm, h: &Host, id: usize, state: ObjRef) -> JsResult<()> {
    {
        let mut streams = h.html_streams.borrow_mut();
        let Some(slot) = streams.get_mut(id) else { return Ok(()) };
        if slot.running || slot.parser.is_none() {
            return Ok(());
        }
        slot.running = true;
    }
    let r = run_steps(vm, h, id, state);
    let abort = {
        let mut streams = h.html_streams.borrow_mut();
        match streams.get_mut(id) {
            Some(slot) => {
                slot.running = false;
                std::mem::take(&mut slot.abort_requested)
            }
            None => false,
        }
    };
    if abort {
        abort_parser(vm, h, id);
    }
    r
}

fn run_steps(vm: &mut Vm, h: &Host, id: usize, state: ObjRef) -> JsResult<()> {
    loop {
        if h.html_streams.borrow().get(id).is_some_and(|s| s.abort_requested) {
            return Ok(());
        }
        let Some(mut p) = h.html_streams.borrow_mut().get_mut(id).and_then(|s| s.parser.take()) else {
            return Ok(());
        };
        {
            let mut streams = h.html_streams.borrow_mut();
            let slot = &mut streams[id];
            let input = std::mem::take(&mut slot.pending);
            p.tb.tokenizer_mut().append_input(&input);
            if slot.close {
                p.tb.tokenizer_mut().close_input();
            }
        }
        // The document may have gone with its window.
        if h.doc_realm.borrow().get(p.doc as usize).is_none_or(|&r| r == DEAD_REALM) {
            h.html_streams.borrow_mut()[id].parser = Some(p);
            abort_parser(vm, h, id);
            return Ok(());
        }
        // Earlier nodes of the window's document get their handlers and image requests
        // first; this run's are handled below, only for the ones that were inserted.
        if p.doc == h.main() {
            crate::loader::register_handlers(vm, h);
        }
        let (pause, before) = {
            let Ok(mut docs) = h.docs.try_borrow_mut() else {
                h.html_streams.borrow_mut()[id].parser = Some(p);
                return Ok(());
            };
            let d = &mut docs[p.doc as usize];
            let before = d.len();
            std::mem::swap(&mut p.tb.doc, d);
            let pause = p.tb.pump();
            std::mem::swap(&mut p.tb.doc, d);
            (pause, before)
        };
        let invalid = p.tb.take_invalid_reference();
        let merges = p.tb.take_text_merges();
        let (doc, run_scripts, target) = (p.doc, p.run_scripts, p.target);
        let stopped = p.tb.is_stopped();
        h.html_streams.borrow_mut()[id].parser = Some(p);
        parsed(vm, h, doc, target, before, run_scripts);
        text_merged(vm, h, doc, before, merges);
        if invalid {
            invalid_reference(vm, h, id, state)?;
            return Ok(());
        }
        match pause {
            Some(Pause::Script(s)) => {
                let s = NodeRef { doc, id: s };
                crate::loader::trust_parsed(vm, h, s);
                if run_scripts && doc == h.main() {
                    let deferred = with_doc(vm, h, doc, |d| {
                        let module =
                            d.attr(s.id, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("module"));
                        let is_async = d.attr(s.id, "async").is_some();
                        d.attr(s.id, "src").is_some()
                            && !is_async
                            && (module || d.attr(s.id, "defer").is_some())
                    })?;
                    if deferred {
                        h.html_streams.borrow_mut()[id].deferred.push(s);
                    } else {
                        vm.run_jobs();
                        h.html_streams.borrow_mut()[id].blocking.push(s);
                        crate::loader::script_inserted(vm, h, s);
                    }
                }
            }
            Some(Pause::NeedInput) => {
                // More was written meanwhile, or the stream closed: go on.
                let streams = h.html_streams.borrow();
                let slot = &streams[id];
                let open = slot.parser.as_ref().is_some_and(|p| p.tb.input_open());
                if slot.pending.is_empty() && !(slot.close && open) {
                    return Ok(());
                }
            }
            Some(_) => {}
            None if stopped => {
                // HTML §13.2.7 "the end", fragment case: the close promise resolves, and the
                // deferred scripts run in tasks after it (in order, one per task: they run as
                // script-inserted scripts that aren't async).
                let deferred = {
                    let mut streams = h.html_streams.borrow_mut();
                    streams[id].parser = None;
                    std::mem::take(&mut streams[id].deferred)
                };
                if let Value::Object(promise) = vm.get(state, &PropKey::lit("closePromise"))? {
                    vm.fulfill_promise(promise, Value::Undefined);
                    crate::idl::json_field(vm, state, "closePromise", Value::Undefined)?;
                }
                for s in deferred {
                    h.unforced_scripts.borrow_mut().insert(s.pack());
                    crate::loader::script_inserted(vm, h, s);
                }
                return Ok(());
            }
            None => return Ok(()),
        }
    }
}

/// The host's side of the nodes a run created (arena indices from `before`): scripts that
/// mustn't run are marked; the ones in `target`'s tree get their event handlers and image
/// requests; then mutation records, slots, details, frames, custom elements and form
/// owners, as for the document's parser.
fn parsed(vm: &mut Vm, h: &Host, doc: u32, target: NodeId, before: usize, run_scripts: bool) {
    let scripts: Vec<u64> = match h.docs.try_borrow() {
        Ok(docs) => docs.get(doc as usize).map_or_else(Vec::new, |d| {
            (before..d.len())
                .map(|i| NodeId(i as u32))
                .filter(|&x| d.is_html(x, "script"))
                .map(|x| NodeRef { doc, id: x }.pack())
                .collect()
        }),
        Err(_) => Vec::new(),
    };
    if !run_scripts {
        h.unforced_scripts.borrow_mut().extend(scripts.iter().copied());
        h.started_scripts.borrow_mut().extend(scripts);
    }
    h.mark_doc_dirty(doc);
    let mut placed = Vec::new();
    if doc == h.main() {
        // Event handler attributes and image requests, for the nodes that were inserted (not
        // ones the sanitizer removed, which were never in the tree, HTML §13.2.6.1).
        let end;
        (placed, end) = match h.docs.try_borrow() {
            Ok(docs) => {
                let d = &docs[doc as usize];
                let root = top(d, target);
                let placed =
                    (before..d.len()).map(|i| NodeId(i as u32)).filter(|&n| top(d, n) == root).collect();
                (placed, d.len())
            }
            Err(_) => (Vec::new(), before),
        };
        if h.scanned.get() as usize == before {
            h.scanned.set(end as u32);
        }
        if let Err(e) = crate::violation::parsed(vm, h, doc, &placed) {
            crate::events::report_exception(vm, e);
        }
        crate::image::parsed(vm, h, &placed);
        // As for nodes script inserts: links, refreshes and media elements start their work.
        crate::render_blocking::links_changed(h, &placed, crate::render_blocking::Changed::Parsed);
        crate::render_blocking::process_expects(h);
        crate::stylesheet::inserted(vm, h, &placed, false);
        crate::refresh::inserted(vm, h, &placed, false);
        crate::media::inserted(vm, h, doc, &placed, false);
        if let Err(e) = crate::text_track::inserted(vm, h, doc, &placed, false) {
            crate::events::report_exception(vm, e);
        }
    }
    crate::loader::parsed_records(vm, h, doc, before);
    crate::loader::parsed_slots(vm, h, doc, before);
    crate::details::parsed(vm, h, doc, before);
    crate::dialog::parsed(h, doc, before);
    if doc == h.main() {
        crate::loader::parsed_frames(vm, h, before);
    }
    crate::ce::parsed(vm, h, doc, before);
    if let Err(e) = crate::nonce::connected(vm, h, &placed, false) {
        crate::events::report_exception(vm, e);
    }
    crate::internals::forms_changed(vm, h, doc);
}

/// The root of `n`'s tree, going from shadow roots to their hosts.
fn top(d: &bb_dom::Document, n: NodeId) -> NodeId {
    let mut x = n;
    loop {
        x = match d.parent(x) {
            Some(p) => p,
            None => match d.shadow_info(x) {
                Some(info) => info.host,
                None => return x,
            },
        };
    }
}

/// "Replace data" records for the text nodes that existed before a run and had text
/// appended (HTML §13.2.6.1 "flush pending text" into an existing Text node): one per node,
/// with its data before the run.
fn text_merged(vm: &mut Vm, h: &Host, doc: u32, before: usize, merges: Vec<(NodeId, String)>) {
    let mut seen: Vec<NodeId> = Vec::new();
    for (node, old) in merges {
        if node.0 as usize >= before || seen.contains(&node) {
            continue;
        }
        seen.push(node);
        let rec = crate::mutation::Rec {
            kind: crate::mutation::Kind::CharacterData,
            target: NodeRef { doc, id: node },
            name: None,
            namespace: None,
            old: Some(old),
            added: Vec::new(),
            removed: Vec::new(),
            prev: None,
            next: None,
        };
        if let Err(e) = crate::mutation::queue_record(vm, h, rec) {
            crate::events::report_exception(vm, e);
        }
    }
}

/// Element and ShadowRoot: streamHTML, streamAppendHTML, streamPrependHTML and the Unsafe
/// forms.
pub fn setup_into(vm: &mut Vm, proto: ObjRef, iface: C) {
    macro_rules! method {
        ($name:literal, $kind:expr, $mode:expr) => {
            if iface == C::ShadowRoot {
                op(vm, proto, $name, 0, |vm, c| {
                    stream_method(vm, &c, C::ShadowRoot, $kind, $mode, concat!("ShadowRoot ", $name))
                });
            } else {
                op(vm, proto, $name, 0, |vm, c| {
                    stream_method(vm, &c, C::Element, $kind, $mode, concat!("Element ", $name))
                });
            }
        };
    }
    method!("streamHTML", Kind::Set, Mode::Safe);
    method!("streamAppendHTML", Kind::Append, Mode::Safe);
    method!("streamPrependHTML", Kind::Prepend, Mode::Safe);
    method!("streamHTMLUnsafe", Kind::Set, Mode::Unsafe);
    method!("streamAppendHTMLUnsafe", Kind::Append, Mode::Unsafe);
    method!("streamPrependHTMLUnsafe", Kind::Prepend, Mode::Unsafe);
}

/// Element and CharacterData: streamBeforeHTML, streamAfterHTML, streamReplaceWithHTML and
/// the Unsafe forms.
pub fn setup_beside(vm: &mut Vm, proto: ObjRef, iface: C) {
    macro_rules! method {
        ($name:literal, $kind:expr, $mode:expr) => {
            if iface == C::CharacterData {
                op(vm, proto, $name, 0, |vm, c| {
                    stream_method(vm, &c, C::CharacterData, $kind, $mode, concat!("Node ", $name))
                });
            } else {
                op(vm, proto, $name, 0, |vm, c| {
                    stream_method(vm, &c, C::Element, $kind, $mode, concat!("Node ", $name))
                });
            }
        };
    }
    method!("streamBeforeHTML", Kind::Before, Mode::Safe);
    method!("streamAfterHTML", Kind::After, Mode::Safe);
    method!("streamReplaceWithHTML", Kind::ReplaceWith, Mode::Safe);
    method!("streamBeforeHTMLUnsafe", Kind::Before, Mode::Unsafe);
    method!("streamAfterHTMLUnsafe", Kind::After, Mode::Unsafe);
    method!("streamReplaceWithHTMLUnsafe", Kind::ReplaceWith, Mode::Unsafe);
}
