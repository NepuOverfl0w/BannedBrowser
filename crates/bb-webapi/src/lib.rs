//! `bb-webapi` — Web APIs for BannedBrowser's JavaScript engine (milestone E).
//!
//! A [`Window`] is one browsing context's global: a bb-js VM whose global object is a
//! Window, with the DOM Standard's interfaces over bb-dom documents (`dom.rs`, `tree.rs`,
//! `collections.rs`, `attr.rs`), HTML's element interfaces (`html.rs`, `forms.rs`), events
//! (`events.rs`), timers and the other Window members (`window.rs`), and the parser
//! running scripts as it goes (`loader.rs`). The embedder supplies fetching and the clock.
//!
//! Event loop (HTML §8.1.7): the embedder calls [`Window::run_tasks`] when a timer is due
//! or work was queued; each task is followed by a microtask checkpoint.

pub mod activation;
pub mod animation;
pub mod attr;
pub mod auxiliary;
pub mod blob;
pub mod cache;
pub mod canvas;
pub mod ce;
pub mod class;
pub mod close_watcher;
pub mod collections;
pub mod command;
pub mod cors;
pub mod csp;
pub mod css;
pub mod cssom;
mod data_transfer;
pub mod details;
pub mod dialog;
pub mod dom;
pub mod event_timing;
pub mod events;
pub mod eventsource;
pub mod exception;
mod file_list;
pub mod focus;
pub mod fonts;
pub mod form_submission;
pub mod form_values;
pub mod forms;
pub mod frames;
pub mod fullscreen;
pub mod geometry;
pub mod history;
pub mod host;
pub mod html;
mod html_insert;
mod html_stream;
pub mod idb;
pub mod idl;
pub mod image;
pub mod importmap;
pub mod integrity;
pub mod integrity_policy;
pub mod internals;
pub mod loader;
pub mod media;
pub mod media_query;
mod message_signatures;
mod multipart;
pub mod mutation;
pub mod navigation;
pub mod navigator;
pub mod net;
pub mod nonce;
pub mod offscreen;
pub mod origin;
pub mod paint;
pub mod perf;
mod pi_attrs;
pub mod pointer;
mod popover;
pub mod port;
pub mod preload;
pub mod promise_ops;
pub mod range;
pub mod refresh;
pub mod render_blocking;
pub mod reporting;
pub mod sandbox;
pub mod sanitizer;
pub mod script_url;
pub mod scroll;
pub mod selection;
pub mod service_worker;
pub mod shadow;
pub mod shared_worker;
pub mod storage;
pub mod streams;
mod structured;
pub mod stylesheet;
pub mod svg;
pub mod tables;
pub mod text_track;
pub mod traversal;
pub mod tree;
pub mod url;
pub mod urlpattern;
pub mod violation;
pub mod websocket;
pub mod webvtt;
pub mod wheel;
pub mod window;
pub mod worker;
pub mod xml;

use std::rc::Rc;

use bb_dom::Document;
use bb_js::{Value, Vm};
use bb_url::Url;

pub use host::{BoxInfo, Embedder, Host, NodeRef, OpenDisposition, ReadyState, StyleSource};

/// Instructions one script (or task) may run before it is stopped, so a runaway page can't
/// hang its tab.
pub const SCRIPT_FUEL: u64 = 2_000_000_000;

pub struct Window {
    pub vm: Vm,
    pub host: Rc<Host>,
}

fn report(vm: &mut Vm, e: Value) {
    events::report_exception(vm, e);
}

impl Window {
    /// A new window whose document (empty, at `url`) is document 0.
    pub fn new(url: Url, embedder: Rc<dyn Embedder>) -> Window {
        forms::install_validity_hooks();
        Self::build(url, embedder, None, class::Scope::Window)
    }

    /// A dedicated worker's global scope (HTML §10.2.4 "run a worker"), named `name`.
    pub fn new_worker(url: Url, embedder: Rc<dyn Embedder>, name: &str) -> Window {
        Self::build(url, embedder, Some(name), class::Scope::DedicatedWorker)
    }

    /// A service worker's global scope (Service Workers §4.1 ServiceWorkerGlobalScope).
    pub fn new_service_worker(url: Url, embedder: Rc<dyn Embedder>) -> Window {
        Self::build(url, embedder, Some(""), class::Scope::ServiceWorker)
    }

    /// A shared worker's global scope (HTML §10.2.1.3 SharedWorkerGlobalScope), named `name`.
    pub fn new_shared_worker(url: Url, embedder: Rc<dyn Embedder>, name: &str) -> Window {
        Self::build(url, embedder, Some(name), class::Scope::SharedWorker)
    }

