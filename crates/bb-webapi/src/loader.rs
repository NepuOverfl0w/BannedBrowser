//! Loading a document with scripts (HTML §13.2 parsing with the scripting flag on, §4.12.1
//! script elements, §8.4.3 document.write, §13.2.7 "the end").
//!
//! The parser owns the document while it pumps; between pumps (when a `</script>` paused
//! it) the document is back in the window's slot of `Host::docs` for scripts to use. External
//! classic scripts are fetched in the background (`Embedder::background_scripts`): the parser
//! stops at the ones it must wait for and goes on in a task when they have come (`Loading`);
//! `defer` and module scripts wait for the end of parsing; `async` ones run as they arrive.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};

use bb_dom::{Document, NodeId};
use bb_html::tree_builder::Pause;
use bb_html::TreeBuilder;
use bb_js::vm::heap::NativeCall;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::*;
use crate::trusted_types::{compliant_in, Input, Type};

/// HTML §13.2.6.4.4: the script elements the parser created (nodes `from` on of document
/// `doc`) have "force async" false.
pub fn mark_parser_scripts(h: &Host, doc: u32, from: usize) {
    let scripts: Vec<u64> = {
        let Ok(docs) = h.docs.try_borrow() else { return };
        let Some(d) = docs.get(doc as usize) else { return };
        (from..d.len())
            .map(|i| NodeId(i as u32))
            .filter(|&x| d.is_html(x, "script"))
            .map(|x| NodeRef { doc, id: x }.pack())
            .collect()
    };
    h.unforced_scripts.borrow_mut().extend(scripts);
}

/// The script, link and style elements the parser created (nodes `from` on): only those are
/// implicitly render-blocking, and only their style sheets block its scripts (HTML §4.2.6,
/// §4.12.1).
fn mark_parser_made(h: &Host, from: usize) {
    let Ok(docs) = h.docs.try_borrow() else { return };
    let d = &docs[h.main() as usize];
    let made = (from..d.len()).map(|i| NodeId(i as u32));
    // (Not those in templates: the parser is done with them when it closes them.)
    let of_interest = |x| ["script", "link", "style"].iter().any(|t| d.is_html(x, t));
    h.loading.parser_made.borrow_mut().extend(made.filter(|&x| of_interest(x) && d.is_connected(x)));
}

/// Run the parser on the window's document until a script element closes (or until the tokenizer
/// passes `end`, for document.write).
fn pump(vm: &mut Vm, h: &Host, end: Option<usize>) -> Option<NodeId> {
    loop {
        let (r, before) = {
            let mut p = h.parser.try_borrow_mut().ok()?;
            let tb = p.as_mut()?;
            let mut docs = h.docs.try_borrow_mut().ok()?;
            let before = docs[h.main() as usize].len();
            let (disabled, defs) = {
                let r = h.ce.borrow();
                (
                    // The document's parser creates elements with its registry (the window's).
                    r.defs
                        .iter()
                        .filter(|d| d.registry == h.win_reg.get() && d.disable_shadow)
                        .map(|d| d.name.clone())
                        .collect(),
                    r.defs
                        .iter()
                        .filter(|d| d.registry == h.win_reg.get())
                        .map(|d| (d.name.clone(), d.local_name.clone()))
                        .collect(),
                )
            };
            tb.set_shadow_disabled_names(disabled);
            tb.set_custom_definitions(defs);
            std::mem::swap(&mut tb.doc, &mut docs[h.main() as usize]);
            let r = match end {
                Some(e) => tb.pump_until(e),
                None => tb.pump(),
            };
            std::mem::swap(&mut tb.doc, &mut docs[h.main() as usize]);
            h.dirty.set(true);
            (r, before)
        };
        mark_parser_scripts(h, h.main(), before);
        mark_parser_made(h, before);
        parsed_records(vm, h, h.main(), before);
        parsed_slots(vm, h, h.main(), before);
        crate::details::parsed(vm, h, h.main(), before);
        crate::dialog::parsed(h, h.main(), before);
        parsed_frames(vm, h, before);
        crate::render_blocking::process_expects(h);
        crate::ce::parsed(vm, h, h.main(), before);
        match r? {
            Pause::Script(s) => return Some(s),
            Pause::CustomElement { name, is, attrs } => {
                let el = construct_for_parser(vm, h, &name, is.as_deref(), &attrs);
                if let Ok(mut p) = h.parser.try_borrow_mut() {
                    if let Some(tb) = p.as_mut() {
                        tb.provide_element(el);
                    }
                }
            }
            // "insert an element at the adjusted insertion location": its reactions run now.
            Pause::Inserted(n) => {
                crate::ce::enter(h);
                crate::ce::inserted(vm, h, &[NodeRef { doc: h.main(), id: n }]);
                // It wasn't in the document yet when `register_handlers` came to it.
                if let Err(e) = crate::nonce::connected(vm, h, &[n], false) {
                    crate::events::report_exception(vm, e);
                }
                crate::ce::leave(vm, h);
            }
            // The document's input is never open.
            Pause::NeedInput => return None,
        }
    }
}

/// HTML §13.2.6.1 "create an element for a token" when it will execute script: a
/// microtask checkpoint (if no script is running), the element created with the
/// synchronous custom elements flag (its constructor runs, with document.write and friends
/// throwing), then the token's attributes appended, their reactions run.
fn construct_for_parser(
    vm: &mut Vm,
    h: &Host,
    name: &str,
    is: Option<&str>,
    attrs: &[(String, String)],
) -> Option<NodeId> {
    h.throw_on_dynamic_markup.set(h.throw_on_dynamic_markup.get() + 1);
    if vm.stack_empty() {
        vm.run_jobs();
    }
    crate::ce::enter(h);
    vm.terminated = false;
    vm.fuel = Some(crate::SCRIPT_FUEL);
    let el = match crate::ce::create(vm, h, h.main(), name, is, Some(h.win_reg.get())) {
        Ok(Some(v)) => node_of(vm, &v).filter(|n| n.doc == h.main()),
        Ok(None) => None,
        Err(e) => {
            if vm.terminated {
                log::warn!("the constructor of <{name}> ran too long and was stopped");
                vm.terminated = false;
            } else {
                crate::events::report_exception(vm, e);
            }
            None
        }
    };
    if let Some(n) = el {
        for (k, v) in attrs {
            if let Err(e) = crate::mutation::set_attr(vm, h, n, bb_dom::Namespace::None, None, k, v) {
                crate::events::report_exception(vm, e);
            }
        }
    }
    crate::ce::leave(vm, h);
    h.throw_on_dynamic_markup.set(h.throw_on_dynamic_markup.get().saturating_sub(1));
    register_handlers(vm, h);
    el.map(|n| n.id)
}

/// Slots see the nodes the parser inserted into shadow hosts and shadow trees (DOM §4.2.3
/// "insert" steps 7.4-7.5), as a constructor may have attached a shadow root before its
/// element's children were parsed.
pub(crate) fn parsed_slots(vm: &mut Vm, h: &Host, doc: u32, before: usize) {
    let parents: Vec<NodeId> = {
        let Ok(docs) = h.docs.try_borrow() else { return };
        let d = &docs[doc as usize];
        if !d.has_shadow_trees() {
            return;
        }
        let mut ps: Vec<NodeId> = (before..d.len()).filter_map(|i| d.parent(NodeId(i as u32))).collect();
        ps.sort_by_key(|p| p.0);
        ps.dedup();
        ps.retain(|&p| d.shadow_root(p).is_some() || d.containing_shadow_root(p).is_some());
        ps
    };
    for p in parents {
        crate::shadow::tree_changed(vm, h, NodeRef { doc, id: p });
    }
}

/// Frames for the iframes and frames the parser inserted (HTML §4.8.5).
pub(crate) fn parsed_frames(vm: &mut Vm, h: &Host, before: usize) {
    if !h.frames.borrow().nested {
        return;
    }
    let found: Vec<NodeId> = {
        let Ok(docs) = h.docs.try_borrow() else { return };
        let d = &docs[h.main() as usize];
        (before..d.len())
            .map(|i| NodeId(i as u32))
            .filter(|&x| d.is_html(x, "iframe") || d.is_html(x, "frame"))
            .collect()
    };
    if found.is_empty() {
        return;
    }
    let Ok(hr) = host(vm) else { return };
    if !std::ptr::eq(&*hr, h) {
        return;
    }
    // The parsed elements' `on…` attributes are their handlers before the containers'
    // insertion steps run: a srcless iframe fires `load` right away (HTML §4.8.5).
    register_handlers(vm, h);
    if let Err(e) = crate::frames::nodes_inserted(vm, &hr, &found) {
        crate::events::report_exception(vm, e);
    }
}

