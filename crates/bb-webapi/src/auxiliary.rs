//! Auxiliary windows: `window.open`, `window.close` and `window.opener` (HTML §7.2.2.1), the
//! rules for choosing a navigable (HTML §7.3.1.7), and the user activation model (HTML §6.4.3)
//! that decides when a page may open one.
//!
//! A window that script opens is a new top-level traversable in the page's VM. It joins the
//! page's family of windows, so the page's event loop runs its tasks and the collector sees it.
//! It gets a realm and a [`Host`] of its own and records its opener's navigable.
//!
//! The window starts with an initial about:blank document, which has its creator's origin.
//! Its navigations load here (`Task::NavigateTop`), like a frame's. Each one replaces the
//! window's host with a new one for the new document; the navigable, with its opener and
//! name, stays.
//!
//! The embedder decides where such a window goes (`Embedder::open_auxiliary`). A browser
//! that can't show it can open the URL in a tab of its own (window.open then returns null,
//! as for `noopener`) or block it.
//!
//! Not done yet: the `unload` and `pagehide` events when a window closes (frames don't fire
//! them either), the opener policy, popup window features (size and position), and
//! script-closing the page's own top-level window when its session history has one entry.

use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use bb_js::vm::heap::{NativeCall, Prop};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::exception::throw;
use crate::frames::{self, FrameOrigin, Nav, NavTarget};
use crate::host::*;

type R = JsResult<Value>;

/// HTML §6.4.3 "transient activation duration": how long after a user's input a window has
/// transient activation (a few seconds, as the standard suggests).
const TRANSIENT_ACTIVATION_MS: f64 = 5000.0;

/// Browsing context groups made for windows opened with noopener (0 is every page's own).
static NEXT_GROUP: AtomicU64 = AtomicU64::new(1);

// ---- user activation (HTML §6.4.3) ----

/// Whether a trusted event is an "activation-triggering input event": keydown (not Escape),
/// mousedown, pointerdown from a mouse, pointerup from another pointer, and touchend.
pub fn triggers_activation(ty: &str, key: Option<&str>, pointer_type: Option<&str>) -> bool {
    match ty {
        "keydown" => key != Some("Escape"),
        "mousedown" | "touchend" => true,
        "pointerdown" => pointer_type == Some("mouse"),
        "pointerup" => pointer_type != Some("mouse"),
        _ => false,
    }
}

/// A window gets the activation: its last activation timestamp, and its close watcher
/// manager hears of it (HTML §6.9 "notify the close watcher manager about user activation").
fn stamp(h: &Host, t: f64) {
    h.frames.borrow_mut().last_activation = t;
    crate::close_watcher::notify_activation(h);
}

/// HTML §6.4.3 "activation notification" for window `h`'s document: it, its ancestors' windows
/// and its same-origin descendants' windows get the time as their last activation timestamp.
pub fn notify(h: &Rc<Host>) {
    let now = h.embedder.now_ms();
    stamp(h, now);
    let mut up = frames::parent_of(h);
    while let Some((p, _)) = up {
        stamp(&p, now);
        up = frames::parent_of(&p);
    }
    let mut stack: Vec<Rc<Host>> = frames::children(h).into_iter().map(|(_, k)| k).collect();
    while let Some(k) = stack.pop() {
        if frames::same_origin(h, &k) {
            stamp(&k, now);
        }
        stack.extend(frames::children(&k).into_iter().map(|(_, c)| c));
    }
}

/// Whether window `h` has transient activation (HTML §6.4.3).
pub fn has_transient(h: &Host) -> bool {
    let last = h.frames.borrow().last_activation;
    let now = h.embedder.now_ms();
    last.is_finite() && now >= last && now < last + TRANSIENT_ACTIVATION_MS
}

/// Whether window `h` has sticky activation (HTML §6.4.3).
pub fn has_sticky(h: &Host) -> bool {
    h.frames.borrow().last_activation != f64::INFINITY
}

/// HTML §6.4.3 "consume user activation": every window of `h`'s top-level traversable's tree
/// that was ever activated loses its transient activation (keeping sticky activation).
pub fn consume(h: &Rc<Host>) {
    let mut stack = vec![frames::top_of(h)];
    while let Some(w) = stack.pop() {
        if has_sticky(&w) {
            w.frames.borrow_mut().last_activation = f64::NEG_INFINITY;
        }
        stack.extend(frames::children(&w).into_iter().map(|(_, c)| c));
    }
}