    fn build(url: Url, embedder: Rc<dyn Embedder>, worker: Option<&str>, scope: class::Scope) -> Window {
        let mut doc = Document::new();
        doc.url = url.href();
        let host = Rc::new(Host::new(doc, url, embedder));
        if let Some(n) = worker {
            host.workers.borrow_mut().name = n.to_string();
            host.ready_state.set(ReadyState::Complete);
        }
        let mut vm = Vm::new();
        // HTML §8.1.4.7: the host tracks rejected promises without handlers.
        vm.promise_rejections = Some(Vec::new());
        // A worker may block (Atomics.wait); a window may not.
        vm.can_block = worker.is_some();
        vm.host = Some(host.clone());
        vm.host_exotic = Some(Rc::new(collections::Exotic));
        vm.host_shares = Some(host::shares);
        // Date's current time is the embedder's clock (its time origin plus now), so Date
        // and performance.now() agree, as in a browser. An embedder without a time origin
        // (the trait's default 0) leaves Date on the system clock.
        if host.embedder.time_origin_ms() > 0.0 {
            let clock_embedder = host.embedder.clone();
            vm.clock = Some(Rc::new(move || clock_embedder.time_origin_ms() + clock_embedder.now_ms()));
        }
        frames::init_top(&host);
        // Every window of the page holds objects for the collector.
        let family = host.frames.borrow().family.clone();
        let nodes = host.nodes.clone();
        vm.host_trace = Some(Box::new(move |out| {
            let mut live = Vec::new();
            for w in family.borrow().iter() {
                if let Some(h) = w.upgrade() {
                    let f = h.frames.borrow();
                    if !f.destroyed {
                        live.push(f.realm);
                        drop(f);
                        h.trace_own(out);
                    }
                }
            }
            nodes.trace(&|r| live.contains(&r), out);
        }));
        // A frame's realm the collector freed takes its documents with it.
        let nodes = host.nodes.clone();
        vm.host_realm_freed = Some(Box::new(move |realm| nodes.release(realm)));
        vm.host_trace_realm = Some(|host, out| {
            if let Some(host) = host.downcast_ref::<Host>() {
                host.trace(out);
            }
        });
        vm.host_report = Some(report);
        vm.host_refuses_code = Some(violation::blocks_eval);
        vm.host_serialize = Some(worker::host_serialize);
        vm.host_deserialize = Some(worker::host_deserialize);
        vm.host_deserialize_fields = Some(worker::host_deserialize_fields);
        vm.host_clone_error = Some(worker::clone_error);
        vm.host_transferable = Some(port::transferable);
        vm.host_platform_object = Some(streams::platform_object);
        vm.host_transfer = Some(port::transfer);
        vm.host_receive = Some(port::receive);
        vm.host_enqueue_task = Some(|vm, f| {
            if let Ok(h) = host::host(vm) {
                h.tasks.borrow_mut().push_back(host::Task::Call(f, Value::Undefined, Vec::new()));
            }
        });
        // HostLoadImportedModule: modules load through the embedder like classic scripts.
        // Specifiers resolve through the current window's import map (HTML §8.1.5.1); its
        // embedder fetches.
        vm.loader = Some(Box::new(|vm, spec, referrer| {
            let h = host::host(vm).map_err(|_| "no Web API host".to_string())?;
            let url = loader::resolve_module(&h, spec, referrer)?;
            let integrity = h.import_map.borrow().integrity(&url);
            let options = h.csp.borrow().imports_of(referrer, integrity);
            let src = loader::fetch_script_source(vm, &h, &url, true, encoding_rs::UTF_8, None, &options)?;
            h.csp.borrow_mut().ran(&url.href(), options);
            Ok((url.href(), src.into_bytes()))
        }));
        vm.resolver = Some(Box::new(|vm, spec, referrer| {
            let h = host::host(vm).map_err(|_| "no Web API host".to_string())?;
            loader::resolve_module(&h, spec, referrer).map(|u| u.href())
        }));
        host.window.set(Some(vm.realm.global));
        vm.window_proxy_target = Some(frames::proxy_target);
        if scope == class::Scope::Window {
            frames::attach_proxy(&mut vm, &host);
            history::document_shown(&mut vm, &host, None, history::Handling::Push);
        }
        class::install_scope(&mut vm, &host, scope);
        Window { vm, host }
    }

    /// Parse `html` as the document, running its scripts, up to DOMContentLoaded.
    /// The top-level document's navigation, for Navigation Timing: the fetch that brought
    /// it (None for a document that wasn't fetched) and the navigation's type
    /// ("navigate", "reload" or "back_forward"). Call before the document's scripts run.
    /// The window's time origin becomes the fetch's start (High Resolution Time §4: a
    /// document's time origin is its navigation's start).
    pub fn set_navigation(&self, fetch: Option<perf::NavFetch>, kind: &'static str) {
        if let Some(f) = &fetch {
            self.host.time_offset.set(f.start - self.host.embedder.time_origin_ms());
        }
        navigation::page_activated(&self.host, kind);
        let mut p = self.host.perf.borrow_mut();
        p.nav.fetch = fetch;
        p.nav.kind = kind;
    }