/// Mutation records for the nodes the parser inserted (HTML §13.2.6.1 "insert an element
/// at the adjusted insertion location" inserts each node as it is created, so each gets a
/// childList record on its parent). New nodes are the ones past `before` in the arena.
pub(crate) fn parsed_records(vm: &mut Vm, h: &Host, doc: u32, before: usize) {
    if !h.mo.borrow().any() {
        return;
    }
    let recs: Vec<(NodeId, NodeId, Option<NodeId>, Option<NodeId>)> = {
        let Ok(docs) = h.docs.try_borrow() else { return };
        let d = &docs[doc as usize];
        (before..d.len())
            .filter_map(|i| {
                let id = NodeId(i as u32);
                let p = d.parent(id)?;
                // Siblings as they were when it went in: earlier nodes before it; after it,
                // only nodes that were there already (foster parenting inserts before them).
                let prev = d.prev_sibling(id).filter(|x| x.0 < id.0);
                let next = d.next_sibling(id).filter(|x| (x.0 as usize) < before);
                Some((id, p, prev, next))
            })
            .collect()
    };
    let n = |id: NodeId| NodeRef { doc, id };
    for (id, p, prev, next) in recs {
        if let Err(e) =
            crate::mutation::tree_record(vm, h, n(p), vec![n(id)], Vec::new(), prev.map(n), next.map(n))
        {
            crate::events::report_exception(vm, e);
        }
    }
}

/// Where the load of a window's document is.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Stage {
    /// No parser is at work: the document is parsed (or never was).
    #[default]
    Idle,
    /// The parser has input to go through, up to its end.
    Parsing,
    /// A script-created parser takes what document.write inserts, until document.close.
    Open,
    /// HTML §13.2.7 "the end": the deferred scripts, then DOMContentLoaded.
    Ending,
}

/// The state of a window's document load. The parser doesn't hold up the event loop while a
/// script or a style sheet it needs is on its way (HTML §13.2.6.4.8 "spin the event loop"):
/// `advance` returns, and `Task::Parser` calls it again when what it waited for has come.
#[derive(Default)]
pub struct Loading {
    pub stage: Cell<Stage>,
    /// A script whose end tag was parsed, waiting for style sheets before it is prepared.
    unprepared: Cell<Option<NodeRef>>,
    /// The pending parsing-blocking script (HTML §4.12.1.1).
    blocking: Cell<Option<NodeRef>>,
    /// The parser's script nesting level (HTML §13.2.1).
    nesting: Cell<u32>,
    /// The insertion point while a parsing-blocking script is pending: after the text
    /// written so far, which isn't tokenized yet.
    write_point: Cell<usize>,
    /// Parsing-blocking and deferred scripts whose fetches were started.
    fetching: RefCell<HashSet<u64>>,
    /// HTML "the list of scripts that will execute in order as soon as possible": external
    /// scripts a script inserted with `async` false.
    in_order: RefCell<VecDeque<NodeRef>>,
    /// The script, link and style elements the document's parser made.
    pub parser_made: RefCell<HashSet<NodeId>>,
    /// `fire_load` was called and waits for the parser or for frames.
    pub(crate) load_waiting: Cell<bool>,
    /// A frame's window: its container's load event waits for the window's.
    pub container_waiting: Cell<bool>,
    /// The document is "completely loaded" (HTML §7.5.8): its load and pageshow events have
    /// fired, or it is an initial about:blank one.
    pub completed: Cell<bool>,
    /// The document's "page showing" (HTML §7.5.9): pageshow fired, and pagehide hasn't yet.
    pub page_showing: Cell<bool>,
    /// A `Task::Parser` is queued.
    queued: Cell<bool>,
    /// How many `Task::Parser`s ran: how often something the load waited for has come.
    pub steps: Cell<u64>,
}

impl Loading {
    /// Whether the document is still being parsed (or its deferred scripts still run).
    pub fn busy(&self) -> bool {
        matches!(self.stage.get(), Stage::Parsing | Stage::Ending)
    }
}

/// Whether script `s` is still on its way.
fn awaiting(h: &Host, s: NodeRef) -> bool {
    h.loading.fetching.borrow().contains(&s.pack())
        && h.prepared_scripts.borrow().get(&s.pack()).is_some_and(|p| p.blob_source.is_none())
}

/// Window `h`'s new document is an initial about:blank one, which is loaded at once, without
/// load or pageshow events (HTML §7.3.2.1 "create a new browsing context and document"). As in
/// other browsers it counts as showing: a closing window has its pagehide event.
pub fn load_initial(vm: &mut Vm, h: &Host) {
    load(vm, h, "");
    h.ready_state.set(ReadyState::Complete);
    h.loading.completed.set(true);
    h.loading.page_showing.set(true);
}

/// Something the document's load may be waiting for has come: go on in a task.
pub fn wake(h: &Host) {
    let l = &h.loading;
    if (l.stage.get() != Stage::Idle || l.load_waiting.get()) && !l.queued.replace(true) {
        h.tasks.borrow_mut().push_back(Task::Parser);
    }
}

/// The scripts and style sheets the parser waits for are taking too long: they fail.
pub fn give_up(h: &Host) {
    for s in h.loading.fetching.borrow().iter() {
        if let Some(p) = h.prepared_scripts.borrow_mut().get_mut(s) {
            p.blob_source.get_or_insert_with(|| Err("the fetch took too long".into()));
        }
    }
    h.links.borrow_mut().give_up();
    wake(h);
}

/// Parse `html` into the window's document, running its scripts; then the end of parsing (deferred
/// scripts, DOMContentLoaded). When a script or style sheet is waited for, the rest happens
/// in tasks: `Loading::busy` says whether it is done. The load event is the embedder's to
/// fire, once subresources are in (`fire_load`).
pub fn load(vm: &mut Vm, h: &Host, html: &str) {
    let mut tb = TreeBuilder::new(html);
    tb.set_scripting(crate::sandbox::scripting(h));
    tb.set_allow_declarative_shadow_roots(true);
    *h.parser.borrow_mut() = Some(Box::new(tb));
    h.ready_state.set(ReadyState::Loading);
    h.loading.stage.set(Stage::Parsing);
    advance(vm, h);
}

/// Run `Task::Parser`.
pub fn run_parser_task(vm: &mut Vm, h: &Host) {
    h.loading.queued.set(false);
    h.loading.steps.set(h.loading.steps.get() + 1);
    advance(vm, h);
}

/// Take the document's load as far as it goes without waiting.
fn advance(vm: &mut Vm, h: &Host) {
    let l = &h.loading;
    loop {
        match l.stage.get() {
            Stage::Idle => break,
            stage @ (Stage::Parsing | Stage::Open) => {
                if let Some(s) = l.blocking.get() {
                    if awaiting(h, s) || !h.links.borrow().blocking.is_empty() {
                        return;
                    }
                    l.blocking.set(None);
                    nested(h, || execute_element(vm, h, s));
                    continue;
                }
                if let Some(s) = l.unprepared.get() {
                    if !h.links.borrow().blocking.is_empty() {
                        return;
                    }
                    l.unprepared.set(None);
                    nested(h, || prepare_script(vm, h, s, true));
                    continue;
                }
                // An open document's parser stops at the end of what was written.
                let end = match (stage, h.parser.borrow().as_ref()) {
                    (Stage::Open, Some(p)) => Some(p.input_end()),
                    _ => None,
                };
                if let Some(script) = pump(vm, h, end) {
                    register_handlers(vm, h);
                    // HTML §13.2.6.4.8 a "script" end tag: a microtask checkpoint first (the
                    // JavaScript execution context stack is empty here).
                    vm.run_jobs();
                    l.unprepared.set(Some(NodeRef { doc: h.main(), id: script }));
                    continue;
                }
                register_handlers(vm, h);
                if stage == Stage::Open {
                    return;
                }
                *h.parser.borrow_mut() = None;
                l.stage.set(Stage::Ending);
                // Navigation Timing: the document load timing info's DOM interactive time,
                // then its DOMContentLoaded event's start and end (HTML §13.2.7 steps 3
                // and 6).
                crate::perf::mark(h, crate::perf::Mark::DomInteractive, None);
                h.ready_state.set(ReadyState::Interactive);
                crate::render_blocking::process_expects(h);
                let _ = fire_ready_state_change(vm, h);
            }
            Stage::Ending => {
                let next = h.deferred.borrow().first().copied();
                if let Some(s) = next {
                    if awaiting(h, s) || !h.links.borrow().blocking.is_empty() {
                        return;
                    }
                    h.deferred.borrow_mut().remove(0);
                    execute_element(vm, h, s);
                    continue;
                }
                l.stage.set(Stage::Idle);
                content_loaded(vm, h);
            }
        }
    }
    if l.load_waiting.replace(false) {
        fire_load(vm, h);
    }
}

