//! `javascript:` URLs (HTML §7.4.2.3.2): navigating to one runs its script in the document
//! the navigable shows, in a task, if the document that asked may script that one. A string
//! it completes with becomes the navigable's new document, with the old one's URL and origin.

use std::rc::{Rc, Weak};

use bb_dom::NodeId;
use bb_js::{JsResult, Vm};
use bb_url::Url;

use crate::frames::{self, FromHeaders, Initiator, LoadedDocument, NavTarget};
use crate::history::Handling;
use crate::host::{Host, NodeRef, Task};
use crate::service_worker::NavigateReply;

/// Whether navigating to `url` runs a script.
pub fn is(url: &Url) -> bool {
    url.scheme() == "javascript"
}

/// The navigation to `javascript:` URL `url` that window `source` asks for. A document that may
/// not run scripts can't have others run one for it.
pub(crate) fn target(source: &Rc<Host>, url: Url) -> NavTarget {
    let by = crate::sandbox::scripting(source).then(|| Asker {
        initiator: Initiator::of(source),
        window: Rc::downgrade(source),
        form: false,
    });
    NavTarget::Script { url, by, initial: false }
}

/// Who asks for a `javascript:` URL's script.
#[derive(Clone, Debug)]
pub struct Asker {
    initiator: Initiator,
    window: Weak<Host>,
    /// It is a form's submission.
    form: bool,
}

impl Asker {
    /// CSP3 §4.2.4 "should navigation request of type be blocked", for window `target` and the
    /// policies that the document asking had then; other browsers ask `target`'s as well. The
    /// violations are its window's, about `container` if that is an element there.
    fn refused(&self, vm: &mut Vm, target: &Rc<Host>, container: Option<NodeId>, url: &Url) -> bool {
        let mut windows = vec![(target.clone(), crate::violation::policies(target))];
        if let Some(source) = self.window.upgrade().filter(|w| !Rc::ptr_eq(w, target)) {
            windows.insert(0, (source, self.initiator.policies.csp.clone()));
        }
        let form = self.form;
        windows.into_iter().enumerate().any(|(i, (w, list))| {
            if list.is_empty() {
                return false;
            }
            let here = frames::parent_of(target).filter(|(p, _)| Rc::ptr_eq(p, &w));
            let element = here.and(container).map(|id| NodeRef { doc: w.main(), id });
            let realm = w.frames.borrow().realm;
            let refused = vm.try_in_realm(realm, |vm| {
                form && i == 0 && crate::violation::blocks_url(vm, &w, &list, "form-action", url, url, false)
                    || crate::violation::blocks_script_url(vm, &w, element, &list, url)
            });
            refused.unwrap_or(false)
        })
    }
}

/// Navigate window `target` to `javascript:` URL `url`, as window `source` asks: queue the
/// task that runs it (HTML §7.4.2.2 step 21).
pub fn navigate(source: &Rc<Host>, target: &Rc<Host>, url: Url, reply: Option<NavigateReply>) {
    queue(target, self::target(source, url), reply);
}

/// The same for a form of `source`'s that is submitted to `url`.
pub fn submit(source: &Rc<Host>, target: &Rc<Host>, url: Url) {
    let mut script = self::target(source, url);
    if let NavTarget::Script { by: Some(by), .. } = &mut script {
        by.form = true;
    }
    queue(target, script, None);
}

fn queue(target: &Rc<Host>, script: NavTarget, reply: Option<NavigateReply>) {
    let script = match reply {
        Some(reply) => NavTarget::ForClient(Box::new(script), reply),
        None => script,
    };
    match frames::parent_of(target) {
        Some((parent, container)) => {
            let sandbox = crate::sandbox::creation_flags(&parent, container);
            parent.tasks.borrow_mut().push_back(Task::Navigate(container, script, Handling::Replace, sandbox))
        }
        None => target.tasks.borrow_mut().push_back(Task::NavigateTop(script, Handling::Replace)),
    }
}