    pub fn load_html(&mut self, html: &str) {
        let h = self.host.clone();
        loader::load(&mut self.vm, &h, html);
        self.wait_for(std::slice::from_ref(&h));
        let r = focus::autofocus(&mut self.vm, &h);
        self.end_task(r);
    }

    /// Run the event loop until the documents of `windows` are parsed: tasks, timers and
    /// rendering updates, as their scripts and style sheets come in. If nothing moves for 30
    /// seconds, what they wait for is given up.
    fn wait_for(&mut self, windows: &[Rc<Host>]) {
        let busy = |h: &Rc<Host>| h.loading.busy() && !h.frames.borrow().destroyed;
        let mut last_frame = f64::NEG_INFINITY;
        let steps = || windows.iter().map(|h| h.loading.steps.get()).sum::<u64>();
        let mut moved = std::time::Instant::now();
        let mut seen = steps();
        while windows.iter().any(busy) {
            let mut ran = self.run_tasks();
            let now = self.host.embedder.now_ms();
            if now - last_frame >= 16.0 {
                last_frame = now;
                ran |= self.run_animation_frames();
            }
            if !ran {
                std::thread::sleep(std::time::Duration::from_micros(250));
            }
            // Timers and frames aren't what the parser waits for.
            if std::mem::replace(&mut seen, steps()) != seen {
                moved = std::time::Instant::now();
            }
            if moved.elapsed() > std::time::Duration::from_secs(30) {
                moved = std::time::Instant::now();
                windows.iter().filter(|h| busy(h)).for_each(|h| loader::give_up(h));
            }
        }
    }

    /// Fire the load event (after the embedder loaded the page's subresources).
    pub fn fire_load(&mut self) {
        let h = self.host.clone();
        loader::fire_load(&mut self.vm, &h);
    }

    /// Fetch the module graph of a worker's script `src` at `key`, whose static imports are its
    /// creator's requests. None: a module couldn't be fetched or parsed.
    pub(crate) fn prepare_worker_module(&mut self, src: &str, key: &str) -> Option<usize> {
        let id = self.vm.prepare_module(key, src).ok();
        self.host.csp.borrow_mut().creator = None;
        id
    }

    /// Run the module that `prepare_worker_module` made.
    pub(crate) fn run_worker_module(&mut self, id: usize) {
        loader::run_source(&mut self.vm, "", "", loader::RunKind::Prepared(id));
        let h = self.host.clone();
        loader::register_handlers(&mut self.vm, &h);
    }

    /// Run a classic script in the window (e.g. from a `javascript:` URL or a test).
    pub fn run_script(&mut self, src: &str) {
        self.begin_task();
        let key = self.host.url.borrow().href();
        loader::run_source(&mut self.vm, src, &key, loader::RunKind::Classic);
        let h = self.host.clone();
        loader::register_handlers(&mut self.vm, &h);
        self.end_task(Ok(()));
    }

    /// When the next timer is due (embedder clock, ms), if any, in any of the page's windows.
    pub fn next_timer_due(&self) -> Option<f64> {
        frames::family(&self.host)
            .iter()
            .flat_map(|h| {
                let timers = h.timers.borrow();
                timers.iter().map(|t| t.due).chain(refresh::due(h)).collect::<Vec<_>>()
            })
            .reduce(f64::min)
    }

    /// Whether a worker this global (or one of its frames) started is still running.
    pub fn has_live_workers(&self) -> bool {
        frames::family(&self.host).iter().any(|h| {
            let w = h.workers.borrow();
            w.workers.iter().any(|w| w.alive)
                || w.shared.iter().any(|s| s.running())
                || service_worker::live(h)
        })
    }

    /// Whether a WebSocket or EventSource of any of the page's windows is waiting on its
    /// connection, which runs in real time on a thread of its own (see
    /// `websocket::awaiting_network`, `eventsource::awaiting_network`).
    pub fn has_live_sockets(&self) -> bool {
        frames::family(&self.host)
            .iter()
            .any(|h| websocket::awaiting_network(h) || eventsource::awaiting_network(h))
    }

    /// Whether tasks are waiting (queued tasks or animation frame callbacks) in any window.
    pub fn has_tasks(&self) -> bool {
        self.has_queued_tasks() || self.has_animation_frames()
    }

    /// Whether tasks, messages or finished requests are waiting (animation frames aside, which
    /// wait for the next frame).
    pub fn has_queued_tasks(&self) -> bool {
        frames::family(&self.host).iter().any(|h| {
            !h.tasks.borrow().is_empty()
                || !h.pending.borrow().is_empty()
                || !h.keepalive_bytes.borrow().is_empty()
                || h.workers.borrow().has_messages()
                || port::has_messages(h)
                || idb::has_work(h)
        })
    }

    /// Whether animation frame callbacks are waiting in any window.
    pub fn has_animation_frames(&self) -> bool {
        frames::family(&self.host).iter().filter(|h| !render_blocking::blocked(h)).any(|h| {
            !h.frame_callbacks.borrow().is_empty()
                || h.fullscreen.borrow().has_pending()
                || scroll::has_work(h)
                || animation::has_work(h)
        })
    }