/// Run `f`, which runs a script the parser came to, one script nesting level deeper.
fn nested(h: &Host, f: impl FnOnce()) {
    let n = h.loading.nesting.get();
    h.loading.nesting.set(n + 1);
    f();
    h.loading.nesting.set(n);
}

/// HTML §13.2.7 "the end" step 6: DOMContentLoaded.
fn content_loaded(vm: &mut Vm, h: &Host) {
    crate::scroll::land(vm, h, false);
    if let Ok(doc) = wrap(vm, h, NodeRef { doc: h.main(), id: Document::ROOT }) {
        crate::perf::mark(h, crate::perf::Mark::DomContentLoadedStart, None);
        if let Err(e) = crate::events::fire(vm, h, doc, "DOMContentLoaded", true, false) {
            crate::events::report_exception(vm, e);
        }
        crate::perf::mark(h, crate::perf::Mark::DomContentLoadedEnd, None);
    }
    vm.run_jobs();
    if let Ok(host) = host(vm) {
        if let Err(e) = crate::focus::autofocus(vm, &host) {
            crate::events::report_exception(vm, e);
        }
    }
}

/// The rest of "the end": readyState "complete" and the window's load event.
pub fn fire_load(vm: &mut Vm, h: &Host) {
    // The parser is still at work, or a child navigable's document still loads: both delay
    // the load event (HTML §13.2.7 step 8, §4.8.5). And a document whose navigable is on its
    // way elsewhere is aborted, so it has no load event (HTML §7.4.2.2 "navigate"); here it goes
    // on loading, in case no other document comes (a download, a 204 response).
    if h.loading.busy() || crate::frames::loading_children(h) || crate::script_url::superseded(h) {
        h.loading.load_waiting.set(true);
        return;
    }
    // HTML §4.2.6: style elements' load events come first; those whose @imports are still
    // loading delay the load event, like links.
    if let Err(e) = crate::cssom::fire_style_loads(vm, h) {
        crate::events::report_exception(vm, e);
    }
    // Images, style sheets and fonts still loading delay the load event; the last one fires it.
    if crate::image::hold_load(h) || crate::stylesheet::hold_load(h) || crate::fonts::hold_load(h) {
        return;
    }
    // HTML §4.12.1.1: a script element whose fetch is in progress delays the load event.
    if h.script_fetches.get() > 0 {
        h.scripts_load_waiting.set(true);
        return;
    }
    crate::scroll::land(vm, h, true);
    // HTML §13.2.7 step 9: DOM complete, then the load event's start and end; the
    // navigation timing entry then goes to observers (Navigation Timing §7.3).
    crate::perf::mark(h, crate::perf::Mark::DomComplete, None);
    h.ready_state.set(ReadyState::Complete);
    let _ = fire_ready_state_change(vm, h);
    if h.window.get().is_some() {
        // Handlers of the event can start transitions from the styles that the page has now.
        if !crate::render_blocking::blocked(h) {
            crate::animation::flush(vm, h);
        }
        crate::perf::mark(h, crate::perf::Mark::LoadStart, None);
        crate::events::fire_at_window(vm, h, "load");
        crate::perf::mark(h, crate::perf::Mark::LoadEnd, None);
        // (A document that document.open() loaded once more is showing already.)
        if !h.frames.borrow().destroyed && !h.loading.page_showing.replace(true) {
            vm.run_jobs();
            crate::events::fire_page_transition(vm, h, "pageshow");
        }
    }
    h.loading.completed.set(true);
    vm.run_jobs();
    crate::refresh::loaded(h);
    crate::perf::navigation_done(vm, h);
    if h.loading.container_waiting.replace(false) {
        crate::frames::child_loaded(vm, h);
    }
}

fn fire_ready_state_change(vm: &mut Vm, h: &Host) -> JsResult<()> {
    let doc = wrap(vm, h, NodeRef { doc: h.main(), id: Document::ROOT })?;
    crate::events::fire(vm, h, doc, "readystatechange", false, false)?;
    Ok(())
}

/// Register `on…` content attributes of elements added to the window's document since last time.
pub fn register_handlers(vm: &mut Vm, h: &Host) {
    let (from, to) = (h.scanned.get(), h.docs.borrow().get(h.main() as usize).map_or(0, |d| d.len() as u32));
    if to <= from {
        return;
    }
    h.scanned.set(to);
    let parsed: Vec<NodeId> = (from..to).map(NodeId).collect();
    let main = h.main();
    if let Err(e) = crate::violation::parsed(vm, h, main, &parsed) {
        crate::events::report_exception(vm, e);
    }
    if let Err(e) = crate::nonce::parsed(vm, h, &parsed) {
        crate::events::report_exception(vm, e);
    }
    crate::render_blocking::links_changed(h, &parsed, crate::render_blocking::Changed::Parsed);
    crate::image::parsed(vm, h, &parsed);
    crate::stylesheet::inserted(vm, h, &parsed, false);
    if let Err(e) = crate::cssom::parsed_styles(vm, h, &parsed) {
        crate::events::report_exception(vm, e);
    }
    crate::refresh::inserted(vm, h, &parsed, false);
    crate::media::inserted(vm, h, h.main(), &parsed, false);
    if let Err(e) = crate::text_track::inserted(vm, h, h.main(), &parsed, false) {
        crate::events::report_exception(vm, e);
    }
}

/// What a script element's type says to do (HTML §4.12.1.1 "prepare the script element"
/// steps 8–12).
#[derive(Clone, Copy, PartialEq)]
enum ScriptType {
    Classic,
    Module,
    ImportMap,
    None,
}

/// HTML §4.12.1.1: script preparation snapshots source selection, type and base.
/// Blob bytes are resolved now; deferred network sources retain their URL.
pub struct PreparedScript {
    ty: ScriptType,
    url: Option<Result<bb_url::Url, String>>,
    text: String,
    base: bb_url::Url,
    options: Options,
    blob_source: Option<Result<String, String>>,
}

/// The parts of a script's fetch options (HTML §8.1.4.1) that policies look at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub nonce: String,
    pub parser_inserted: bool,
    /// The request's integrity metadata.
    pub integrity: String,
}

/// Prepared script `s`'s fetch options.
pub(crate) fn script_options(h: &Host, s: NodeRef) -> Options {
    h.prepared_scripts.borrow().get(&s.pack()).map(|p| p.options.clone()).unwrap_or_default()
}

/// Prepared script `s`'s integrity metadata.
pub(crate) fn script_integrity(h: &Host, s: NodeRef) -> String {
    script_options(h, s).integrity
}