// ---- navigables ----

/// The window of `h`'s top-level traversable's opener browsing context, if it is still open
/// (a frame's own navigable has none).
pub fn opener_of(h: &Host) -> Option<Rc<Host>> {
    let nav = h.frames.borrow().nav.opener.borrow().upgrade()?;
    nav.host()
}

/// The browsing context group of `h`'s top-level traversable.
fn group_of(h: &Rc<Host>) -> u64 {
    frames::top_of(h).frames.borrow().nav.group.get()
}

/// The page's own top-level window (the first of the family), whose embedder decides about
/// new windows.
fn page_of(h: &Rc<Host>) -> Rc<Host> {
    frames::family(h).into_iter().next().unwrap_or_else(|| h.clone())
}

/// HTML §7.3.1.1 "familiar with": whether code in `a` may find and close `b`.
fn familiar(a: &Rc<Host>, b: &Rc<Host>) -> bool {
    fn go(a: &Rc<Host>, b: &Rc<Host>, depth: u32) -> bool {
        if frames::same_origin(a, b) || Rc::ptr_eq(&frames::top_of(a), b) {
            return true;
        }
        if frames::parent_of(b).is_none() {
            // An auxiliary window, if `a` is familiar with its opener.
            return depth < 16 && opener_of(b).is_some_and(|o| go(a, &o, depth + 1));
        }
        let mut up = frames::parent_of(b);
        while let Some((p, _)) = up {
            if frames::same_origin(a, &p) {
                return true;
            }
            up = frames::parent_of(&p);
        }
        false
    }
    go(a, b, 0)
}

/// A window of `source`'s browsing context group named `name` that `source` is familiar with
/// (HTML §7.3.1.7 step 5).
fn find_named(source: &Rc<Host>, name: &str) -> Option<Rc<Host>> {
    let group = group_of(source);
    frames::family(source)
        .into_iter()
        .filter(|w| !w.frames.borrow().nav.closing.get())
        .find(|w| w.misc_str("window.name") == name && group_of(w) == group && familiar(source, w))
}

// ---- window.open (HTML §7.2.2.1) ----

/// HTML §7.2.2.1 "tokenize the features argument".
pub fn tokenize_features(features: &str) -> Vec<(String, String)> {
    fn separator(c: char) -> bool {
        c.is_ascii_whitespace() || c == '=' || c == ','
    }
    let chars: Vec<char> = features.chars().collect();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let mut value = String::new();
        while i < chars.len() && separator(chars[i]) {
            i += 1;
        }
        let start = i;
        while i < chars.len() && !separator(chars[i]) {
            i += 1;
        }
        let name = chars[start..i].iter().collect::<String>().to_ascii_lowercase();
        // "normalize the feature name"
        let name = match name.as_str() {
            "screenx" => "left".to_string(),
            "screeny" => "top".to_string(),
            "innerwidth" => "width".to_string(),
            "innerheight" => "height".to_string(),
            _ => name,
        };
        // Skip to the first '=', but not past a ',' or a non-separator.
        while i < chars.len() && chars[i] != '=' {
            if chars[i] == ',' || !separator(chars[i]) {
                break;
            }
            i += 1;
        }
        if i < chars.len() && separator(chars[i]) {
            // Skip to the first non-separator, but not past a ','.
            while i < chars.len() && separator(chars[i]) {
                if chars[i] == ',' {
                    break;
                }
                i += 1;
            }
            let start = i;
            while i < chars.len() && !separator(chars[i]) {
                i += 1;
            }
            value = chars[start..i].iter().collect::<String>().to_ascii_lowercase();
        }
        if !name.is_empty() {
            match out.iter_mut().find(|(n, _)| *n == name) {
                Some(entry) => entry.1 = value,
                None => out.push((name, value)),
            }
        }
    }
    out
}