/// Whether a navigation of window `target` is under way (HTML §7.4.2.1 "ongoing navigation"),
/// other than to a `javascript:` URL.
pub(crate) fn navigating(target: &Rc<Host>) -> bool {
    target.pending_navigation.borrow().is_some() || superseded(target)
}

/// Whether a task waits that navigates window `target` elsewhere: the navigable's ongoing
/// navigation is that one then, and a script's outcome no longer counts. (A second
/// `javascript:` URL doesn't take the place of the first: as in other browsers, both run.)
pub(crate) fn superseded(target: &Host) -> bool {
    let nav = target.frames.borrow().nav.clone();
    let submitted = frames::family(target).iter().any(|w| {
        w.tasks.borrow().iter().any(|t| {
            matches!(t, Task::Submit(_, planned, ..) if planned.upgrade().is_some_and(|p| Rc::ptr_eq(&p, &nav)))
        })
    });
    submitted
        || match frames::parent_of(target) {
            Some((parent, container)) => {
                let tasks = parent.tasks.borrow();
                tasks
                    .iter()
                    .any(|t| matches!(t, Task::Navigate(c, to, ..) if *c == container && !to.is_script()))
            }
            None => {
                let tasks = target.tasks.borrow();
                tasks.iter().any(|t| matches!(t, Task::NavigateTop(to, _) if !to.is_script()))
            }
        }
}

/// What came of a `javascript:` URL's script.
enum Outcome {
    /// It completed with this string, a document's HTML.
    Document(String),
    /// It makes no document.
    Nothing,
    /// Its string no longer counts: it closed the window, removed its frame or sent it
    /// elsewhere.
    Superseded,
}

/// "Evaluate a javascript: URL" in window `target`, asked for by `by`.
fn evaluate(vm: &mut Vm, target: &Rc<Host>, url: &Url, by: Option<&Asker>) -> Outcome {
    let Some(by) = by else { return Outcome::Nothing };
    if !by.initiator.same_origin_domain(target) {
        target.console.borrow_mut().push("another origin's javascript: URL was blocked".into());
        return Outcome::Nothing;
    }
    let container = frames::parent_of(target).map(|(_, container)| container);
    // Trusted Types §4.2.1.1: what the document asking says about the URL.
    let source = by.window.upgrade().filter(|w| !w.frames.borrow().destroyed);
    let made = match source {
        Some(source) => crate::trusted_types::script_url(vm, &source, url),
        None if by.initiator.policies.csp.0.iter().any(|p| !p.report_only && p.requires_trusted_types()) => {
            None
        }
        None => Some(url.clone()),
    };
    // (The policy's function may have removed the frame.)
    let Some(url) = made.as_ref().filter(|_| !target.frames.borrow().destroyed) else {
        return Outcome::Nothing;
    };
    if by.refused(vm, target, container, url) {
        return Outcome::Nothing;
    }
    if !crate::sandbox::scripting(target) {
        return Outcome::Nothing;
    }
    let href = url.href();
    let encoded = href.split_once(':').map_or("", |(_, rest)| rest);
    let bytes = bb_url::percent::percent_decode(encoded.as_bytes());
    let source = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned();
    let key = target.url.borrow().href();
    let realm = target.frames.borrow().realm;
    let r = vm.try_in_realm(realm, |vm| {
        let r = crate::loader::run_source(vm, &source, &key, crate::loader::RunKind::Classic);
        crate::loader::register_handlers(vm, target);
        r
    });
    match r.flatten() {
        None => Outcome::Nothing,
        Some(_) if target.frames.borrow().destroyed || superseded(target) => Outcome::Superseded,
        Some(html) => Outcome::Document(html),
    }
}