    /// Whether styles can have changed since animations and transitions last followed them, for
    /// an embedder that doesn't call [`Window::update_styles`] but runs frames.
    pub fn has_new_styles(&self) -> bool {
        let family = frames::family(&self.host);
        family.iter().any(|h| !render_blocking::blocked(h) && animation::stale(h))
    }

    /// Run queued tasks and the timers due now, in every window of the page (each in its
    /// realm); returns whether anything ran.
    pub fn run_tasks(&mut self) -> bool {
        let mut ran = false;
        for h in frames::family(&self.host) {
            let realm = h.frames.borrow().realm;
            let run = |vm: &mut Vm| {
                // Another window's script may have put nodes in this one's document.
                if !h.frames.borrow().destroyed {
                    loader::register_handlers(vm, &h);
                }
                run_host_tasks(vm, &h)
            };
            if Rc::ptr_eq(&h, &self.host) {
                ran |= run(&mut self.vm);
            } else {
                ran |= self.vm.try_in_realm(realm, run).unwrap_or(false);
            }
        }
        ran
    }

    /// The rendering update's script steps (HTML §8.1.7.3 "update the rendering") in every
    /// window: the fullscreen steps (Fullscreen §2), then the animation frame callbacks.
    pub fn run_animation_frames(&mut self) -> bool {
        let mut ran = false;
        // The frame's time, which each window has on its own clock (as performance.now()).
        let start = self.host.embedder.now_ms();
        let time = |h: &Host| start - h.time_offset.get();
        // Step 3: render-blocked documents take no part.
        let shown: Vec<Rc<Host>> =
            frames::family(&self.host).into_iter().filter(|h| !render_blocking::blocked(h)).collect();
        // HTML §8.1.7.3 "update the rendering": the focus fixup rule for each document
        // (a focused element a style change hid loses focus).
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            let realm = h.frames.borrow().realm;
            let main = h.main();
            let focused =
                h.docs.try_borrow().ok().and_then(|d| d.get(main as usize).and_then(|d| d.focused()));
            if focused.is_none() {
                continue;
            }
            self.vm.try_in_realm(realm, |vm| {
                begin_task(vm);
                let r = focus::fixup(vm, h, main);
                ran |= r.as_ref().is_ok_and(|&fixed| fixed);
                end_task(vm, h, r.map(|_| ()));
            });
        }
        // CSSOM View §13.2 "run the scroll steps".
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            if !scroll::has_work(h) {
                continue;
            }
            ran = true;
            let realm = h.frames.borrow().realm;
            self.vm.try_in_realm(realm, |vm| {
                begin_task(vm);
                let r = scroll::run_steps(vm, h);
                end_task(vm, h, r);
            });
        }
        // CSSOM View §4.2 "evaluate media queries and report changes".
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            let realm = h.frames.borrow().realm;
            self.vm.try_in_realm(realm, |vm| {
                // Only a window with a listened-to MediaQueryList has changes to report.
                if !media_query::has_lists(vm, h) {
                    return;
                }
                begin_task(vm);
                let r = media_query::report_changes(vm, h);
                ran |= r.as_ref().is_ok_and(|&fired| fired);
                end_task(vm, h, r.map(|_| ()));
            });
        }
        // Web Animations §4.13 "update animations and send events". (A timeline can have other
        // windows' animations.)
        for h in shown.iter() {
            animation::set_time(h, time(h));
        }
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            let realm = h.frames.borrow().realm;
            ran |= self.vm.try_in_realm(realm, |vm| animation::update(vm, h)).unwrap_or(false);
        }
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            if !h.fullscreen.borrow().has_pending() {
                continue;
            }
            ran = true;
            let realm = h.frames.borrow().realm;
            self.vm.try_in_realm(realm, |vm| {
                begin_task(vm);
                let r = fullscreen::run_steps(vm, h);
                end_task(vm, h, r);
            });
        }
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            let cbs = std::mem::take(&mut *h.frame_callbacks.borrow_mut());
            if cbs.is_empty() {
                continue;
            }
            ran = true;
            let realm = h.frames.borrow().realm;
            let now = time(h);
            for (_, f) in cbs {
                self.vm.try_in_realm(realm, |vm| {
                    begin_task(vm);
                    let r = vm.call(&f, Value::Undefined, vec![Value::Number(now)]).map(|_| ());
                    end_task(vm, h, r);
                });
            }
        }
        // Styles are updated for the frame, which can start animations.
        for h in &shown {
            animation::flush(&mut self.vm, h);
        }
        // Animations that wait to play do so from this frame, those of its callbacks too.
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            let realm = h.frames.borrow().realm;
            self.vm.try_in_realm(realm, |vm| animation::ready(vm, h));
        }
        // HTML §4.12.5.3: OffscreenCanvas objects push their bitmaps to their placeholder
        // canvases in the rendering update.
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            offscreen::push_frames(h);
        }
        // Paint Timing §4.2: each document's first paint and first contentful paint.
        for h in shown.iter().filter(|h| !h.frames.borrow().destroyed) {
            let realm = h.frames.borrow().realm;
            ran |= self.vm.try_in_realm(realm, |vm| paint::mark_paint_timing(vm, h)).unwrap_or(false);
            // Event Timing §4.7: the entries of the events dispatched since the last update.
            ran |= self.vm.try_in_realm(realm, |vm| event_timing::report(vm, h)).unwrap_or(false);
        }
        ran
    }

    /// Start, change and stop CSS animations and transitions by what the styles are now: before
    /// the embedder shows them.
    pub fn update_styles(&mut self) {
        for h in frames::family(&self.host).into_iter().filter(|h| !render_blocking::blocked(h)) {
            animation::flush(&mut self.vm, &h);
        }
    }

    fn begin_task(&mut self) {
        begin_task(&mut self.vm);
    }

    fn end_task(&mut self, r: Result<(), Value>) {
        let h = self.host.clone();
        end_task(&mut self.vm, &h, r);
    }

    /// Run the frame navigations waiting in the page's windows, and those they start, until
    /// none are left: the page's load waits for its frames (HTML §13.2.7 "the end").
    pub fn settle_frames(&mut self) {
        for _ in 0..=8 {
            let mut any = false;
            for h in frames::family(&self.host) {
                let navigates = |t: &host::Task| matches!(t, host::Task::Navigate(..));
                let waiting = h.tasks.borrow().iter().filter(|t| navigates(t)).count();
                any |= waiting > 0;
                let realm = h.frames.borrow().realm;
                // (One can drop those after it.)
                for _ in 0..waiting {
                    let next = {
                        let mut tasks = h.tasks.borrow_mut();
                        tasks.iter().position(navigates).and_then(|i| tasks.remove(i))
                    };
                    let Some(host::Task::Navigate(c, t, how, flags)) = next else { break };
                    self.vm.try_in_realm(realm, |vm| {
                        begin_task(vm);
                        let r = frames::navigate_now(vm, &h, c, t, how, flags);
                        end_task(vm, &h, r);
                    });
                }
            }
            // Frames whose parsers wait for a script: until those have come.
            let loading: Vec<Rc<Host>> = frames::family(&self.host)
                .into_iter()
                .filter(|h| h.loading.busy() && !Rc::ptr_eq(h, &self.host))
                .collect();
            self.wait_for(&loading);
            if !any && loading.is_empty() {
                break;
            }
        }
    }

    /// Show a document the embedder fetched in the frame of `container` in `parent`'s
    /// document (a link or form targeting the frame, or session history): see
    /// `frames::install`. `policies`: see `integrity_policy::headers`. Returns the frame's new
    /// window.
    pub fn load_frame(
        &mut self,
        parent: &Rc<Host>,
        container: bb_dom::NodeId,
        url: Url,
        content_type: &str,
        policies: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Option<Rc<Host>> {
        let realm = parent.frames.borrow().realm;
        let origin = frames::origin_for(parent, &url);
        self.vm
            .try_in_realm(realm, |vm| {
                begin_task(vm);
                let r = frames::install(vm, parent, container, url, content_type, policies, body, origin);
                end_task(vm, parent, Ok(()));
                r
            })
            .flatten()
    }

    /// Fire the submit event at form `form` of the window's document, with its submitter;
    /// false if a listener canceled it (HTML §4.10.21.3 "submit" step 6.3).
    pub fn fire_submit(&mut self, form: bb_dom::NodeId, submitter: Option<bb_dom::NodeId>) -> bool {
        let h = self.host.clone();
        self.begin_task();
        let r = events::fire_submit(
            &mut self.vm,
            &h,
            NodeRef { doc: h.main(), id: form },
            submitter.map(|id| NodeRef { doc: h.main(), id }),
        );
        let proceed = *r.as_ref().unwrap_or(&true);
        self.end_task(r.map(|_| ()));
        proceed
    }

    /// Set (`Some`) or remove an attribute of element `n` of the window's document through
    /// the DOM's "change an attribute" steps (records, reactions, element steps): for changes
    /// the browser makes itself, such as a summary click opening its details.
    pub fn set_attribute(&mut self, n: bb_dom::NodeId, name: &str, value: Option<&str>) {
        let h = self.host.clone();
        self.begin_task();
        let r =
            crate::mutation::set_or_remove(&mut self.vm, &h, NodeRef { doc: h.main(), id: n }, name, value);
        self.end_task(r);
    }

    /// HTML §4.10.21.2 "statically validate the constraints" of form `form` of the window's
    /// document (a submission is about to happen): its invalid controls, each with whether
    /// its `invalid` event wasn't canceled.
    pub fn invalid_controls(&mut self, form: bb_dom::NodeId) -> Vec<(bb_dom::NodeId, bool)> {
        let h = self.host.clone();
        self.begin_task();
        let mut out = Vec::new();
        let controls =
            h.docs.borrow().get(h.main() as usize).map(|d| d.form_controls(form)).unwrap_or_default();
        let mut r = Ok(());
        for c in controls {
            match forms::check_element(&mut self.vm, &h, NodeRef { doc: h.main(), id: c }) {
                Ok((true, _)) => {}
                Ok((false, shown)) => out.push((c, shown)),
                Err(e) => {
                    r = Err(e);
                    break;
                }
            }
        }
        self.end_task(r);
        out
    }

    /// The user follows a link or submits a form of window `source` (`by`: which) that navigates
    /// window `target` to `url`; `post`: with a POST request. The page may handle it itself
    /// (HTML §7.4.2.2 "navigate").
    pub fn user_navigates(
        &mut self,
        source: &Rc<Host>,
        target: &Rc<Host>,
        url: &bb_url::Url,
        post: bool,
        by: form_submission::NavSource,
    ) -> navigation::UserNavigation {
        let element = by.element.map(|id| NodeRef { doc: source.main(), id });
        let download = element.and_then(|n| {
            let docs = source.docs.try_borrow().ok()?;
            let d = docs.get(n.doc as usize)?;
            html::is_hyperlink(d, n.id).then(|| d.attr(n.id, "download").map(str::to_string))?
        });
        // (Its form's, if it is no link.)
        let submits = element.is_some_and(|n| {
            let docs = source.docs.try_borrow();
            docs.is_ok_and(|d| d.get(n.doc as usize).is_some_and(|d| !html::is_hyperlink(d, n.id)))
        });
        let by = navigation::Initiation {
            involvement: navigation::UserInvolvement::Activation,
            element,
            form: by.entries,
            download,
            ..Default::default()
        };
        self.begin_task();
        let refused = submits && violation::blocks_form(&mut self.vm, source, url);
        let outcome = match refused {
            true => navigation::UserNavigation::Handled,
            false => frames::user_navigates(&mut self.vm, source, target, url, post, by),
        };
        self.end_task(Ok(()));
        outcome
    }

    /// A focus change scripts made (`focus()`, `blur()`, the focused element removed): the
    /// element now focused (None: the viewport), once.
    pub fn take_focus_request(&self) -> Option<focus::FocusRequest> {
        self.host.focus_request.take()
    }

    /// Temporarily hand this page's shared VM to another live frame window. Callers must
    /// restore the original host after the interaction; documents remain owned by their hosts.
    pub fn retarget(&mut self, host: Rc<Host>) -> bool {
        if !self.vm.switch_realm(host.frames.borrow().realm) {
            return false;
        }
        self.host = host;
        true
    }

    /// The user moved focus (a click, Tab): the focus update steps with their events.
    pub fn focus_changed(&mut self, new: Option<bb_dom::NodeId>) {
        let h = self.host.clone();
        h.autofocus_processed.set(true);
        self.begin_task();
        let old = h.docs.borrow().get(h.main() as usize).and_then(|d| d.focused());
        let r = crate::focus::update(&mut self.vm, &h, h.main(), old, new);
        self.end_task(r);
        // Listeners may have moved it again; the embedder hears about that as a request.
    }

    /// Reset form `form` of the window's document (a reset button the user clicked, after
    /// its reset event): with its form-associated custom elements' callbacks.
    pub fn reset_form(&mut self, form: bb_dom::NodeId) {
        let h = self.host.clone();
        self.begin_task();
        let r = crate::forms::reset(&mut self.vm, &h, NodeRef { doc: h.main(), id: form });
        self.end_task(r);
    }

    /// A captured script form request for the embedder's top-level navigable.
    /// Existing frame targets navigate through the page's normal task queue instead.
    pub fn take_form_submission(&self) -> Option<form_submission::FormSubmission> {
        self.host.pending_submit.borrow_mut().take()
    }

    /// Dispatch a trusted event at node `target` of the window's document (or at the window
    /// when `target` is None); `fields` sets the event's init fields. Returns false if a
    /// listener canceled it (the embedder then skips the default action).
    pub fn dispatch_ui(
        &mut self,
        class: class::C,
        ty: &str,
        target: Option<bb_dom::NodeId>,
        bubbles: bool,
        cancelable: bool,
        fields: &[(&str, Value)],
    ) -> bool {
        let h = self.host.clone();
        let field = |name: &str| match fields.iter().find(|(k, _)| *k == name) {
            Some((_, Value::String(s))) => Some(bb_js::vm::to_rust(s)),
            _ => None,
        };
        if auxiliary::triggers_activation(ty, field("key").as_deref(), field("pointerType").as_deref()) {
            auxiliary::notify(&h);
        }
        self.begin_task();
        let e = events::trusted_event(&mut self.vm, &h, class, ty, bubbles, cancelable);
        for (k, v) in fields {
            events::set_field(&mut self.vm, e, k, v.clone());
        }
        let t = match target {
            Some(n) => host::wrap(&mut self.vm, &h, NodeRef { doc: h.main(), id: n }),
            None => Ok(h.window.get().map_or(Value::Undefined, Value::Object)),
        };
        let r = popover::pointer_event(&mut self.vm, &h, ty, target, e);
        let r = match (r, t) {
            (Ok(()), Ok(_)) if events::click_is_lost(&h, ty, target) => Ok(false),
            (Ok(()), Ok(t)) => events::dispatch(&mut self.vm, &h, e, t),
            (Err(e), _) | (_, Err(e)) => Err(e),
        };
        let proceed = *r.as_ref().unwrap_or(&true);
        let r = r.and_then(|_| {
            popover::input_event(&mut self.vm, &h, ty, field("key").as_deref(), target, proceed)
        });
        let r = r.and_then(|_| fullscreen::key_event(&mut self.vm, &h, ty, field("key").as_deref()));
        self.end_task(r);
        proceed
    }

    /// Traverse the page's session history by `delta` (the browser's Back and Forward
    /// between entries the page made), in a task.
    pub fn traverse_history(&mut self, delta: i64) {
        let h = self.host.clone();
        history::traverse(&h, delta, None);
    }

    /// Whether scripts changed the DOM since the last call (the embedder restyles).
    pub fn take_dirty(&self) -> bool {
        self.host.take_dirty()
    }

    /// The window's document, for the embedder to read.
    pub fn document(&self) -> std::cell::Ref<'_, Document> {
        let main = self.host.main() as usize;
        std::cell::Ref::map(self.host.docs.borrow(), |d| &d[main])
    }

    /// Swap the window's document with `doc` (the embedder lends its document for layout).
    pub fn swap_document(&self, doc: &mut Document) {
        std::mem::swap(&mut self.host.docs.borrow_mut()[self.host.main() as usize], doc);
    }

    /// Lines written to the console (and uncaught errors), taken.
    pub fn take_console(&self) -> Vec<String> {
        std::mem::take(&mut *self.host.console.borrow_mut())
    }
}