/// HTML §7.2.2.1 "parse a boolean feature".
fn boolean_feature(value: &str) -> bool {
    if value.is_empty() || value == "yes" || value == "true" {
        return true;
    }
    // "the rules for parsing integers", 0 on an error.
    parse_integer(value).unwrap_or(0) != 0
}

/// HTML §7.2.2.1 "check if a popup window is requested": whether window `h`'s top-level
/// traversable was opened by window.open with size or position features (and not with
/// `popup=0`), which makes its BarProp objects invisible.
pub fn is_popup(h: &Rc<Host>) -> bool {
    frames::top_of(h).frames.borrow().nav.popup.get()
}

/// HTML §2.3.4.1 "rules for parsing integers" (None on an error).
fn parse_integer(value: &str) -> Option<i64> {
    let s = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (negative, rest) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let n = digits.parse::<i64>().unwrap_or(i64::MAX);
    Some(if negative { -n } else { n })
}

/// HTML §7.2.2.1 "check if a popup window is requested".
fn popup_requested(features: &[(String, String)]) -> bool {
    if features.is_empty() {
        return false;
    }
    let set = |name: &str, default: bool| {
        features.iter().find(|(n, _)| n == name).map_or(default, |(_, v)| boolean_feature(v))
    };
    if features.iter().any(|(n, _)| n == "popup") {
        return set("popup", false);
    }
    if !set("location", false) && !set("toolbar", false) {
        return true;
    }
    !set("menubar", false) || !set("resizable", true) || !set("scrollbars", false) || !set("status", false)
}

/// CSSOM View §4 "the features argument to the open() method": the new window's viewport
/// size and screen position. Errors count as 0; sizes are clamped to at least 100 px, as
/// browsers do (the clamping is the user agent's choice).
fn apply_features(nav: &Nav, features: &[(String, String)]) {
    let get = |name: &str| {
        features.iter().find(|(n, _)| n == name).map(|(_, v)| parse_integer(v).unwrap_or(0) as f64)
    };
    let size = |v: Option<f64>| v.map(|x| x.clamp(100.0, 100_000.0));
    nav.popup.set(popup_requested(features));
    nav.size.set((size(get("width")), size(get("height"))));
    // A window is kept on the screen: negative positions are 0.
    nav.position.set((get("left").unwrap_or(0.0).max(0.0), get("top").unwrap_or(0.0).max(0.0)));
}

/// What the rules for choosing a navigable chose.
enum Chosen {
    Existing(Rc<Host>),
    New,
}

/// window.open(url, target, features): HTML §7.2.2.1 "window open steps".
pub fn open(vm: &mut Vm, c: NativeCall) -> R {
    let here = host(vm)?;
    // The entry global's document is the source (its navigable chooses, and opens).
    let source = vm.realm_host::<Host>(vm.entry_realm()).unwrap_or_else(|| here.clone());
    let url = match c.arg(0) {
        Value::Undefined => String::new(),
        // USVString: lone surrogates become U+FFFD.
        v => rstr(vm, &v)?,
    };
    let target = match c.arg(1) {
        Value::Undefined => "_blank".to_string(),
        v => rstr(vm, &v)?,
    };
    let features = match c.arg(2) {
        Value::Undefined => String::new(),
        v => rstr(vm, &v)?,
    };
    if source.frames.borrow().destroyed {
        return Ok(Value::Null);
    }
    let url_record = if url.is_empty() {
        None
    } else {
        match crate::host::encoding_parse_url(&source, source.main(), &url) {
            Some(u) => Some(u),
            None => return throw(vm, "SyntaxError", &format!("'{url}' is not a valid URL")),
        }
    };
    let target = if target.is_empty() { "_blank".to_string() } else { target };
    let mut tokenized = tokenize_features(&features);
    let feature = |name: &str| tokenized.iter().find(|(n, _)| n == name).map(|(_, v)| boolean_feature(v));
    let noreferrer = feature("noreferrer").unwrap_or(false);
    let noopener = noreferrer || feature("noopener").unwrap_or(false);
    // Both are removed before the popup check.
    tokenized.retain(|(n, _)| n != "noopener" && n != "noreferrer");

    if let Chosen::Existing(w) = choose(&source, &target) {
        if let Some(u) = url_record {
            if !crate::sandbox::Source::of(&source).may_navigate(&w) {
                return crate::sandbox::refuse_navigation(vm);
            }
            frames::navigate(vm, &source, &w, u);
        }
        return if noopener { Ok(Value::Null) } else { frames::proxy_for(vm, &here, &w) };
    }
    match open_new(vm, &source, url_record, &target, noopener, noreferrer, &tokenized) {
        Some(w) if !noopener => frames::proxy_for(vm, &here, &w),
        _ => Ok(Value::Null),
    }
}