/// Fetch a script through the local Blob store or the embedder's transport.
/// A resolved Blob source is decoded without consulting author-patched APIs.
pub(crate) fn fetch_script_source(
    vm: &mut Vm,
    h: &Host,
    url: &bb_url::Url,
    module: bool,
    fallback: &'static encoding_rs::Encoding,
    element: Option<NodeRef>,
    options: &Options,
) -> Result<String, String> {
    if url.scheme() != "blob" {
        return fetch_with_timing(vm, h, url, element, options);
    }
    policies_allow(vm, h, url, element, options)?;
    let integrity = &options.integrity;
    let entry = crate::blob::resolve_url(h, url);
    let Some((bytes, content_type, _)) = crate::blob::blob_data(vm, &entry) else {
        return Err("the blob URL isn't registered".into());
    };
    // (A blob: URL's response has no signature.)
    if !crate::integrity::allows(integrity, &bytes, false) || crate::integrity::needs_check(&[], integrity) {
        return Err(crate::integrity::FAILED.into());
    }
    if module {
        return Ok(encoding_rs::UTF_8.decode_with_bom_removal(&bytes).0.into_owned());
    }
    let encoding = encoding_rs::Encoding::for_bom(&bytes)
        .map(|(encoding, _)| encoding)
        .or_else(|| {
            crate::multipart::parameters(&content_type).and_then(|(_, parameters)| {
                parameters
                    .into_iter()
                    .find(|(name, _)| name == "charset")
                    .and_then(|(_, label)| encoding_rs::Encoding::for_label(label.as_bytes()))
            })
        })
        .unwrap_or(fallback);
    Ok(encoding.decode_with_bom_removal(&bytes).0.into_owned())
}

/// Fetch §4.1 main fetch, as in `net::start`: whether the page's policies let script `element`,
/// or without one an imported module, come from `url`. (Modules' requests are CORS ones; an
/// imported module's destination is its type's.)
fn policies_allow(
    vm: &mut Vm,
    h: &Host,
    url: &bb_url::Url,
    element: Option<NodeRef>,
    options: &Options,
) -> Result<(), String> {
    let cors = element.is_none_or(|s| cors_state(vm, h, s).is_some());
    let destination = script_destination(vm, element.is_some());
    if refused(vm, h, url, &options.request(url, destination, false)) {
        return Err(crate::violation::BLOCKED.into());
    }
    if crate::integrity_policy::blocked(vm, h, url, destination, cors, &options.integrity) {
        return Err(crate::integrity_policy::BLOCKED.into());
    }
    Ok(())
}

impl Options {
    fn request<'a>(
        &'a self,
        url: &'a bb_url::Url,
        destination: &'a str,
        redirected: bool,
    ) -> crate::csp::Request<'a> {
        crate::csp::Request {
            url,
            destination,
            nonce: &self.nonce,
            integrity: &self.integrity,
            parser_inserted: self.parser_inserted,
            redirected,
        }
    }
}

/// Whether a policy refuses a script's request (`first`: its URL before redirects): the window's
/// or worker's, or its creator's for what is in the graph of a worker's own script.
fn refused(vm: &mut Vm, h: &Host, first: &bb_url::Url, request: &crate::csp::Request) -> bool {
    if let Some(creator) = &h.csp.borrow().creator {
        let own = Some(request.destination).filter(|d| *d != "script");
        return creator.refuses(first, request.url, own, request.redirected);
    }
    crate::violation::blocks_request(vm, h, first, request)
}

fn script_destination(vm: &Vm, element: bool) -> &'static str {
    match (element, vm.module_request_type.as_str()) {
        (false, "json") => "json",
        (false, "css") => "style",
        (false, "text" | "bytes") => "text",
        _ => "script",
    }
}

/// Fetch a script through the embedder, with its resource timing entry (Resource Timing
/// §4.6: initiator type "script"; without the embedder's response, a 200 response of the
/// source's bytes stands for it).
fn fetch_with_timing(
    vm: &mut Vm,
    h: &Host,
    url: &bb_url::Url,
    element: Option<NodeRef>,
    options: &Options,
) -> Result<String, String> {
    policies_allow(vm, h, url, element, options)?;
    let integrity = options.integrity.as_str();
    // HTML §4.6.7: a matching preload's response is consumed (no entry of its own), as
    // `net::start` does for fetches in the event loop.
    if let Some(s) = element.filter(|_| matches!(url.scheme(), "http" | "https")) {
        // A classic script's request (HTML §4.12.1.1: no-cors without `crossorigin`).
        let mode = with_doc(vm, h, s.doc, |d| {
            (script_type(d, s.id) == ScriptType::Classic).then(|| match d.attr(s.id, "crossorigin") {
                None => ("no-cors", "include"),
                Some(v) if v.eq_ignore_ascii_case("use-credentials") => ("cors", "include"),
                Some(_) => ("cors", "same-origin"),
            })
        })
        .ok()
        .flatten();
        if let Some((mode, credentials)) = mode {
            let key = crate::preload::key(url, "script", mode, credentials);
            if let Some(r) = crate::preload::take_now(vm, h, &key, integrity) {
                return r.and_then(|r| response_source(vm, h, s, &r));
            }
        }
    }
    let id = h.next_fetch.get();
    h.next_fetch.set(id + 1);
    let origin = crate::frames::origin(h).serialize();
    crate::perf::begin_resource(h, id, url, "script", origin.clone());
    if element.is_some_and(|s| render_blocking(vm, h, s)) {
        crate::perf::set_render_blocking(h, id);
    }
    let result = h.embedder.fetch_script_response(url);
    let same_origin = url.origin().serialize() == origin;
    match &result {
        Ok((source, response)) => {
            let stand_in;
            let response = match response {
                Some(r) => r,
                None => {
                    stand_in = crate::net::HttpResponse {
                        url: url.clone(),
                        status: 200,
                        status_text: "OK".into(),
                        headers: Vec::new(),
                        body: source.as_bytes().to_vec(),
                        body_error: None,
                        timing: None,
                    };
                    &stand_in
                }
            };
            let end = crate::perf::ResourceEnd {
                response: Some(response),
                headers: None,
                cors_same_origin: same_origin,
            };
            crate::perf::finish_resource(vm, h, id, end);
        }
        Err(_) => {
            let end = crate::perf::ResourceEnd { response: None, headers: None, cors_same_origin: false };
            crate::perf::finish_resource(vm, h, id, end);
        }
    }
    let (source, response) = result?;
    // (The policies are asked about where redirects led to, as `net::complete` does.)
    if let Some(end) = response.as_ref().map(|r| &r.url).filter(|u| u.href() != url.href()) {
        let request = options.request(end, script_destination(vm, element.is_some()), true);
        if refused(vm, h, url, &request) {
            return Err(crate::violation::BLOCKED.into());
        }
    }
    // (These responses' tainting isn't known: a cross-origin classic script without
    // crossorigin is a no-cors request, whose response is opaque.)
    let opaque = !same_origin
        && matches!(url.scheme(), "http" | "https")
        && element.is_some_and(|s| cors_state(vm, h, s).is_none());
    let body = response.as_ref().map_or(source.as_bytes(), |r| &r.body);
    let signed = match &response {
        Some(r) => crate::integrity::signed("GET", &r.url, r, integrity),
        None => !crate::integrity::needs_check(&[], integrity),
    };
    if !signed || !crate::integrity::allows(integrity, body, opaque) {
        return Err(crate::integrity::FAILED.into());
    }
    Ok(source)
}

/// Whether script element `s` is render-blocking as its fetch starts (HTML §4.2.6
/// "potentially render-blocking"): its `blocking` attribute has the `render` token, or it's
/// a classic script without `async` or `defer` while the document has no body yet (the
/// parser's scripts in the head; HTML "implicitly potentially render-blocking" and
/// "allows adding render-blocking elements").
pub(crate) fn render_blocking(vm: &mut Vm, h: &Host, s: NodeRef) -> bool {
    with_doc(vm, h, s.doc, |d| {
        crate::render_blocking::explicit(d, s.id)
            || (d.body().is_none() && potentially_render_blocking(h, d, s.id))
    })
    .unwrap_or(false)
}

/// HTML §2.5.8 "potentially render-blocking", for a script element: explicitly, or as a
/// classic script of the parser's without `async` or `defer`.
pub(crate) fn potentially_render_blocking(h: &Host, d: &Document, s: NodeId) -> bool {
    crate::render_blocking::explicit(d, s)
        || (h.loading.parser_made.borrow().contains(&s)
            && script_type(d, s) == ScriptType::Classic
            && d.attr(s, "async").is_none()
            && d.attr(s, "defer").is_none())
}