fn begin_task(vm: &mut Vm) {
    vm.terminated = false;
    vm.fuel = Some(SCRIPT_FUEL);
}

fn end_task(vm: &mut Vm, h: &Rc<Host>, r: Result<(), Value>) {
    if let Err(e) = r {
        if vm.terminated {
            log::warn!("a task ran too long and was stopped");
        } else {
            events::report_exception(vm, e);
        }
    }
    vm.terminated = false;
    vm.run_jobs();
    vm.terminated = false;
    idb::cleanup(h);
    events::track_rejections(vm, h);
    ce::flush(vm, h);
    loader::register_handlers(vm, h);
    if let Err(e) = cssom::note_style_blocks(vm, h) {
        events::report_exception(vm, e);
    }
    if let Err(e) = focus::autofocus(vm, h) {
        events::report_exception(vm, e);
    }
    // A frame's own navigation (location.href = …) is its parent's to do.
    if frames::parent_of(h).is_some() {
        let to = h.pending_navigation.borrow_mut().take();
        if let Some((url, replace)) = to {
            if let Ok(url) = bb_url::Url::parse(&url) {
                frames::navigate_with(vm, h, h, url, replace);
            }
        }
    }
}

/// One window's queued tasks, messages, finished requests and due timers (HTML §8.1.7.3).
fn run_host_tasks(vm: &mut Vm, h: &Rc<Host>) -> bool {
    let mut ran = false;
    animation::new_task(h);
    // Tasks that queue tasks run on here. A navigation takes network time in a browser, so
    // one runs per call and the next waits, with the timers and the embedder taking their
    // turn: a frame that reloads itself in a loop can't starve the rest. Past 10,000
    // tasks, the rest wait as well.
    let mut budget = 10_000usize;
    let mut navigated = false;
    loop {
        if h.frames.borrow().destroyed {
            return ran;
        }
        if budget == 0 {
            break;
        }
        budget -= 1;
        let task = {
            let mut tasks = h.tasks.borrow_mut();
            // The hashchange event of one traversal comes before the next one.
            let hash_change = match tasks.front() {
                Some(host::Task::Traverse(..)) => {
                    tasks.iter().position(|t| matches!(t, host::Task::HashChange(..)))
                }
                _ => None,
            };
            tasks.remove(hash_change.unwrap_or(0))
        };
        let Some(task) = task else { break };
        if matches!(task, host::Task::Navigate(..) | host::Task::NavigateTop(..)) {
            if navigated {
                h.tasks.borrow_mut().push_front(task);
                break;
            }
            navigated = true;
        }
        // A traversal takes a moment too: what the tasks before it told other windows arrives
        // first.
        if ran && matches!(task, host::Task::Traverse(..)) {
            h.tasks.borrow_mut().push_front(task);
            break;
        }
        ran = true;
        begin_task(vm);
        let r = match task {
            host::Task::Call(f, this, args) => vm.call(&f, this, args).map(|_| ()),
            host::Task::Event(t, ty, bubbles, cancelable) => {
                events::fire(vm, h, t, &ty, bubbles, cancelable).map(|_| ())
            }
            host::Task::Script(s) => {
                loader::run_script_task(vm, h, s);
                Ok(())
            }
            host::Task::Fetch(id, req) => {
                let r = net::fetch_now(vm, h, *req);
                net::complete(vm, h, id, r)
            }
            host::Task::FetchResult(id, result) => net::complete(vm, h, id, *result),
            host::Task::Read(t) => blob::run_read_task(vm, h, *t),
            host::Task::Message(t, s, origin, from) => {
                worker::deliver_window_message(vm, h, t, *s, &origin, from)
            }
            host::Task::Navigate(container, target, how, flags) => {
                frames::navigate_now(vm, h, container, target, how, flags)
            }
            host::Task::Submit(form, target, submission, by) => {
                frames::submit_now(vm, h, form, target, submission, *by)
            }
            host::Task::Toggle(n, seq) => details::run_toggle(vm, h, n, seq),
            host::Task::PopoverToggle(n, seq) => popover::run_toggle(vm, h, n, seq),
            host::Task::DialogToggle(n, seq) => dialog::run_toggle(vm, h, n, seq),
            host::Task::DialogClose(n) => dialog::run_close(vm, h, n),
            host::Task::Select(n) => forms::run_select(vm, h, n),
            host::Task::ImageLoad(n, generation) => image::run_load(vm, h, n, generation),
            host::Task::NavigateTop(target, how) => auxiliary::navigate_now(vm, h, target, how),
            host::Task::Traverse(jump, source) => history::traverse_now(vm, h, jump, source),
            host::Task::Storage(change) => storage::fire(vm, h, *change),
            host::Task::HashChange(old, new) => history::fire_hashchange(vm, h, &old, &new),
            host::Task::Pointer(act) => {
                pointer::act(vm, h, *act);
                Ok(())
            }
            host::Task::Refused(r) => {
                violation::refused(vm, h, *r);
                Ok(())
            }
            host::Task::Parser => {
                loader::run_parser_task(vm, h);
                Ok(())
            }
            host::Task::Close => {
                auxiliary::close_now(vm, h);
                Ok(())
            }
        };
        end_task(vm, h, r);
    }
    // Messages and errors from this global's workers, and messages to its ports.
    if worker::poll(vm, h) {
        ran = true;
    }
    if shared_worker::poll(vm, h) {
        ran = true;
    }
    if service_worker::poll(vm, h) {
        ran = true;
    }
    if port::poll(vm, h) {
        ran = true;
    }
    if port::poll_broadcasts(vm, h) {
        ran = true;
    }
    if websocket::poll(vm, h) {
        ran = true;
    }
    if eventsource::poll(vm, h) {
        ran = true;
    }
    if idb::poll(vm, h) {
        ran = true;
    }
    // Background requests that finished.
    for (id, r) in h.embedder.poll_fetches() {
        ran = true;
        begin_task(vm);
        let r = net::complete(vm, h, id, r);
        end_task(vm, h, r);
    }
    if refresh::run(vm, h) {
        ran = true;
    }
    // Timers in due order (HTML §8.6 step 12: by due time, then by when they were set).
    loop {
        let now = h.embedder.now_ms();
        let next = {
            let timers = h.timers.borrow();
            timers
                .iter()
                .filter(|t| t.due <= now)
                .min_by(|a, b| a.due.total_cmp(&b.due).then(a.seq.cmp(&b.seq)))
                .map(|t| t.id)
        };
        let Some(id) = next else { break };
        let (cb, args, nesting) = {
            let mut timers = h.timers.borrow_mut();
            let Some(i) = timers.iter().position(|t| t.id == id) else { break };
            let t = &mut timers[i];
            let cb = (t.callback.clone(), t.args.clone(), t.nesting);
            match t.interval {
                Some(iv) => {
                    // Each repetition is one level deeper (HTML §8.6 step 10).
                    let iv = if t.nesting > 5 && iv < 4.0 { 4.0 } else { iv };
                    t.nesting += 1;
                    t.due = now + iv.max(1.0);
                    let seq = h.timer_seq.get();
                    h.timer_seq.set(seq + 1);
                    t.seq = seq;
                }
                None => {
                    timers.remove(i);
                }
            }
            cb
        };
        ran = true;
        begin_task(vm);
        let outer = h.timer_nesting.replace(Some(nesting));
        let r = match cb {
            // HTML §8.1.4.4 "check if we can run script".
            Value::String(_) if !sandbox::scripting(h) => Ok(()),
            Value::String(s) => {
                let src = bb_js::vm::to_rust(&s);
                let key = h.url.borrow().href();
                vm.run_script_at(&src, Some(&key)).map(|_| ())
            }
            f => vm.call(&f, Value::Undefined, args).map(|_| ()),
        };
        // The microtask checkpoint is part of the timer's task.
        end_task(vm, h, r);
        h.timer_nesting.set(outer);
    }
    ran
}