/// HTML §7.3.1.7 "the rules for choosing a navigable".
fn choose(source: &Rc<Host>, target: &str) -> Chosen {
    match target.to_ascii_lowercase().as_str() {
        "" | "_self" => Chosen::Existing(source.clone()),
        "_parent" => Chosen::Existing(frames::parent_of(source).map_or_else(|| source.clone(), |(p, _)| p)),
        "_top" => Chosen::Existing(frames::top_of(source)),
        "_blank" => Chosen::New,
        _ => find_named(source, target).map_or(Chosen::New, Chosen::Existing),
    }
}

/// HTML §4.6.4 "follow the hyperlink" to `url` in the window of `source` that `target` names,
/// or in a new one. `rel`: the link's link types.
pub(crate) fn follow_hyperlink(vm: &mut Vm, source: &Rc<Host>, url: Url, target: &str, rel: &str) {
    if matches!(choose(source, target), Chosen::Existing(_)) {
        if let Some(w) = frames::existing_target(source, target) {
            frames::navigate(vm, source, &w, url);
        }
        return;
    }
    let has = |ty: &str| rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case(ty));
    // "Get an element's noopener".
    let noreferrer = has("noreferrer");
    let noopener = noreferrer || has("noopener") || !has("opener") && target.eq_ignore_ascii_case("_blank");
    open_new(vm, source, Some(url), target, noopener, noreferrer, &[]);
}

/// Open a window for `url` (None: about:blank) named `target`, as window `source` asks, if the
/// sandbox and the embedder allow it. None too if the embedder shows it elsewhere.
fn open_new(
    vm: &mut Vm,
    source: &Rc<Host>,
    url: Option<Url>,
    target: &str,
    noopener: bool,
    noreferrer: bool,
    features: &[(String, String)],
) -> Option<Rc<Host>> {
    // §7.3.1.7 step 8: the sandboxed auxiliary navigation browsing context flag.
    if crate::sandbox::has(source, crate::sandbox::POPUPS) {
        source.console.borrow_mut().push("the sandbox blocked a popup".into());
        return None;
    }
    let shown = url.clone().unwrap_or_else(|| Url::parse("about:blank").expect("about:blank parses"));
    let activated = has_transient(source);
    let page = page_of(source);
    match page.embedder.open_auxiliary(&shown, activated) {
        OpenDisposition::Window => {}
        OpenDisposition::Elsewhere if crate::script_url::is(&shown) => {
            // The script would run in the opener's page, which the new window isn't part of.
            source.console.borrow_mut().push("a javascript: URL can't run in a new tab yet".into());
            return None;
        }
        OpenDisposition::Elsewhere => {
            if activated {
                consume(source);
            }
            page.pending_popups.borrow_mut().push((shown, crate::sandbox::popup_flags(source)));
            return None;
        }
        OpenDisposition::Blocked => {
            source.console.borrow_mut().push(format!("a popup was blocked ({})", shown.href()));
            return None;
        }
    }
    if activated {
        consume(source);
    }
    let name = if target.eq_ignore_ascii_case("_blank") { "" } else { target };
    let w = create(vm, source, name, noopener, features)?;
    if let Some(u) = url.filter(|u| u.href() != "about:blank") {
        let mut t = frames::navigation_target(vm, source, u);
        if let NavTarget::Request(r) = &mut t {
            if noreferrer {
                r.referrer = None;
                r.referrer_policy = "no-referrer".into();
            }
        }
        w.tasks.borrow_mut().push_back(Task::NavigateTop(t, crate::history::Handling::Push));
    }
    Some(w)
}