fn script_type(d: &Document, id: NodeId) -> ScriptType {
    let ty = d.attr(id, "type");
    let lang = d.attr(id, "language");
    let ty = match (ty, lang) {
        (Some(t), _) if !t.is_empty() => t.to_ascii_lowercase(),
        (None, Some(l)) if !l.is_empty() => format!("text/{}", l.to_ascii_lowercase()),
        _ => return ScriptType::Classic,
    };
    // A JavaScript MIME type may have whitespace around it; "module" and "importmap" may not.
    let trimmed = ty.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0C');
    if JS_TYPES.contains(&ty.as_str()) || JS_TYPES.contains(&trimmed) {
        ScriptType::Classic
    } else if ty == "module" {
        ScriptType::Module
    } else if ty == "importmap" {
        ScriptType::ImportMap
    } else {
        ScriptType::None
    }
}

/// The JavaScript MIME type essences (MIME Sniffing §4.6).
const JS_TYPES: &[&str] = &[
    "application/ecmascript",
    "application/javascript",
    "application/x-ecmascript",
    "application/x-javascript",
    "text/ecmascript",
    "text/javascript",
    "text/javascript1.0",
    "text/javascript1.1",
    "text/javascript1.2",
    "text/javascript1.3",
    "text/javascript1.4",
    "text/javascript1.5",
    "text/jscript",
    "text/livescript",
    "text/x-ecmascript",
    "text/x-javascript",
];

/// The child text content of `s`.
fn child_text(d: &Document, s: NodeId) -> String {
    d.children(s).filter_map(|x| d.node(x).as_text()).collect()
}

/// The parser closed script `s`: what it says may run (Trusted Types §4.1.2.2), unless a script
/// changed it meanwhile.
pub(crate) fn trust_parsed(vm: &mut Vm, h: &Host, s: NodeRef) {
    if h.internals.borrow().script_texts.contains_key(&s.pack()) {
        return;
    }
    if let Ok(text) = with_doc(vm, h, s.doc, |d| child_text(d, s.id)) {
        crate::trusted_types::trust_script(h, s, &text);
    }
}

/// HTML §4.12.1.1 "prepare the script element".
pub fn prepare_script(vm: &mut Vm, h: &Host, s: NodeRef, parser_inserted: bool) {
    // "If scripting is disabled for el, then return."
    if !crate::sandbox::scripting(h) {
        return;
    }
    if h.started_scripts.borrow().contains(&s.pack()) {
        return;
    }
    if parser_inserted {
        trust_parsed(vm, h, s);
    }
    // (Only a connected one is prepared, so nothing is asked about others.)
    let text = with_doc(vm, h, s.doc, |d| d.is_connected(s.id).then(|| child_text(d, s.id)));
    let Ok(Some(text)) = text else { return };
    let Some(text) = crate::trusted_types::script_text(vm, h, s, text) else { return };
    let info = with_doc(vm, h, s.doc, |d| {
        let connected = d.is_connected(s.id);
        (
            script_type(d, s.id),
            d.attr(s.id, "src").map(str::to_string),
            d.attr(s.id, "defer").is_some(),
            d.attr(s.id, "async").is_some(),
            d.attr(s.id, "nomodule").is_some(),
            connected,
        )
    });
    let Ok((ty, src, defer, is_async, nomodule, connected)) = info else { return };
    // §4.12.1.1: a script with "force async" set is async like one with the attribute.
    let is_async = is_async || !h.unforced_scripts.borrow().contains(&s.pack());
    if !connected || s.doc != h.main() {
        return;
    }
    if src.is_none() && text.is_empty() {
        // The parser is done with it (steps 3-4 and 6).
        if parser_inserted {
            h.loading.parser_made.borrow_mut().remove(&s.id);
            h.unforced_scripts.borrow_mut().remove(&s.pack());
        }
        return;
    }
    if ty == ScriptType::None || (ty == ScriptType::Classic && nomodule) {
        return;
    }
    // Step 19: a policy may refuse an inline script. (One that is refused can be prepared again.)
    let parser_inserted = parser_inserted || h.loading.parser_made.borrow().contains(&s.id);
    if src.is_none() && crate::violation::blocks_script(vm, h, s, &text, parser_inserted) {
        return;
    }
    h.started_scripts.borrow_mut().insert(s.pack());
    let base = base_url(h, s.doc);
    let url = src.as_ref().map(|src| {
        if src.is_empty() {
            Err("a script src must not be empty".into())
        } else {
            bb_url::Url::parse_with_base(src.trim(), Some(&base)).map_err(|error| error.to_string())
        }
    });
    let fallback = with_doc(vm, h, s.doc, |doc| {
        doc.attr(s.id, "charset")
            .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
            .unwrap_or(doc.encoding)
    })
    .unwrap_or(encoding_rs::UTF_8);
    // "prepare the script element" steps 25 and 31.11: the integrity attribute now, or for a
    // module script without one what the import map says.
    let attribute = with_doc(vm, h, s.doc, |d| d.attr(s.id, "integrity").map(str::to_string));
    let integrity = match (attribute, &url) {
        (Ok(Some(metadata)), _) => metadata,
        (_, Some(Ok(url))) if ty == ScriptType::Module => h.import_map.borrow().integrity(url),
        _ => String::new(),
    };
    let options =
        Options { nonce: crate::violation::nonce(vm, h, s).unwrap_or_default(), parser_inserted, integrity };
    let blob_source =
        url.as_ref().and_then(|url| url.as_ref().ok()).filter(|url| url.scheme() == "blob").map(|url| {
            let module = ty == ScriptType::Module;
            fetch_script_source(vm, h, url, module, fallback, Some(s), &options)
        });
    h.prepared_scripts
        .borrow_mut()
        .insert(s.pack(), PreparedScript { ty, url, text: text.clone(), base, options, blob_source });
    crate::render_blocking::script_prepared(h, s);
    // A script from the network, fetched while the page's event loop goes on.
    let background = if h.embedder.background_scripts() {
        h.prepared_scripts.borrow().get(&s.pack()).and_then(|p| match &p.url {
            Some(Ok(u)) if p.blob_source.is_none() && matches!(u.scheme(), "http" | "https") => {
                Some(u.clone())
            }
            _ => None,
        })
    } else {
        None
    };
    // "prepare the script element": an external import map isn't supported; an error
    // event is queued.
    if ty == ScriptType::ImportMap && src.is_some() {
        h.tasks.borrow_mut().push_back(Task::Script(s));
        return;
    }
    let async_module = ty == ScriptType::Module && is_async && background.is_some();
    if ((ty == ScriptType::Module && !async_module) || (defer && src.is_some() && !is_async))
        && parser_inserted
        && h.parser.borrow().is_some()
    {
        // A module script's graph is fetched now, and so its specifiers resolve before the
        // import maps that follow it; it is evaluated when parsing ends.
        if ty == ScriptType::Module && background.is_none() {
            prefetch_module(vm, h, s, src.as_deref(), &text);
        }
        if let Some(url) = background {
            h.loading.fetching.borrow_mut().insert(s.pack());
            let cors = cors_state(vm, h, s);
            crate::net::start_script(vm, h, url, s, cors);
        }
        h.deferred.borrow_mut().push(s);
        return;
    }
    // An async external classic script (its attribute or "force async"): fetched in the
    // background, it runs as soon as it arrives, whatever the order (§4.12.1.1 step 32).
    if (!parser_inserted || background.is_some()) && is_async && (ty == ScriptType::Classic || async_module) {
        let url = h.prepared_scripts.borrow().get(&s.pack()).and_then(|p| match &p.url {
            Some(Ok(u)) if p.blob_source.is_none() && matches!(u.scheme(), "http" | "https") => {
                Some(u.clone())
            }
            _ => None,
        });
        if let Some(url) = url {
            let cors = cors_state(vm, h, s);
            h.script_fetches.set(h.script_fetches.get() + 1);
            crate::net::start_script(vm, h, url, s, cors);
            return;
        }
    }
    // A script-inserted external script runs when fetched, after those inserted before it.
    if !parser_inserted && src.is_some() {
        if let Some(url) = background {
            h.loading.fetching.borrow_mut().insert(s.pack());
            h.loading.in_order.borrow_mut().push_back(s);
            h.script_fetches.set(h.script_fetches.get() + 1);
            let cors = cors_state(vm, h, s);
            crate::net::start_script(vm, h, url, s, cors);
            return;
        }
        h.tasks.borrow_mut().push_back(Task::Script(s));
        return;
    }
    // The pending parsing-blocking script: the parser waits for it.
    if let Some(url) = background.filter(|_| h.parser.borrow().is_some()) {
        h.loading.fetching.borrow_mut().insert(s.pack());
        h.loading.blocking.set(Some(s));
        let cors = cors_state(vm, h, s);
        crate::net::start_script(vm, h, url, s, cors);
        return;
    }
    execute_element(vm, h, s);
}