/// The document that string `html` makes, in place of window `old`'s.
fn document(old: &Rc<Host>, html: String) -> LoadedDocument {
    let initiator = Initiator { settled: true, ..Initiator::of(old) };
    let url = old.url.borrow().clone();
    let headers = FromHeaders::replacing(old);
    (url, "text/html;charset=utf-8".into(), html.into_bytes(), initiator, headers)
}

/// What the new document `new` keeps of `old`'s, before it is parsed: the referrer, base URL,
/// service worker, and that the user interacted with it (HTML §6.4.3 sticky activation).
pub(crate) fn inherit(old: &Host, new: &Host) {
    new.set_misc_str("document.referrer", &old.misc_str("document.referrer"));
    let base = old.inherited_base.borrow().get(&old.main()).cloned();
    if let Some(base) = base {
        new.inherited_base.borrow_mut().insert(new.main(), base);
    }
    if crate::auxiliary::has_sticky(old) {
        new.frames.borrow_mut().last_activation = f64::NEG_INFINITY;
    }
    crate::service_worker::inherit_controller(old, new);
}

/// Run a frame's `javascript:` navigation. `initial`: it is the one that the `src` attribute
/// asked for when the container was inserted, whose load event is due even without a document.
pub(crate) fn navigate_frame(
    vm: &mut Vm,
    h: &Rc<Host>,
    container: NodeId,
    (url, by, initial): (Url, Option<Asker>, bool),
    reply: Option<NavigateReply>,
) -> JsResult<()> {
    crate::perf::begin_frame_navigation(h, container, None, "iframe");
    let Some(old) = frames::child_of(h, container).filter(|w| !superseded(w)) else {
        crate::loader::wake(h);
        return Ok(());
    };
    let outcome = evaluate(vm, &old, &url, by.as_ref());
    let current =
        !h.frames.borrow().destroyed && frames::child_of(h, container).is_some_and(|w| Rc::ptr_eq(&w, &old));
    match outcome {
        Outcome::Document(html) if current => {
            crate::perf::begin_navigation(h);
            let snapshot = old.frames.borrow().blob_document.clone();
            let sandbox = crate::sandbox::flags(&old);
            let doc = document(&old, html);
            let shown =
                frames::install_document(vm, h, container, doc, snapshot, None, Handling::Replace, sandbox);
            if let (Some(reply), Some(w)) = (reply, shown) {
                reply.finish(&w);
            }
        }
        outcome => {
            let nothing = matches!(outcome, Outcome::Nothing);
            if nothing && current && initial && old.frames.borrow().initial_blank {
                frames::load_event(vm, h, container);
            }
            crate::loader::wake(h);
        }
    }
    Ok(())
}

/// Run a top-level window's `javascript:` navigation. The document it makes, if any, is
/// returned for an auxiliary window; the page's own is the embedder's to show.
pub(crate) fn navigate_top(
    vm: &mut Vm,
    h: &Rc<Host>,
    url: &Url,
    by: Option<&Asker>,
) -> Option<LoadedDocument> {
    if superseded(h) {
        return None;
    }
    let Outcome::Document(html) = evaluate(vm, h, url, by) else { return None };
    if h.frames.borrow().nav.auxiliary.get() {
        return Some(document(h, html));
    }
    if h.pending_navigation.borrow().is_none() && h.pending_submit.borrow().is_none() {
        *h.pending_document.borrow_mut() = Some(html);
    }
    None
}

/// The page's window `new` is about to show the document that a `javascript:` URL made in
/// `old`, its window until now: it keeps the origin, `document.domain`, sandbox and policies.
pub fn replace_page(old: &Host, new: &Host) {
    {
        let (from, mut to) = (old.frames.borrow(), new.frames.borrow_mut());
        to.origin = from.origin.clone();
        to.domain = from.domain.clone();
        to.sandbox = from.sandbox;
    }
    let policies = old.integrity_policies.borrow().clone();
    crate::integrity_policy::set(new, policies);
    inherit(old, new);
}