/// HTML §7.3.1.4 "create a new top-level traversable" for window.open from `source`, with its
/// initial about:blank document (of the opener's origin; an opaque one without an opener).
fn create(
    vm: &mut Vm,
    source: &Rc<Host>,
    name: &str,
    noopener: bool,
    features: &[(String, String)],
) -> Option<Rc<Host>> {
    let nav = Nav::new();
    nav.auxiliary.set(true);
    apply_features(&nav, features);
    let initiator = if noopener {
        nav.group.set(NEXT_GROUP.fetch_add(1, Ordering::Relaxed));
        frames::Initiator::own(FrameOrigin::opaque())
    } else {
        nav.group.set(group_of(source));
        *nav.opener.borrow_mut() = Rc::downgrade(&source.frames.borrow().nav);
        crate::storage::copy_session(source, &nav);
        frames::Initiator::of(source)
    };
    // "The rules for choosing a navigable": what the opener's sandbox means for the window.
    if crate::sandbox::has(source, crate::sandbox::NAVIGATION) {
        *nav.permitted_navigator.borrow_mut() = Rc::downgrade(&source.frames.borrow().nav);
    }
    let sandbox = crate::sandbox::popup_flags(source);
    nav.sandbox.set(sandbox);
    let blank = Url::parse("about:blank").expect("about:blank parses");
    let w = frames::create_host(vm, source, None, nav, blank, initiator, sandbox)?;
    w.frames.borrow_mut().initial_blank = true;
    if !noopener {
        // The document's about base URL is its creator's base URL.
        let base = base_url(source, source.main());
        w.inherited_base.borrow_mut().insert(w.main(), base);
        w.set_misc_str("document.referrer", &source.url.borrow().href());
    }
    crate::history::document_shown(&w, crate::history::Handling::Push);
    w.set_misc_str("window.name", name);
    let popups = source.frames.borrow().popups.clone();
    popups.borrow_mut().push(w.clone());
    let realm = w.frames.borrow().realm;
    vm.try_in_realm(realm, |vm| {
        crate::loader::load(vm, &w, "");
        w.ready_state.set(ReadyState::Complete);
    });
    Some(w)
}

/// Run a `Task::NavigateTop` of auxiliary window `h`: fetch the document, and show it in a new
/// window that replaces `h` in its navigable.
pub fn navigate_now(
    vm: &mut Vm,
    h: &Rc<Host>,
    target: NavTarget,
    handling: crate::history::Handling,
) -> JsResult<()> {
    let nav = h.frames.borrow().nav.clone();
    let (target, reply) = target.split();
    let script = target.is_script();
    if h.frames.borrow().destroyed || nav.closing.get() || !nav.auxiliary.get() && !script {
        return Ok(());
    }
    let (snapshot, sandbox) = if script {
        (h.frames.borrow().blob_document.clone(), crate::sandbox::flags(h))
    } else {
        (target.snapshot(h), nav.sandbox.get())
    };
    let loaded = match target {
        NavTarget::Script { url, by, .. } => {
            crate::script_url::navigate_top(vm, h, &url, by.as_ref()).map(|doc| (doc, None))
        }
        target => frames::load(vm, h, target, "document", sandbox),
    };
    let Some(((url, content_type, body, initiator, headers), controller)) = loaded else {
        return Ok(());
    };
    // The fetch ran script-free, but check again: a nested event loop isn't run here.
    if h.frames.borrow().destroyed || nav.closing.get() {
        return Ok(());
    }
    let has_opener = nav.opener.borrow().upgrade().is_some();
    // HTML §7.4.6.1 "unload a document" (the initial about:blank's window may be taken over).
    if !h.frames.borrow().initial_blank {
        unload(vm, h);
        if h.frames.borrow().destroyed || nav.closing.get() {
            return Ok(());
        }
    }
    let Some(w) = frames::create_host(vm, h, None, nav, url, initiator, sandbox) else { return Ok(()) };
    headers.apply(&w);
    if let Some((worker, client_id)) = controller {
        crate::service_worker::set_initial_controller(&w, worker, client_id);
    }
    crate::service_worker::document_created(&w);
    w.frames.borrow_mut().blob_document = snapshot;
    // HTML §7.4.6.2 "finalize a cross-document navigation" step 3: a window without an opener
    // loses its name when a document of another origin is shown.
    if has_opener || frames::same_origin(h, &w) || h.frames.borrow().initial_blank {
        w.set_misc_str("window.name", &h.misc_str("window.name"));
    }
    let popups = h.frames.borrow().popups.clone();
    for p in popups.borrow_mut().iter_mut() {
        if Rc::ptr_eq(p, h) {
            *p = w.clone();
        }
    }
    crate::history::document_shown(&w, crate::history::handling_for(h, handling));
    frames::carry_over(vm, h, &w);
    frames::destroy(vm, h);
    frames::show_document(vm, &w, &content_type.to_ascii_lowercase(), body, None);
    if let Some(reply) = reply {
        reply.finish(&w);
    }
    Ok(())
}