/// HTML §2.5.4: script `s`'s crossorigin attribute's state, as its credentials mode. A module
/// script's request is a CORS one without the attribute too.
fn cors_state(vm: &mut Vm, h: &Host, s: NodeRef) -> Option<&'static str> {
    with_doc(vm, h, s.doc, |d| match d.attr(s.id, "crossorigin") {
        Some(v) if v.eq_ignore_ascii_case("use-credentials") => Some("include"),
        Some(_) => Some("same-origin"),
        None if script_type(d, s.id) == ScriptType::Module => Some("same-origin"),
        None => None,
    })
    .unwrap_or(None)
}

/// Module script `s`'s source came: its graph is loaded (HTML §8.1.4.2 "fetch an external
/// module script graph": the imports, fetched as they are reached). Err for a response that
/// isn't a JavaScript module script.
fn module_fetched(
    vm: &mut Vm,
    h: &Host,
    s: NodeRef,
    url: &bb_url::Url,
    result: Result<crate::net::HttpResponse, String>,
) -> Result<String, String> {
    let source = result.and_then(|r| {
        let essence = crate::perf::header_values(&r.headers, "content-type");
        let essence = essence.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if !(200..300).contains(&r.status) {
            Err(format!("HTTP {}", r.status))
        } else if !JS_TYPES.contains(&essence.as_str()) {
            Err(format!("{essence:?} isn't a JavaScript MIME type"))
        } else {
            Ok(encoding_rs::UTF_8.decode_with_bom_removal(&r.body).0.into_owned())
        }
    });
    let prepared = match &source {
        Ok(t) => {
            let options = script_options(h, s);
            graph(vm, h, options, &url.href(), |vm, key| vm.prepare_module(key, t))
        }
        Err(_) => Err(true),
    };
    h.prepared_modules.borrow_mut().insert(s.pack(), prepared);
    source
}

/// The source of script `s`, of either type, from the result of its fetch.
fn fetched_source(
    vm: &mut Vm,
    h: &Host,
    s: NodeRef,
    result: Result<crate::net::HttpResponse, String>,
) -> Result<String, String> {
    let module = h.prepared_scripts.borrow().get(&s.pack()).and_then(|p| match &p.url {
        Some(Ok(u)) if p.ty == ScriptType::Module => Some(u.clone()),
        _ => None,
    });
    match module {
        Some(url) => module_fetched(vm, h, s, &url, result),
        None => result.and_then(|r| response_source(vm, h, s, &r)),
    }
}

/// Load the graph of a module at `key` with `load`: the modules it imports are fetched with its
/// own fetch options (HTML §8.1.4.1 "descendant script fetch options"). Err: whether part of it
/// couldn't be fetched.
fn graph(
    vm: &mut Vm,
    h: &Host,
    options: Options,
    key: &str,
    load: impl FnOnce(&mut Vm, &str) -> JsResult<usize>,
) -> Result<usize, bool> {
    h.csp.borrow_mut().ran(key, options.clone());
    let outer = h.csp.borrow_mut().importing.replace(options);
    let r = load(vm, key);
    h.csp.borrow_mut().importing = outer;
    r.map_err(|_| vm.module_fetch_failed)
}

/// Fetch a parser-inserted module script's graph (HTML §4.12.1.1 "prepare the script
/// element": "fetch an external module script graph" / "fetch an inline module script
/// graph").
fn prefetch_module(vm: &mut Vm, h: &Host, s: NodeRef, src: Option<&str>, text: &str) {
    let base = base_url(h, s.doc);
    let r = match src {
        Some(src) => {
            let fetched = bb_url::Url::parse_with_base(src.trim(), Some(&base)).ok().and_then(|u| {
                let options = script_options(h, s);
                fetch_script_source(vm, h, &u, true, encoding_rs::UTF_8, Some(s), &options)
                    .ok()
                    .map(|t| (u, t))
            });
            match fetched {
                Some((u, t)) => {
                    let options = script_options(h, s);
                    graph(vm, h, options, &u.href(), |vm, key| vm.prepare_module(key, &t))
                }
                None => Err(true),
            }
        }
        None => {
            let options = script_options(h, s);
            graph(vm, h, options, &base.href(), |vm, key| vm.prepare_inline_module(key, text))
        }
    };
    h.prepared_modules.borrow_mut().insert(s.pack(), r);
}

/// Script element `s` was prepared, but the parser it blocked was aborted: it doesn't run.
pub fn cancel_script(h: &Host, s: NodeRef) {
    h.prepared_scripts.borrow_mut().remove(&s.pack());
    crate::render_blocking::unblock(h, s);
}

/// Run a queued script element (Task::Script).
pub fn run_script_task(vm: &mut Vm, h: &Host, s: NodeRef) {
    execute_element(vm, h, s);
}

/// An async external script's fetch finished (`net::start_script`): run it with the
/// response's source (decoded with its charset, else the element's or document's
/// encoding), or fire `error` for a network error or a status that isn't ok (an opaque
/// response's status 0 counts as fetched).
pub fn script_fetched(vm: &mut Vm, h: &Host, s: NodeRef, result: Result<crate::net::HttpResponse, String>) {
    // A script the parser waits for (or will, at its end) runs when its turn comes.
    if h.loading.fetching.borrow_mut().remove(&s.pack()) {
        let source = fetched_source(vm, h, s, result);
        if let Some(p) = h.prepared_scripts.borrow_mut().get_mut(&s.pack()) {
            p.blob_source.get_or_insert(source);
        }
        if h.loading.in_order.borrow().contains(&s) {
            run_in_order(vm, h);
        } else {
            wake(h);
        }
        return;
    }
    script_fetched_inner(vm, h, s, result);
    script_done(vm, h);
}

/// Run the scripts of the in-order list that have come, up to the first that hasn't.
fn run_in_order(vm: &mut Vm, h: &Host) {
    loop {
        let next = h.loading.in_order.borrow().front().copied();
        let Some(s) = next.filter(|&s| !awaiting(h, s)) else { return };
        h.loading.in_order.borrow_mut().pop_front();
        execute_element(vm, h, s);
        script_done(vm, h);
    }
}

/// A script that delayed the load event ran (or failed): the event no longer waits for it.
fn script_done(vm: &mut Vm, h: &Host) {
    h.script_fetches.set(h.script_fetches.get().saturating_sub(1));
    if h.script_fetches.get() == 0 && h.scripts_load_waiting.replace(false) {
        fire_load(vm, h);
    }
}

/// The source of script element `s` from its fetched `r`: decoded with the response's
/// charset, else the element's or document's encoding; a status that isn't ok is an error (an
/// opaque response's status 0 counts as fetched).
fn response_source(
    vm: &mut Vm,
    h: &Host,
    s: NodeRef,
    r: &crate::net::HttpResponse,
) -> Result<String, String> {
    // A no-cors script may come back opaque (a service worker's cached response: status
    // 0 here); "fetch a classic script" checks its internal response, whose body this is.
    if !((200..300).contains(&r.status) || r.status == 0) {
        return Err(format!("HTTP {}", r.status));
    }
    let fallback = with_doc(vm, h, s.doc, |doc| {
        doc.attr(s.id, "charset")
            .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
            .unwrap_or(doc.encoding)
    })
    .unwrap_or(encoding_rs::UTF_8);
    let content_type = r
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let encoding = encoding_rs::Encoding::for_bom(&r.body)
        .map(|(e, _)| e)
        .or_else(|| {
            crate::multipart::parameters(&content_type).and_then(|(_, params)| {
                params
                    .into_iter()
                    .find(|(n, _)| n == "charset")
                    .and_then(|(_, l)| encoding_rs::Encoding::for_label(l.as_bytes()))
            })
        })
        .unwrap_or(fallback);
    Ok(encoding.decode_with_bom_removal(&r.body).0.into_owned())
}

fn script_fetched_inner(vm: &mut Vm, h: &Host, s: NodeRef, result: Result<crate::net::HttpResponse, String>) {
    let source = match result {
        // A no-cors script may come back opaque (a service worker's cached response: status
        // 0 here); "fetch a classic script" checks its internal response, whose body this is.
        Ok(r) => fetched_source(vm, h, s, Ok(r)),
        // A CORS request's network error (a failed CORS check) is the script's error, and so is
        // a failed integrity check or a policy's block.
        Err(e)
            if e == crate::integrity::FAILED
                || e == crate::integrity_policy::BLOCKED
                || e == crate::violation::BLOCKED
                || h.embedder.background_scripts()
                || with_doc(vm, h, s.doc, |d| d.attr(s.id, "crossorigin").is_some()).unwrap_or(false) =>
        {
            fetched_source(vm, h, s, Err(e))
        }
        // The embedder may have no background network (only `fetch_script`): the script
        // is fetched the ordinary way, in a task (which reports an error if that fails too).
        Err(_) => {
            h.tasks.borrow_mut().push_back(Task::Script(s));
            return;
        }
    };
    if let Some(p) = h.prepared_scripts.borrow_mut().get_mut(&s.pack()) {
        p.blob_source = Some(source);
    }
    execute_element(vm, h, s);
}

/// Fetch (if external) and run a prepared script element (HTML §4.12.1.2 "execute the
/// script element").
fn execute_element(vm: &mut Vm, h: &Host, s: NodeRef) {
    let Some(prepared) = h.prepared_scripts.borrow_mut().remove(&s.pack()) else { return };
    run_prepared(vm, h, s, prepared);
    crate::render_blocking::unblock(h, s);
}

fn run_prepared(vm: &mut Vm, h: &Host, s: NodeRef, prepared: PreparedScript) {
    let PreparedScript { ty, url, text, base, options, blob_source } = prepared;
    if ty == ScriptType::ImportMap {
        if url.is_some() {
            fire_at(vm, h, s, "error");
        } else {
            register_import_map(vm, h, s, &text);
        }
        return;
    }
    let prepared = h.prepared_modules.borrow_mut().remove(&s.pack());
    if prepared == Some(Err(true)) {
        fire_at(vm, h, s, "error");
        return;
    }
    let (source, url) = match url {
        Some(Err(error)) => {
            log::debug!("script: {error}");
            fire_at(vm, h, s, "error");
            return;
        }
        // Fetched when it was prepared.
        Some(Ok(url)) if matches!(prepared, Some(Ok(_))) => (String::new(), Some(url)),
        Some(Ok(u)) => match blob_source.unwrap_or_else(|| fetch_with_timing(vm, h, &u, Some(s), &options)) {
            Ok(t) => (t, Some(u)),
            Err(e) => {
                log::debug!("script {}: {e}", u.href());
                fire_at(vm, h, s, "error");
                return;
            }
        },
        None => (text, None),
    };
    // A module script whose graph isn't there yet: it is fetched now. HTML "execute the
    // script element" step 3: when part of it can't be fetched, error fires (one that
    // doesn't parse or resolve is reported when it runs).
    let prepared = match (ty, prepared) {
        (ScriptType::Module, None) => Some(match &url {
            Some(u) => graph(vm, h, options.clone(), &u.href(), |vm, key| vm.prepare_module(key, &source)),
            None => {
                graph(vm, h, options.clone(), &base.href(), |vm, key| vm.prepare_inline_module(key, &source))
            }
        }),
        (_, p) => p,
    };
    if prepared == Some(Err(true)) {
        fire_at(vm, h, s, "error");
        return;
    }
    let el = wrap(vm, h, s).unwrap_or(Value::Null);
    // Step 6.1: currentScript is the element, unless it is in a shadow tree.
    let in_shadow = with_doc(vm, h, s.doc, |d| d.containing_shadow_root(s.id).is_some()).unwrap_or(false);
    let prev = std::mem::replace(
        &mut *h.current_script.borrow_mut(),
        if ty == ScriptType::Module || in_shadow { Value::Null } else { el },
    );
    // An inline script's base URL is the document's (HTML §4.12.1.1).
    let key = url.as_ref().map(|u| u.href()).unwrap_or_else(|| base.href());
    // HTML §4.12.1.2 step 4: an external script can't replace the document by writing.
    let external = url.is_some();
    if external {
        h.frames.borrow_mut().ignore_destructive += 1;
    }
    h.csp.borrow_mut().ran(&key, options);
    let kind = match (ty, prepared) {
        (ScriptType::Module, Some(Ok(id))) => RunKind::Prepared(id),
        (ScriptType::Module, _) if external => RunKind::Module,
        (ScriptType::Module, _) => RunKind::InlineModule,
        _ => RunKind::Classic,
    };
    run_source(vm, &source, &key, kind);
    if external {
        let mut f = h.frames.borrow_mut();
        f.ignore_destructive = f.ignore_destructive.saturating_sub(1);
    }
    *h.current_script.borrow_mut() = prev;
    register_handlers(vm, h);
    if url.is_some() {
        fire_at(vm, h, s, "load");
    }
}

/// An inline import map (HTML §8.1.4.8 "create an import map parse result" and "register an
/// import map"): parse errors are reported, a parsed map is merged into the
/// window's.
fn register_import_map(vm: &mut Vm, h: &Host, s: NodeRef, text: &str) {
    let base = base_url(h, s.doc);
    match crate::importmap::parse(vm, text, &base) {
        Ok(map) => h.import_map.borrow_mut().merge(map),
        Err(e) => crate::events::report_exception(vm, e),
    }
}

/// How [`run_source`] runs its source.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunKind {
    Classic,
    /// A module script at `key` (its URL, its module map key).
    Module,
    /// An inline module script whose base URL is `key`.
    InlineModule,
    /// A module whose graph is loaded already (the source is unused).
    Prepared(usize),
}

/// Run script text, reporting what it throws; then a microtask checkpoint if no other
/// script is running (HTML §8.1.4.4 "clean up after running script"). Returns the string a
/// classic script completed with, if it did.
pub fn run_source(vm: &mut Vm, source: &str, key: &str, kind: RunKind) -> Option<String> {
    vm.terminated = false;
    vm.fuel = Some(crate::SCRIPT_FUEL);
    let r = match kind {
        RunKind::InlineModule => vm.run_inline_module(key, source),
        RunKind::Module => vm.run_module(key, source),
        RunKind::Prepared(id) => vm.run_prepared_module(id),
        RunKind::Classic => vm.run_script_at(source, Some(key)),
    };
    // HTML §8.1.4.4 "run a module script": upon rejection of the evaluation promise, report
    // the exception (a module's top-level throw rejects it rather than throwing).
    if let Ok(Value::Object(p)) = &r {
        if !matches!(kind, RunKind::Classic) && vm.is_promise(&Value::Object(*p)) {
            let report = bb_js::vm::realm::native_with(
                vm,
                "",
                1,
                |vm, c| {
                    crate::events::report_exception(vm, c.arg(0));
                    Ok(Value::Undefined)
                },
                false,
                Vec::new(),
            );
            vm.perform_then(*p, Value::Undefined, Value::Object(report), None);
        }
    }
    let completion = match &r {
        Ok(Value::String(s)) if matches!(kind, RunKind::Classic) => Some(bb_js::vm::to_rust(s)),
        _ => None,
    };
    if let Err(e) = r {
        if vm.terminated {
            log::warn!("script at {key} ran too long and was stopped");
            vm.terminated = false;
        } else {
            crate::events::report_exception(vm, e);
        }
    }
    vm.run_jobs();
    vm.terminated = false;
    if let Ok(h) = crate::host::host(vm) {
        crate::events::track_rejections(vm, &h);
    }
    completion
}

fn fire_at(vm: &mut Vm, h: &Host, n: NodeRef, ty: &str) {
    if let Ok(t) = wrap(vm, h, n) {
        if let Err(e) = crate::events::fire(vm, h, t, ty, false, false) {
            crate::events::report_exception(vm, e);
        }
    }
}