// ---- window.close and window.opener ----

/// HTML §7.2.2.1 close() of window `t`, called by code of window `source`: a script-closable
/// top-level window that `source` is familiar with closes in a task.
pub fn close(source: &Rc<Host>, t: &Rc<Host>) {
    let nav = t.frames.borrow().nav.clone();
    if t.frames.borrow().destroyed || nav.closing.get() || frames::parent_of(t).is_some() {
        return;
    }
    if !crate::sandbox::Source::of(source).may_navigate(t) {
        source.console.borrow_mut().push("the sandbox blocked closing a window".into());
        return;
    }
    if !nav.auxiliary.get() || !familiar(source, t) {
        source
            .console
            .borrow_mut()
            .push("Scripts may close only the windows that were opened by them.".into());
        return;
    }
    nav.closing.set(true);
    t.tasks.borrow_mut().push_back(Task::Close);
}

/// The window's close() method.
pub fn close_method(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    let source = vm.realm_host::<Host>(vm.caller_realm).unwrap_or_else(|| h.clone());
    close(&source, &h);
    Ok(Value::Undefined)
}

/// Run a `Task::Close`: HTML §7.3.1.6 "close a top-level traversable" (destroy it; its
/// global objects stay usable for code that kept them, and report `closed`).
pub fn close_now(vm: &mut Vm, h: &Rc<Host>) {
    if h.frames.borrow().destroyed {
        return;
    }
    unload(vm, h);
    frames::destroy(vm, h);
    let popups = h.frames.borrow().popups.clone();
    popups.borrow_mut().retain(|p| !Rc::ptr_eq(p, h));
}

/// HTML §7.4.6.1 "unload a document" (its pagehide and unload events, not persisted)
/// for window `h`, before it is discarded. Runs in `h`'s realm.
pub(crate) fn unload(vm: &mut Vm, h: &Rc<Host>) {
    let Some(w) = h.window.get() else { return };
    let realm = h.frames.borrow().realm;
    h.frames.borrow_mut().unloading = true;
    vm.try_in_realm(realm, |vm| {
        let e = crate::events::trusted_event(
            vm,
            h,
            crate::class::C::PageTransitionEvent,
            "pagehide",
            false,
            false,
        );
        if let Err(err) = crate::events::dispatch(vm, h, e, Value::Object(w)) {
            crate::events::report_exception(vm, err);
        }
        if let Err(err) = crate::events::fire(vm, h, Value::Object(w), "unload", false, false) {
            crate::events::report_exception(vm, err);
        }
    });
    h.frames.borrow_mut().unloading = false;
}

/// The opener getter (HTML §7.2.2.1).
pub fn opener_get(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    if h.frames.borrow().destroyed {
        return Ok(Value::Null);
    }
    match opener_of(&h) {
        Some(o) => frames::proxy_for(vm, &h, &o),
        None => Ok(Value::Null),
    }
}

/// The opener setter: null disowns the opener; anything else replaces the attribute with a
/// data property holding it.
pub fn opener_set(vm: &mut Vm, c: NativeCall) -> R {
    let h = host(vm)?;
    let v = c.arg(0);
    if matches!(v, Value::Null) {
        if !h.frames.borrow().destroyed {
            *h.frames.borrow().nav.opener.borrow_mut() = Weak::new();
        }
        return Ok(Value::Undefined);
    }
    if let Some(g) = h.window.get() {
        vm.heap.obj_mut(g).props.insert(PropKey::lit("opener"), Prop::data(v, true, true, true));
    }
    Ok(Value::Undefined)
}