/// document.write / writeln (HTML §8.4.3).
pub fn document_write(vm: &mut Vm, c: &NativeCall, newline: bool) -> JsResult<Value> {
    let mut parts = Vec::with_capacity(c.args.len());
    for a in &c.args {
        parts.push(Input::from(vm, a)?);
    }
    let (h, n) = this_node(vm, &c.this, C::Document)?;
    let sink = if newline { "Document writeln" } else { "Document write" };
    let mut text = compliant_in(vm, &h, n.doc, Type::Html, &Input::joined(&parts), sink)?;
    if newline {
        text.push('\n');
    }
    if !crate::dom::is_html_doc(&h, n.doc) {
        return crate::exception::throw(vm, "InvalidStateError", "document.write needs an HTML document");
    }
    // Step 3: not while the parser is constructing a custom element.
    if n.doc == h.main() && h.throw_on_dynamic_markup.get() > 0 {
        return crate::exception::throw(
            vm,
            "InvalidStateError",
            "document.write while a custom element is constructed",
        );
    }
    if n.doc != h.main() {
        // Documents without a browsing context have no parser to write to (not done yet).
        log::debug!("document.write to a document that isn't a window's ignored");
        return Ok(Value::Undefined);
    }
    // Step 5: no insertion point means a new document (unless an external script is running).
    // The document's own parser has one only while it runs a script (HTML §13.2.6.4.8).
    let l = &h.loading;
    if h.parser.borrow().is_none() || (l.stage.get() == Stage::Parsing && l.nesting.get() == 0) {
        if h.frames.borrow().ignore_destructive > 0 {
            return Ok(Value::Undefined);
        }
        document_open(vm, &h, n.doc)?;
        if h.parser.borrow().is_none() {
            return Ok(Value::Undefined);
        }
    }
    // Insert at the insertion point; earlier writes' ends move along.
    let end = {
        let mut p = h.parser.borrow_mut();
        let Some(tb) = p.as_mut() else { return Ok(Value::Undefined) };
        let tok = tb.tokenizer_mut();
        // Text written after a script that isn't there yet stays behind that script.
        let pos = if l.blocking.get().is_some() { l.write_point.get() } else { tok.position() };
        let end = tok.insert_input_at(pos, &text);
        let n = end - pos;
        for e in h.write_ends.borrow_mut().iter_mut() {
            if *e >= pos {
                *e += n;
            }
        }
        end
    };
    // Step 8: with a pending parsing-blocking script, the text waits for it.
    if l.blocking.get().is_some() {
        l.write_point.set(end);
        return Ok(Value::Undefined);
    }
    h.write_ends.borrow_mut().push(end);
    while l.blocking.get().is_none() {
        let end = h.write_ends.borrow().last().copied().unwrap_or(end);
        match pump(vm, &h, Some(end)) {
            Some(script) => {
                register_handlers(vm, &h);
                nested(&h, || prepare_script(vm, &h, NodeRef { doc: h.main(), id: script }, true));
            }
            None => break,
        }
    }
    if let Some(end) = h.write_ends.borrow_mut().pop() {
        l.write_point.set(end);
    }
    register_handlers(vm, &h);
    Ok(Value::Undefined)
}

/// A script element inserted by a script (HTML §4.12.1 "node insertion steps"): it runs.
/// The parser's own insertions don't come here: it prepares scripts at their end tags.
pub fn script_inserted(vm: &mut Vm, h: &Host, s: NodeRef) {
    prepare_script(vm, h, s, false);
}

/// HTML §8.4.1 "document open steps" for the window's document: its children go, and a
/// script-created parser takes what document.write inserts, until document.close.
pub fn document_open(vm: &mut Vm, h: &Host, doc: u32) -> JsResult<()> {
    if h.doc_types.borrow().get(doc as usize).map(String::as_str) != Some("text/html") {
        return crate::exception::throw(vm, "InvalidStateError", "document.open needs an HTML document");
    }
    // Step 3: not from another origin (one that `document.domain` lets in).
    let entry = vm.realm_host::<Host>(vm.entry_realm());
    if entry.as_ref().is_some_and(|e| !crate::frames::same_origin(e, h)) {
        return crate::exception::throw(vm, "SecurityError", "document.open from another origin");
    }
    // Not while the parser is constructing a custom element.
    if doc == h.main() && h.throw_on_dynamic_markup.get() > 0 {
        return crate::exception::throw(
            vm,
            "InvalidStateError",
            "document.open while a custom element is constructed",
        );
    }
    // Only the window's document has a parser here; an active parser keeps the document,
    // unless it isn't running a script (step 5).
    let l = &h.loading;
    let waiting = l.stage.get() == Stage::Parsing && l.nesting.get() == 0;
    if doc != h.main()
        || (h.parser.borrow().is_some() && !waiting)
        || h.frames.borrow().ignore_destructive > 0
    {
        return Ok(());
    }
    // The document's parser is aborted: the scripts it had yet to run never do.
    if waiting {
        *h.parser.borrow_mut() = None;
        let mut scripts = std::mem::take(&mut *h.deferred.borrow_mut());
        scripts.extend(l.blocking.take());
        l.unprepared.set(None);
        for s in scripts {
            h.prepared_scripts.borrow_mut().remove(&s.pack());
        }
    }
    // Steps 8–9: "if the navigable's ongoing navigation is non-null, stop loading it".
    if let Some(w) = crate::frames::doc_window(h, doc) {
        if crate::script_url::navigating(&w) {
            crate::frames::stop_loading(vm, &w);
        } else {
            crate::frames::drop_navigation(&w); // (To a javascript: URL.)
        }
    }
    // Step 11: erase the document's and the window's event listeners and handlers.
    let doc_obj = wrap(vm, h, NodeRef { doc: h.main(), id: Document::ROOT })?;
    let mut targets: Vec<bb_js::vm::heap::ObjRef> = Vec::new();
    if let Value::Object(o) = doc_obj {
        targets.push(o);
    }
    targets.extend(h.window.get());
    for t in &targets {
        h.listeners.borrow_mut().remove(t);
        h.handlers.borrow_mut().retain(|(o, _), _| o != t);
    }
    // Step 12: replace all with null.
    crate::tree::replace_all(vm, h, None, NodeRef { doc: h.main(), id: Document::ROOT })?;
    // Steps 13–14: a frame's document takes the URL of the document that opens it (a page's
    // own keeps the one the browser shows), and isn't an initial about:blank one any more.
    if let Some(w) = crate::frames::doc_window(h, doc) {
        if let Some(e) = entry.filter(|e| !std::ptr::eq(&**e, h) && crate::frames::parent_of(&w).is_some()) {
            let mut url = e.url.borrow().clone();
            url.set_fragment(None);
            crate::history::opened_at(vm, &w, url);
        }
        w.frames.borrow_mut().initial_blank = false;
    }
    // Steps 15–18: a new script-created parser, readiness "loading".
    let mut tb = TreeBuilder::new("");
    tb.set_scripting(crate::sandbox::scripting(h));
    tb.set_allow_declarative_shadow_roots(true);
    *h.parser.borrow_mut() = Some(Box::new(tb));
    h.frames.borrow_mut().script_parser = true;
    l.stage.set(Stage::Open);
    h.ready_state.set(ReadyState::Loading);
    Ok(())
}

/// HTML §8.4.2 document.close: the script-created parser reaches the end of its input, then
/// "the end" (DOMContentLoaded, the load event).
pub fn document_close(vm: &mut Vm, h: &Host, doc: u32) -> JsResult<()> {
    if h.doc_types.borrow().get(doc as usize).map(String::as_str) != Some("text/html") {
        return crate::exception::throw(vm, "InvalidStateError", "document.close needs an HTML document");
    }
    // Step 3: not while the parser is constructing a custom element.
    if doc == h.main() && h.throw_on_dynamic_markup.get() > 0 {
        return crate::exception::throw(
            vm,
            "InvalidStateError",
            "document.close while a custom element is constructed",
        );
    }
    if doc != h.main() || !h.frames.borrow().script_parser || h.parser.borrow().is_none() {
        return Ok(());
    }
    h.frames.borrow_mut().script_parser = false;
    h.loading.stage.set(Stage::Parsing);
    advance(vm, h);
    fire_load(vm, h);
    Ok(())
}

/// HTML §8.1.5.1 "resolve a module specifier" in `h`'s window for a script (`referrer`: the
/// referring script's base URL) or, without one, against the document's base URL.
pub fn resolve_module(h: &Host, specifier: &str, referrer: Option<&str>) -> Result<bb_url::Url, String> {
    let base = referrer.and_then(|r| bb_url::Url::parse(r).ok()).unwrap_or_else(|| base_url(h, h.main()));
    h.import_map.borrow_mut().resolve(specifier, &base)
}
