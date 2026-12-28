//! The Window global (HTML §7.2) and WindowOrWorkerGlobalScope (HTML §8.1.7): timers,
//! microtasks, animation frames, console, location, navigator, screen, performance,
//! base64. Window is a [Global] interface, so its members live on the global object itself
//! (WebIDL §3.7.6).

use bb_dom::NodeId;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, constant, op};
use crate::trusted_types::{compliant, Input, Type};

type R = JsResult<Value>;

fn window_value(vm: &mut Vm) -> R {
    let h = host(vm)?;
    Ok(crate::frames::window_proxy(vm, &h))
}

pub fn setup_window(vm: &mut Vm, _proto: ObjRef) {
    let g = vm.realm.global;
    for name in ["window", "self", "frames"] {
        attr(vm, g, name, |vm, _| window_value(vm), None);
    }
    attr(vm, g, "top", crate::frames::top_getter, None);
    attr(vm, g, "parent", crate::frames::parent_getter, None);
    attr(vm, g, "opener", crate::auxiliary::opener_get, Some(crate::auxiliary::opener_set));
    attr(vm, g, "history", crate::history::history_getter, None);
    attr(vm, g, "navigation", crate::navigation::getter, None);
    attr(vm, g, "frameElement", crate::frames::frame_element_getter, None);
    attr(vm, g, "closed", crate::frames::closed_getter, None);
    attr(vm, g, "length", crate::frames::length_getter, None);
    attr(vm, g, "customElements", crate::ce::registry_getter, None);
    attr(
        vm,
        g,
        "name",
        |vm, _| {
            let h = host(vm)?;
            let n = h.misc_str("window.name");
            Ok(js(&n))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let h = host(vm)?;
            h.set_misc_str("window.name", &v);
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        g,
        "document",
        |vm, _| {
            let h = host(vm)?;
            wrap(vm, &h, NodeRef { doc: h.main(), id: bb_dom::Document::ROOT })
        },
        None,
    );
    // HTML §7.2.2 window.event ([Replaceable]): the event being dispatched, if any.
    attr(
        vm,
        g,
        "event",
        |vm, _| {
            let h = host(vm)?;
            Ok(h.current_event.get().map_or(Value::Undefined, Value::Object))
        },
        Some(|vm, c| {
            let g = vm.realm.global;
            vm.heap.obj_mut(g).props.insert(
                bb_js::vm::PropKey::lit("event"),
                bb_js::vm::heap::Prop::data(c.arg(0), true, true, true),
            );
            Ok(Value::Undefined)
        }),
    );
    for (name, f) in [
        ("innerWidth", (|vm, _| viewport(vm, 0)) as bb_js::vm::heap::NativeFn),
        ("innerHeight", |vm, _| viewport(vm, 1)),
        ("outerWidth", |vm, _| viewport(vm, 0)),
        ("outerHeight", |vm, _| viewport(vm, 1)),
    ] {
        attr(vm, g, name, f, None);
    }
    crate::scroll::setup_window(vm, g);
    // CSSOM View §4: the window's position on the screen (where window.open put it).
    for name in ["screenX", "screenLeft"] {
        attr(vm, g, name, |vm, _| Ok(Value::Number(host(vm)?.frames.borrow().nav.position.get().0)), None);
    }
    for name in ["screenY", "screenTop"] {
        attr(vm, g, name, |vm, _| Ok(Value::Number(host(vm)?.frames.borrow().nav.position.get().1)), None);
    }
    attr(vm, g, "devicePixelRatio", |_, _| Ok(Value::Number(1.0)), None);
    op(vm, g, "postMessage", 1, crate::worker::window_post_message);
    setup_animation_frames(vm, g);
    op(vm, g, "alert", 0, |vm, c| {
        let m = if c.args.is_empty() { String::new() } else { rstr(vm, &c.arg(0))? };
        let h = host(vm)?;
        if simple_dialogs(&h) {
            h.console.borrow_mut().push(format!("[alert] {m}"));
        }
        Ok(Value::Undefined)
    });
    op(vm, g, "confirm", 0, |_, _| Ok(Value::Bool(false)));
    op(vm, g, "prompt", 0, |_, _| Ok(Value::Null));
    op(vm, g, "print", 0, |_, _| Ok(Value::Undefined));
    for name in ["focus", "blur", "moveTo", "moveBy", "resizeTo", "resizeBy"] {
        op(vm, g, name, 0, |_, _| Ok(Value::Undefined));
    }
    // HTML §7.2.2.1 stop(): stop loading the window's navigable.
    op(vm, g, "stop", 0, |vm, _| {
        let h = host(vm)?;
        crate::frames::stop_loading(vm, &h);
        Ok(Value::Undefined)
    });
    // HTML §16.2 (obsolete): captureEvents() and releaseEvents() do nothing.
    for name in ["captureEvents", "releaseEvents"] {
        op(vm, g, name, 0, |_, _| Ok(Value::Undefined));
    }
    op(vm, g, "open", 0, crate::auxiliary::open);
    op(vm, g, "close", 0, crate::auxiliary::close_method);
    install_factories(vm, g);
    crate::storage::install(vm, g);
    crate::events::setup_window_handlers(vm, g);
    op(vm, g, "getComputedStyle", 1, crate::css::get_computed_style);
    op(vm, g, "matchMedia", 1, crate::media_query::match_media);
    install_location(vm, g);
    install_navigator(vm, g);
    crate::cssom::install_css_namespace(vm, g);
    install_screen(vm, g);
    install_bars(vm, g);
    install_external(vm, g);
    if host(vm).is_ok_and(|h| h.embedder.test_driver()) {
        let f = bb_js::vm::realm::native(vm, "__bbTestDriver", 3, crate::events::test_driver_dispatch);
        vm.heap.obj_mut(g).props.insert(
            PropKey::lit("__bbTestDriver"),
            bb_js::vm::heap::Prop::data(Value::Object(f), true, false, true),
        );
    }
    setup_global_scope(vm, g, g);
    if let Ok(h) = host(vm) {
        crate::perf::install_window(vm, &h);
    }
    shape_window_attributes(vm, g);
    brand_check_global_members(vm, g, WINDOW_OPERATIONS);
}

/// The AnimationFrameProvider mixin (HTML §8.12) of a Window or DedicatedWorkerGlobalScope.
pub fn setup_animation_frames(vm: &mut Vm, g: ObjRef) {
    op(vm, g, "requestAnimationFrame", 1, |vm, c| {
        let f = c.arg(0);
        if !vm.is_callable(&f) {
            return vm.type_error("requestAnimationFrame needs a function");
        }
        let h = host(vm)?;
        let id = h.next_timer.get();
        h.next_timer.set(id + 1);
        h.frame_callbacks.borrow_mut().push((id, f));
        Ok(Value::Number(id as f64))
    });
    op(vm, g, "cancelAnimationFrame", 1, |vm, c| {
        let id = vm.to_uint32(&c.arg(0))?;
        let h = host(vm)?;
        h.frame_callbacks.borrow_mut().retain(|x| x.0 != id);
        Ok(Value::Undefined)
    });
}

/// The Window interface's own operations (HTML §7.2, CSSOM View §4, the obsolete §16.2):
/// the ones whose `this` must be a Window. ECMAScript's global functions (parseInt, ...)
/// and the interface objects aren't among them.
const WINDOW_OPERATIONS: &[&str] = &[
    "close",
    "stop",
    "focus",
    "blur",
    "open",
    "alert",
    "confirm",
    "prompt",
    "print",
    "postMessage",
    "captureEvents",
    "releaseEvents",
    "getComputedStyle",
    "matchMedia",
    "moveTo",
    "moveBy",
    "resizeTo",
    "resizeBy",
    "scroll",
    "scrollTo",
    "scrollBy",
    "getSelection",
];

/// The operations of the worker global scopes (HTML §10.2.1, §8.1.7).
const WORKER_OPERATIONS: &[&str] = &[
    "importScripts",
    "close",
    "postMessage",
    "requestAnimationFrame",
    "cancelAnimationFrame",
    "skipWaiting",
    "reportError",
    "setTimeout",
    "setInterval",
    "clearTimeout",
    "clearInterval",
    "queueMicrotask",
    "btoa",
    "atob",
    "fetch",
    "structuredClone",
    "createImageBitmap",
];

/// The shapes and receiver checks of a worker's global object `g` and of
/// WorkerGlobalScope.prototype, whose chains are immutable (WebIDL §3.7.3).
pub fn finish_worker_scope(vm: &mut Vm, g: ObjRef, common: ObjRef) {
    replaceable_attributes(vm, g, &["name"]);
    replaceable_attributes(vm, common, &["origin", "performance"]);
    for o in [g, common] {
        brand_check_global_members(vm, o, WORKER_OPERATIONS);
    }
    let mut next = Some(g);
    while let Some(o) = next.filter(|&o| o != vm.realm.object_proto) {
        vm.heap.obj_mut(o).immutable_proto = true;
        next = vm.heap.obj(o).proto;
    }
}

/// WebIDL §3.7.6–7: a global's attribute's getter and setter and its operations throw a
/// TypeError when `this` isn't a global object (undefined and null mean the current global, as for
/// any [Global] interface). Each member is wrapped by a native that checks `this` and then
/// runs the member's own function in place, so its callee slots and caller realm are the
/// same as before.
fn brand_check_global_members(vm: &mut Vm, g: ObjRef, operations: &[&str]) {
    use bb_js::vm::heap::Slot;
    let keys: Vec<PropKey> = vm.heap.obj(g).props.keys();
    for key in keys {
        let Some(prop) = vm.heap.obj(g).props.get(&key) else { continue };
        match prop.slot.clone() {
            Slot::Accessor(get, set) => {
                let get = get.map(|f| window_checked(vm, f));
                let set = set.map(|f| window_checked(vm, f));
                if let Some(p) = vm.heap.obj_mut(g).props.get_mut(&key) {
                    p.slot = Slot::Accessor(get, set);
                }
            }
            Slot::Data(Value::Object(f)) => {
                let is_op = operations.iter().any(|n| key == PropKey::named(n));
                if is_op {
                    let w = window_checked(vm, f);
                    if let Some(p) = vm.heap.obj_mut(g).props.get_mut(&key) {
                        p.slot = Slot::Data(Value::Object(w));
                    }
                }
            }
            _ => {}
        }
    }
}

/// A native wrapping native `f` with Window's `this` check (non-natives stay as they are).
fn window_checked(vm: &mut Vm, f: ObjRef) -> ObjRef {
    let bb_js::vm::heap::Kind::Native(n) = &vm.heap.obj(f).kind else { return f };
    let gc_safe = n.gc_safe;
    let length = vm.heap.obj(f).props.get(&PropKey::lit("length")).cloned();
    let name = vm.heap.obj(f).props.get(&PropKey::lit("name")).cloned();
    let w = bb_js::vm::realm::native_with(vm, "", 0, run_window_checked, false, vec![Value::Object(f)]);
    let o = vm.heap.obj_mut(w);
    if let bb_js::vm::heap::Kind::Native(wn) = &mut o.kind {
        // The argument count is checked after `this` (WebIDL §3.7.6), by the wrapper; the
        // wrapped function may let the collector run as it did before.
        wn.min_args = 0;
        wn.gc_safe = gc_safe;
    }
    for (k, p) in [("length", length), ("name", name)] {
        if let Some(p) = p {
            o.props.insert(PropKey::lit(k), p);
        }
    }
    w
}

fn run_window_checked(vm: &mut Vm, c: NativeCall) -> R {
    let Some(Value::Object(f)) = crate::idl::callee_slots(vm, c.callee).first().cloned() else {
        return Ok(Value::Undefined);
    };
    let ok = match &c.this {
        Value::Undefined | Value::Null => true,
        Value::Object(o) => {
            // A global object, a WindowProxy, or a cross-origin window wrapper.
            vm.global_realm(*o).is_some()
                || match &vm.heap.obj(*o).kind {
                    bb_js::vm::heap::Kind::Proxy(d) => d.window.is_some(),
                    bb_js::vm::heap::Kind::Host(h) => h.class == crate::frames::CROSS_ORIGIN_WINDOW,
                    _ => false,
                }
        }
        _ => false,
    };
    if !ok {
        // The operations that return promises.
        let name = vm.heap.obj(f).props.get(&PropKey::lit("name")).map(|p| p.slot.clone());
        if let Some(bb_js::vm::heap::Slot::Data(Value::String(name))) = name {
            if ["fetch", "createImageBitmap", "skipWaiting"]
                .iter()
                .any(|n| name.iter().copied().eq(n.encode_utf16()))
            {
                return crate::idl::rejected_this(vm, "global object");
            }
        }
        return vm.type_error("Illegal invocation: not a global object");
    }
    let bb_js::vm::heap::Kind::Native(n) = &vm.heap.obj(f).kind else { return Ok(Value::Undefined) };
    let (nf, min_args) = (n.f, n.min_args);
    crate::idl::require(vm, &c, min_args as usize)?;
    nf(vm, NativeCall { callee: f, ..c })
}

/// The Window's [Replaceable] attributes (HTML §7.2, CSSOM View §4): assigning one replaces
/// it with an own data property.
const REPLACEABLE: &[&str] = &[
    "self",
    "locationbar",
    "menubar",
    "personalbar",
    "scrollbars",
    "statusbar",
    "toolbar",
    "frames",
    "parent",
    "external",
    "clientInformation",
    "length",
    "origin",
    "screen",
    "scrollX",
    "scrollY",
    "pageXOffset",
    "pageYOffset",
    "innerWidth",
    "innerHeight",
    "screenLeft",
    "screenTop",
    "screenX",
    "screenY",
    "outerWidth",
    "outerHeight",
    "devicePixelRatio",
    "performance",
    "navigation",
];

/// WebIDL §3.7.6 shapes of the Window's attributes: each is an accessor on the global object;
/// [Replaceable] ones get a setter that defines an own data property, readonly ones
/// (navigator) none, and [LegacyUnforgeable] ones are non-configurable.
fn shape_window_attributes(vm: &mut Vm, g: ObjRef) {
    replaceable_attributes(vm, g, REPLACEABLE);
    replaceable_attributes(vm, g, &["navigator"]);
    for name in ["window", "document", "location", "top"] {
        if let Some(p) = vm.heap.obj_mut(g).props.get_mut(&PropKey::named(name)) {
            p.configurable = false;
        }
    }
}

/// Make each of `g`'s properties `names` an accessor with a [Replaceable] setter (but
/// `navigator`, which is readonly).
fn replaceable_attributes(vm: &mut Vm, g: ObjRef, names: &[&str]) {
    use bb_js::vm::heap::{Prop, Slot};
    for name in names {
        let key = PropKey::named(name);
        let Some(prop) = vm.heap.obj(g).props.get(&key).map(|p| (p.slot.clone(), p.enumerable)) else {
            continue;
        };
        let getter = match prop.0 {
            Slot::Accessor(Some(get), _) => get,
            Slot::Data(v) => bb_js::vm::realm::native_with(
                vm,
                &format!("get {name}"),
                0,
                |vm, c| Ok(crate::idl::callee_slots(vm, c.callee).into_iter().next().unwrap_or_default()),
                false,
                vec![v],
            ),
            Slot::Accessor(None, _) => continue,
        };
        let setter = (*name != "navigator").then(|| {
            bb_js::vm::realm::native_with(
                vm,
                &format!("set {name}"),
                1,
                replaceable_set,
                false,
                vec![js(name)],
            )
        });
        vm.heap.obj_mut(g).props.insert(
            key,
            Prop {
                slot: Slot::Accessor(Some(getter), setter),
                writable: false,
                enumerable: true,
                configurable: true,
            },
        );
    }
}

/// A [Replaceable] attribute's setter (WebIDL §3.7.6): CreateDataProperty(this, name, V).
fn replaceable_set(vm: &mut Vm, c: NativeCall) -> R {
    let name = match crate::idl::callee_slots(vm, c.callee).first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Value::Undefined),
    };
    let h = host(vm)?;
    if let Some(g) = h.window.get() {
        vm.heap
            .obj_mut(g)
            .props
            .insert(PropKey::named(&name), bb_js::vm::heap::Prop::data(c.arg(0), true, true, true));
    }
    Ok(Value::Undefined)
}

/// The BarProp objects (HTML §7.2.6): `visible` is false only in a popup (a window
/// window.open made with size or position features), and `status`, a string the window
/// keeps; and `external` (HTML §16.4.1), whose methods do nothing.
fn install_bars(vm: &mut Vm, g: ObjRef) {
    let Ok(h) = host(vm) else { return };
    for name in ["locationbar", "menubar", "personalbar", "scrollbars", "statusbar", "toolbar"] {
        let bar = vm.new_host_object(Some(h.proto(C::BarProp)), C::BarProp as u32, 0, false);
        bb_js::vm::realm::value(vm, g, name, Value::Object(bar));
    }
}

/// BarProp (HTML §7.4.1): `visible` is true unless the window is a popup.
pub fn setup_bar_prop(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "visible",
        |vm, c| {
            this_of(vm, &c.this, C::BarProp)?;
            let h = host(vm)?;
            // A window without a browsing context has no visible bars.
            if h.frames.borrow().destroyed {
                return Ok(Value::Bool(false));
            }
            Ok(Value::Bool(!crate::auxiliary::is_popup(&h)))
        },
        None,
    );
}

fn install_external(vm: &mut Vm, g: ObjRef) {
    // HTML §16.1.2 window.external: an External object.
    if let Ok(h) = host(vm) {
        let external = vm.new_host_object(Some(h.proto(C::External)), C::External as u32, 0, false);
        bb_js::vm::realm::value(vm, g, "external", Value::Object(external));
    }
    attr(
        vm,
        g,
        "status",
        |vm, _| Ok(js(&host(vm)?.misc_str("window.status"))),
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            host(vm)?.set_misc_str("window.status", &v);
            Ok(Value::Undefined)
        }),
    );
}

/// The WindowOrWorkerGlobalScope members (HTML §8.1.7): timers, microtasks, base64,
/// fetch, crypto, structuredClone and performance, on `on`: the Window `g` itself, or in a
/// worker WorkerGlobalScope.prototype, as only the most derived interface is [Global]
/// (WebIDL §3.7.1). Namespaces and interface objects are the global object's.
pub fn setup_global_scope(vm: &mut Vm, g: ObjRef, on: ObjRef) {
    crate::streams::setup(vm, g);
    crate::cache::install(vm, on);
    crate::idb::install(vm, on);
    // HTML §8.1.3.1: cross-origin isolation (COOP and COEP) isn't supported, so no global
    // is cross-origin isolated.
    attr(vm, on, "crossOriginIsolated", |_, _| Ok(Value::Bool(false)), None);
    attr(
        vm,
        on,
        "isSecureContext",
        |vm, _| {
            let h = host(vm)?;
            Ok(Value::Bool(crate::service_worker::secure_context(&h)))
        },
        None,
    );
    attr(
        vm,
        on,
        "origin",
        |vm, _| {
            // HTML §8.1.7 origin: the global's settings object's origin (an initial
            // about:blank document has its creator's).
            let h = host(vm)?;
            let o = crate::frames::origin(&h).serialize();
            Ok(js(&o))
        },
        None,
    );
    op(vm, on, "setTimeout", 1, |vm, c| set_timer(vm, &c, false));
    op(vm, on, "setInterval", 1, |vm, c| set_timer(vm, &c, true));
    for name in ["clearTimeout", "clearInterval"] {
        op(vm, on, name, 0, |vm, c| {
            let id = vm.to_int32(&c.arg(0))?;
            let h = host(vm)?;
            h.timers.borrow_mut().retain(|t| t.id as i32 != id);
            Ok(Value::Undefined)
        });
    }
    op(vm, on, "queueMicrotask", 1, |vm, c| {
        let f = c.arg(0);
        if !vm.is_callable(&f) {
            return vm.type_error("queueMicrotask needs a function");
        }
        vm.enqueue_microtask(f);
        Ok(Value::Undefined)
    });
    // HTML §8.1.4.6 reportError(e).
    op(vm, on, "reportError", 1, |vm, c| {
        crate::events::report_exception(vm, c.arg(0));
        Ok(Value::Undefined)
    });
    op(vm, on, "btoa", 1, |vm, c| {
        let s = vm.to_string(&c.arg(0))?;
        if s.iter().any(|&u| u > 0xFF) {
            return throw(vm, "InvalidCharacterError", "btoa: a character is outside Latin-1");
        }
        let bytes: Vec<u8> = s.iter().map(|&u| u as u8).collect();
        Ok(js(&base64_encode(&bytes)))
    });
    op(vm, on, "atob", 1, |vm, c| {
        let s = rstr(vm, &c.arg(0))?;
        match base64_decode(&s) {
            Some(b) => Ok(Value::String(b.into_iter().map(u16::from).collect::<Vec<u16>>().into())),
            None => throw(vm, "InvalidCharacterError", "atob: not valid base64"),
        }
    });
    op(vm, on, "fetch", 1, crate::net::fetch);
    op(vm, on, "structuredClone", 1, crate::worker::structured_clone);
    op(vm, on, "createImageBitmap", 1, crate::canvas::create_image_bitmap);
    install_console(vm, g);
    if let Ok(h) = host(vm) {
        crate::perf::install(vm, &h, on);
        crate::blob::install_crypto(vm, &h, on);
        crate::trusted_types::install(vm, &h, on);
    }
}

/// A new HTML element of the window's document.
fn create_html(vm: &mut Vm, name: &str) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    let h = host(vm)?;
    let id = with_doc_mut(vm, &h, h.main(), |d| d.create_html_element(name))?;
    let main = h.main();
    Ok((h, NodeRef { doc: main, id }))
}

/// The legacy factory functions Image (HTML §4.8.3), Option (§4.10.10) and Audio
/// (§4.8.11.1): constructors whose prototype is the element interface's.
fn install_factories(vm: &mut Vm, g: ObjRef) {
    let Ok(h) = host(vm) else { return };
    for (name, len, f, iface) in [
        (
            "Image",
            0,
            (|vm, c| {
                if c.new_target.is_none() {
                    return vm.type_error("Image requires 'new'");
                }
                let (w, ht) = (c.arg(0), c.arg(1));
                let w = if w.is_undefined() { None } else { Some(vm.to_uint32(&w)?) };
                let ht = if ht.is_undefined() { None } else { Some(vm.to_uint32(&ht)?) };
                let (h, n) = create_html(vm, "img")?;
                with_doc_mut(vm, &h, h.main(), |d| {
                    if let Some(w) = w {
                        d.set_attr(n.id, "width", &w.to_string());
                    }
                    if let Some(ht) = ht {
                        d.set_attr(n.id, "height", &ht.to_string());
                    }
                })?;
                wrap(vm, &h, n)
            }) as bb_js::vm::heap::NativeFn,
            C::HTMLImageElement,
        ),
        (
            "Option",
            0,
            |vm, c| {
                if c.new_target.is_none() {
                    return vm.type_error("Option requires 'new'");
                }
                let text = if c.arg(0).is_undefined() { String::new() } else { rstr(vm, &c.arg(0))? };
                let value = if c.arg(1).is_undefined() { None } else { Some(rstr(vm, &c.arg(1))?) };
                let default_selected = vm.to_boolean(&c.arg(2));
                let selected = vm.to_boolean(&c.arg(3));
                let (h, n) = create_html(vm, "option")?;
                with_doc_mut(vm, &h, h.main(), |d| {
                    if !text.is_empty() {
                        let t = d.create_text(&text);
                        d.append_child(n.id, t);
                    }
                    if let Some(v) = &value {
                        d.set_attr(n.id, "value", v);
                    }
                    if default_selected {
                        d.set_attr(n.id, "selected", "");
                    }
                    // HTML §4.10.10: selectedness is `selected`, whatever defaultSelected was.
                    d.init_option_selectedness(n.id, selected);
                })?;
                wrap(vm, &h, n)
            },
            C::HTMLOptionElement,
        ),
        (
            "Audio",
            0,
            |vm, c| {
                if c.new_target.is_none() {
                    return vm.type_error("Audio requires 'new'");
                }
                let src = if c.arg(0).is_undefined() { None } else { Some(rstr(vm, &c.arg(0))?) };
                let (h, n) = create_html(vm, "audio")?;
                with_doc_mut(vm, &h, h.main(), |d| {
                    d.set_attr(n.id, "preload", "auto");
                    if let Some(s) = &src {
                        d.set_attr(n.id, "src", s);
                    }
                })?;
                // Setting src runs the load algorithm (HTML §4.8.11.2).
                if src.is_some() {
                    crate::media::load(vm, &h, n)?;
                }
                wrap(vm, &h, n)
            },
            C::HTMLAudioElement,
        ),
    ] {
        let ctor = bb_js::vm::realm::native_with(vm, name, len, f, true, Vec::new());
        let proto = h.proto(iface);
        vm.heap.obj_mut(ctor).props.insert(
            PropKey::lit("prototype"),
            bb_js::vm::heap::Prop::data(Value::Object(proto), false, false, false),
        );
        bb_js::vm::realm::value(vm, g, name, Value::Object(ctor));
    }
}

/// Whether window `h` can show simple dialogs (HTML §8.9.1 "cannot show simple dialogs",
/// negated): not from a sandbox without `allow-modals`, nor from a frame of another origin.
fn simple_dialogs(h: &std::rc::Rc<Host>) -> bool {
    !crate::sandbox::has(h, crate::sandbox::MODALS)
        && crate::frames::same_origin_domain(h, &crate::frames::top_of(h))
}

fn viewport(vm: &mut Vm, i: usize) -> R {
    let h = host(vm)?;
    let (w, ht) = h.embedder.viewport();
    Ok(Value::Number(if i == 0 { w } else { ht }))
}

/// setTimeout / setInterval (HTML §8.6 "timer initialization steps").
fn set_timer(vm: &mut Vm, c: &NativeCall, repeat: bool) -> R {
    let handler = c.arg(0);
    // WebIDL converts all arguments first.
    let code = if vm.is_callable(&handler) { None } else { Some(Input::from(vm, &handler)?) };
    let timeout = vm.to_int32(&c.arg(1))?.max(0) as f64;
    let args = c.args.iter().skip(2).cloned().collect();
    let h = host(vm)?;
    // HTML §8.6 step 9.6.1: Trusted Types and "EnsureCSPDoesNotBlockStringCompilation", as in
    // browsers when the timer is set.
    let handler = match code {
        None => handler,
        Some(code) => {
            let global = if h.workers.borrow().inside { "WorkerGlobalScope" } else { "Window" };
            let sink = format!("{global} {}", if repeat { "setInterval" } else { "setTimeout" });
            let source = compliant(vm, &h, Type::Script, &code, &sink)?;
            if crate::violation::blocks_eval(vm, &source) {
                return Ok(Value::Number(0.0));
            }
            js(&source)
        }
    };
    // HTML §8.6 steps 5 and 10: a timer set from a timer task is one level deeper, and
    // beyond level 5 waits at least 4 ms.
    let nesting = h.timer_nesting.get().unwrap_or(0);
    let timeout = if nesting > 5 && timeout < 4.0 { 4.0 } else { timeout };
    let id = h.next_timer.get();
    h.next_timer.set(id + 1);
    let seq = h.timer_seq.get();
    h.timer_seq.set(seq + 1);
    let due = h.embedder.now_ms() + timeout;
    h.timers.borrow_mut().push(Timer {
        id,
        due,
        interval: repeat.then_some(timeout),
        callback: handler,
        args,
        seq,
        nesting: nesting + 1,
    });
    Ok(Value::Number(id as f64))
}

// ---- console ----

fn console_line(vm: &mut Vm, c: &NativeCall, level: &str) -> R {
    let mut parts = Vec::with_capacity(c.args.len());
    for a in &c.args {
        parts.push(match a {
            Value::String(_) => rstr(vm, a)?,
            _ => vm.describe(a),
        });
    }
    let line = parts.join(" ");
    let h = host(vm)?;
    log::debug!("console.{level}: {line}");
    h.console.borrow_mut().push(if level == "log" { line } else { format!("[{level}] {line}") });
    Ok(Value::Undefined)
}

fn install_console(vm: &mut Vm, g: ObjRef) {
    let con = vm.new_object();
    for (name, f) in [
        ("log", (|vm, c| console_line(vm, &c, "log")) as bb_js::vm::heap::NativeFn),
        ("info", |vm, c| console_line(vm, &c, "info")),
        ("warn", |vm, c| console_line(vm, &c, "warn")),
        ("error", |vm, c| console_line(vm, &c, "error")),
        ("debug", |vm, c| console_line(vm, &c, "debug")),
        ("trace", |vm, c| console_line(vm, &c, "trace")),
        ("dir", |vm, c| console_line(vm, &c, "dir")),
        ("dirxml", |vm, c| console_line(vm, &c, "dir")),
        ("table", |vm, c| console_line(vm, &c, "table")),
        ("group", |vm, c| console_line(vm, &c, "group")),
        ("groupCollapsed", |vm, c| console_line(vm, &c, "group")),
        ("groupEnd", |_, _| Ok(Value::Undefined)),
        ("time", |_, _| Ok(Value::Undefined)),
        ("timeEnd", |_, _| Ok(Value::Undefined)),
        ("timeLog", |_, _| Ok(Value::Undefined)),
        ("count", |_, _| Ok(Value::Undefined)),
        ("countReset", |_, _| Ok(Value::Undefined)),
        ("clear", |_, _| Ok(Value::Undefined)),
        ("assert", |vm, c| {
            if vm.to_boolean(&c.arg(0)) {
                return Ok(Value::Undefined);
            }
            let rest = NativeCall {
                callee: c.callee,
                this: c.this.clone(),
                args: c.args.iter().skip(1).cloned().collect(),
                new_target: None,
            };
            console_line(vm, &rest, "assert")
        }),
    ] {
        bb_js::vm::realm::method(vm, con, name, 0, f);
    }
    bb_js::vm::realm::value(vm, g, "console", Value::Object(con));
}

// ---- location ----

fn url_part(vm: &mut Vm, part: &str) -> R {
    let h = host(vm)?;
    let u = h.url.borrow().clone();
    let s = match part {
        "href" => u.href(),
        "protocol" => u.protocol(),
        "host" => u.host_with_port(),
        "hostname" => u.hostname(),
        "port" => u.port().map(|p| p.to_string()).unwrap_or_default(),
        "pathname" => u.pathname(),
        "search" => u.search(),
        "hash" => u.hash(),
        "origin" => u.origin().serialize(),
        _ => String::new(),
    };
    Ok(js(&s))
}

/// A Location member's `this`. HTML §7.2.4: code that kept the object can use it only while
/// it is same origin-domain with its document (`document.domain` can change that).
fn this_location(vm: &mut Vm, c: &NativeCall) -> JsResult<()> {
    this_of(vm, &c.this, C::Location)?;
    if vm.caller_realm != vm.cur_realm {
        let h = host(vm)?;
        let caller = vm.realm_host::<Host>(vm.caller_realm);
        if caller.is_some_and(|w| !crate::frames::same_origin_domain(&w, &h)) {
            throw(vm, "SecurityError", "the location of another origin's document")?;
        }
    }
    Ok(())
}

/// Ask the embedder to navigate (HTML §7.4.2 "navigate"), resolving `to` first.
fn navigate(vm: &mut Vm, to: &str) -> R {
    navigate_location(vm, to, false)
}

/// HTML §7.2.4 "Location-object navigate" to `to` (parsed against the entry document),
/// replacing the session history entry if `replace`.
fn navigate_location(vm: &mut Vm, to: &str, replace: bool) -> R {
    let h = host(vm)?;
    let source = vm.realm_host::<Host>(vm.entry_realm()).unwrap_or_else(|| h.clone());
    match crate::host::encoding_parse_url(&source, source.main(), to).ok_or(()) {
        Ok(_) if !crate::sandbox::Source::of(&source).may_navigate(&h) => {
            crate::sandbox::refuse_navigation(vm)
        }
        Ok(u) => {
            let replace = replace || crate::history::location_replaces(&source, &h);
            crate::frames::navigate_with(vm, &source, &h, u, replace);
            Ok(Value::Undefined)
        }
        Err(_) => throw(vm, "SyntaxError", &format!("'{to}' is not a valid URL")),
    }
}

/// HTML §7.2.4 the Location setters of the URL's parts: change a copy of the URL, then
/// navigate to it.
/// A Location getter: `this` must be a Location ([LegacyUnforgeable] members still check).
fn location_get(vm: &mut Vm, c: &NativeCall, part: &str) -> R {
    this_location(vm, c)?;
    url_part(vm, part)
}

fn set_location_part(vm: &mut Vm, c: &NativeCall, part: &str) -> R {
    this_location(vm, c)?;
    let value = rstr(vm, &c.arg(0))?;
    let h = host(vm)?;
    let current = h.url.borrow().clone();
    let mut copy = current.clone();
    match part {
        "protocol" => {
            // The basic URL parser on value + ":" from the scheme start state, with a state
            // override, fails unless what comes before the first ':' is a scheme.
            let scheme = value.split(':').next().unwrap_or("");
            let valid = scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
            if !valid {
                return throw(vm, "SyntaxError", &format!("'{value}' isn't a URL scheme"));
            }
            copy.set_protocol(&value);
            // "If copyURL's scheme is not an HTTP(S) scheme, then terminate these steps."
            if !matches!(copy.scheme(), "http" | "https") {
                return Ok(Value::Undefined);
            }
        }
        "host" | "hostname" | "port" | "pathname" if copy.has_opaque_path() => return Ok(Value::Undefined),
        "host" => copy.set_host(&value),
        "hostname" => copy.set_hostname(&value),
        "port" => copy.set_port(&value),
        "pathname" => copy.set_pathname(&value),
        "search" => copy.set_search(&value),
        _ => {
            copy.set_hash(&value);
            // Its fragment was the empty string before the value was parsed into it. (A URL
            // without a fragment stays one, as in other browsers.)
            if copy.fragment().is_none() && current.fragment().is_some() {
                copy.set_fragment(Some(""));
            }
            // "If copyURL's fragment is this's url's fragment, then return."
            if copy.fragment() == current.fragment() {
                return Ok(Value::Undefined);
            }
        }
    }
    navigate_location(vm, &copy.href(), false)
}

/// WebIDL §3.7.6 [LegacyUnforgeable] members, and the rest of a Location object's creation
/// (HTML §7.2.4): its members can't be reconfigured; `valueOf` is %Object.prototype.valueOf%
/// and `@@toPrimitive` undefined, both fixed; its prototype is immutable and it stays
/// extensible.
fn unforgeable(vm: &mut Vm, loc: ObjRef) {
    use bb_js::vm::heap::{Prop, Slot};
    for key in vm.heap.obj(loc).props.keys() {
        if let Some(p) = vm.heap.obj_mut(loc).props.get_mut(&key) {
            p.configurable = false;
            if matches!(p.slot, Slot::Data(_)) {
                p.writable = false;
            }
        }
    }
    let object_proto = vm.realm.object_proto;
    let value_of = vm.get(object_proto, &PropKey::lit("valueOf")).unwrap_or(Value::Undefined);
    let to_primitive = PropKey::Sym(vm.realm.sym_to_primitive.clone());
    let o = vm.heap.obj_mut(loc);
    o.props.insert(PropKey::lit("valueOf"), Prop::data(value_of, false, false, false));
    o.props.insert(to_primitive, Prop::data(Value::Undefined, false, false, false));
    o.immutable_proto = true;
    o.refuse_prevent_extensions = true;
}

/// HTML §7.2.4 Location's ancestorOrigins: the origins of the documents of the window's
/// ancestors, nearest first, fixed when the Location was made. From a frame whose
/// container had `referrerpolicy="no-referrer"` up, they read "null".
fn ancestor_origins(vm: &mut Vm, c: NativeCall) -> R {
    this_location(vm, &c)?;
    let h = host(vm)?;
    if let Some(o) = h.misc.borrow().get("ancestorOrigins").copied() {
        return Ok(Value::Object(o));
    }
    let mut list = Vec::new();
    let mut masked = false;
    let mut cur = crate::frames::parent_of(&h);
    while let Some((parent, container)) = cur {
        let policy = with_doc(vm, &parent, parent.main(), |d| {
            d.is_html(container, "iframe")
                .then(|| d.attr(container, "referrerpolicy").map(str::to_ascii_lowercase))
        })?;
        masked |= policy.flatten().as_deref() == Some("no-referrer");
        let origin = if masked { "null".to_string() } else { crate::frames::origin(&parent).serialize() };
        list.push(js(&origin));
        cur = crate::frames::parent_of(&parent);
    }
    let proto = h.proto(C::DOMStringList);
    let o = vm.new_host_object(Some(proto), C::DOMStringList as u32, 0, true);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = list;
    }
    h.misc.borrow_mut().insert("ancestorOrigins", o);
    Ok(Value::Object(o))
}

/// DOMStringList (HTML §2.7.5): a list of strings with indexed properties (kept in its slots,
/// served by the collections' exotic hooks), `length`, `item()` and `contains()`.
pub fn setup_string_list(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            this_of(vm, &c.this, C::DOMStringList)?;
            let Value::Object(o) = c.this else { return Ok(Value::Number(0.0)) };
            Ok(Value::Number(vm.host_obj(o).map_or(0, |h| h.slots.len()) as f64))
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, c| {
        this_of(vm, &c.this, C::DOMStringList)?;
        let i = vm.to_uint32(&c.arg(0))? as usize;
        let Value::Object(o) = c.this else { return Ok(Value::Null) };
        Ok(vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or(Value::Null))
    });
    op(vm, proto, "contains", 1, |vm, c| {
        this_of(vm, &c.this, C::DOMStringList)?;
        let s = rstr(vm, &c.arg(0))?;
        let Value::Object(o) = c.this else { return Ok(Value::Bool(false)) };
        let found = vm.host_obj(o).is_some_and(|h| {
            h.slots.iter().any(|v| matches!(v, Value::String(x) if bb_js::vm::to_rust(x) == s))
        });
        Ok(Value::Bool(found))
    });
}

fn install_location(vm: &mut Vm, g: ObjRef) {
    // HTML §7.2.4: a Location platform object whose members are its own ([LegacyUnforgeable]).
    let proto = host(vm).ok().map(|h| h.proto(C::Location));
    let loc = vm.new_host_object(proto, C::Location as u32, 0, false);
    for part in ["protocol", "host", "hostname", "port", "pathname", "search", "hash", "origin"] {
        let f: bb_js::vm::heap::NativeFn = match part {
            "protocol" => |vm, c| location_get(vm, &c, "protocol"),
            "host" => |vm, c| location_get(vm, &c, "host"),
            "hostname" => |vm, c| location_get(vm, &c, "hostname"),
            "port" => |vm, c| location_get(vm, &c, "port"),
            "pathname" => |vm, c| location_get(vm, &c, "pathname"),
            "search" => |vm, c| location_get(vm, &c, "search"),
            "hash" => |vm, c| location_get(vm, &c, "hash"),
            _ => |vm, c| location_get(vm, &c, "origin"),
        };
        let set: Option<bb_js::vm::heap::NativeFn> = match part {
            "protocol" => Some(|vm, c| set_location_part(vm, &c, "protocol")),
            "host" => Some(|vm, c| set_location_part(vm, &c, "host")),
            "hostname" => Some(|vm, c| set_location_part(vm, &c, "hostname")),
            "port" => Some(|vm, c| set_location_part(vm, &c, "port")),
            "pathname" => Some(|vm, c| set_location_part(vm, &c, "pathname")),
            "search" => Some(|vm, c| set_location_part(vm, &c, "search")),
            "hash" => Some(|vm, c| set_location_part(vm, &c, "hash")),
            _ => None,
        };
        attr(vm, loc, part, f, set);
    }
    attr(
        vm,
        loc,
        "href",
        |vm, c| location_get(vm, &c, "href"),
        Some(|vm, c| {
            this_location(vm, &c)?;
            let to = rstr(vm, &c.arg(0))?;
            navigate(vm, &to)
        }),
    );
    op(vm, loc, "assign", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        this_location(vm, &c)?;
        let to = rstr(vm, &c.arg(0))?;
        navigate(vm, &to)
    });
    op(vm, loc, "replace", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        this_location(vm, &c)?;
        let to = rstr(vm, &c.arg(0))?;
        navigate_location(vm, &to, true)
    });
    op(vm, loc, "reload", 0, |vm, c| {
        this_location(vm, &c)?;
        let h = host(vm)?;
        let source = vm.realm_host::<Host>(vm.caller_realm).unwrap_or_else(|| h.clone());
        if !crate::sandbox::Source::of(&source).may_navigate(&h) {
            return crate::sandbox::refuse_navigation(vm);
        }
        crate::frames::reload(vm, &source, &h, Default::default());
        Ok(Value::Undefined)
    });
    op(vm, loc, "toString", 0, |vm, c| location_get(vm, &c, "href"));
    attr(vm, loc, "ancestorOrigins", ancestor_origins, None);
    unforgeable(vm, loc);
    attr(
        vm,
        g,
        "location",
        |vm, _| {
            let h = host(vm)?;
            let loc = h.misc.borrow().get("location").copied();
            Ok(loc.map_or(Value::Undefined, Value::Object))
        },
        Some(|vm, c| {
            let to = rstr(vm, &c.arg(0))?;
            navigate(vm, &to)
        }),
    );
    if let Ok(h) = host(vm) {
        h.misc.borrow_mut().insert("location", loc);
    }
    // document.location is the same object: a [LegacyUnforgeable] attribute, so an own
    // property of each Document object (WebIDL §3.7.6), made with these functions.
    let get = realm::native(vm, "get location", 0, |vm, c| {
        this_of(vm, &c.this, C::Document)?;
        // The Location of the document's window; a document without a browsing context has
        // none (HTML §7.10.1). The wrapper may come from another window of the page.
        let h = host(vm)?;
        let Some(n) = node_of(vm, &c.this) else { return Ok(Value::Null) };
        let Some(w) = crate::frames::doc_window(&h, n.doc) else { return Ok(Value::Null) };
        let loc = w.misc.borrow().get("location").copied();
        Ok(loc.map_or(Value::Null, Value::Object))
    });
    let set = realm::native(vm, "set location", 1, |vm, c| {
        this_of(vm, &c.this, C::Document)?;
        // [PutForwards=href]: a document without a browsing context has a null location,
        // which isn't an object to forward to.
        let h = host(vm)?;
        let n = node_of(vm, &c.this);
        let Some(n) = n.filter(|n| crate::frames::doc_window(&h, n.doc).is_some()) else {
            return vm.type_error("the document has no location");
        };
        let to = rstr(vm, &c.arg(0))?;
        crate::frames::as_owner(vm, &h, n.doc, |vm, _| navigate(vm, &to))
    });
    if let Ok(h) = host(vm) {
        h.misc.borrow_mut().insert("document.location get", get);
        h.misc.borrow_mut().insert("document.location set", set);
        // This realm's documents wrapped before now get theirs here (the wrappers are the
        // page's, shared by its windows).
        let realm = vm.cur_realm;
        let docs: Vec<ObjRef> = h
            .wrappers
            .borrow()
            .values()
            .copied()
            .filter(|&o| match &vm.heap.obj(o).kind {
                bb_js::vm::heap::Kind::Host(x) => {
                    x.realm == realm && crate::class::implements(x.class, C::Document)
                }
                _ => false,
            })
            .collect();
        for o in docs {
            define_document_location(vm, &h, o);
        }
    }
}

/// Document object `o`'s own `location` accessor (unforgeable: non-configurable).
pub fn define_document_location(vm: &mut Vm, h: &Host, o: ObjRef) {
    use bb_js::vm::heap::{Prop, Slot};
    let (get, set) = {
        let m = h.misc.borrow();
        (m.get("document.location get").copied(), m.get("document.location set").copied())
    };
    let Some(get) = get else { return };
    vm.heap.obj_mut(o).props.insert(
        PropKey::lit("location"),
        Prop { slot: Slot::Accessor(Some(get), set), writable: false, enumerable: true, configurable: false },
    );
}

// ---- navigator, screen, performance ----

fn install_navigator(vm: &mut Vm, g: ObjRef) {
    crate::navigator::install(vm, g);
}

/// HTML §8.8.1.3 "normalize protocol handler parameters": the scheme must be safelisted or
/// `web+` and lowercase letters, and the URL must contain "%s" and parse to a same-origin
/// HTTP(S) URL.
pub(crate) fn normalize_protocol_handler(vm: &mut Vm, scheme: &str, url: &str) -> JsResult<()> {
    const SAFELISTED: &[&str] = &[
        "bitcoin",
        "ftp",
        "ftps",
        "geo",
        "im",
        "irc",
        "ircs",
        "magnet",
        "mailto",
        "matrix",
        "mms",
        "news",
        "nntp",
        "openpgp4fpr",
        "sftp",
        "sip",
        "sms",
        "smsto",
        "ssh",
        "tel",
        "urn",
        "webcal",
        "wtai",
        "xmpp",
    ];
    let scheme = scheme.to_ascii_lowercase();
    let custom = scheme
        .strip_prefix("web+")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase()));
    if !custom && !SAFELISTED.contains(&scheme.as_str()) {
        return crate::exception::throw(vm, "SecurityError", "the scheme can't have a handler");
    }
    if !url.contains("%s") {
        return crate::exception::throw(vm, "SyntaxError", "the handler URL must contain %s");
    }
    let h = host(vm)?;
    let base = crate::host::base_url(&h, h.main());
    let encoding = crate::host::with_doc(vm, &h, h.main(), |d| d.encoding)?;
    let Ok(parsed) = bb_url::Url::parse_with_base_and_encoding(url, Some(&base), encoding) else {
        return crate::exception::throw(vm, "SyntaxError", "the handler URL doesn't parse");
    };
    let page = h.url.borrow().clone();
    if !matches!(parsed.scheme(), "http" | "https") || parsed.origin() != page.origin() {
        return crate::exception::throw(vm, "SecurityError", "the handler URL must be same-origin HTTP(S)");
    }
    Ok(())
}

/// navigator.platform (HTML §8.10.1.1: the values browsers report).
pub fn platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "Win32"
    } else if cfg!(target_os = "macos") {
        "MacIntel"
    } else {
        "Linux x86_64"
    }
}

fn install_screen(vm: &mut Vm, g: ObjRef) {
    let scr = vm.new_object();
    let (w, h) = host(vm).map(|h| h.embedder.viewport()).unwrap_or((1024.0, 768.0));
    for (k, v) in [
        ("width", w),
        ("height", h),
        ("availWidth", w),
        ("availHeight", h),
        ("colorDepth", 24.0),
        ("pixelDepth", 24.0),
        ("availLeft", 0.0),
        ("availTop", 0.0),
    ] {
        constant(vm, scr, k, Value::Number(v));
    }
    bb_js::vm::realm::to_string_tag(vm, scr, "Screen");
    bb_js::vm::realm::value(vm, g, "screen", Value::Object(scr));
}

// ---- base64 (Infra §4.5 forgiving-base64) ----

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for ch in b.chunks(3) {
        let n =
            (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                s.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// Infra §4.5 "forgiving-base64 decode".
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut d: Vec<u8> = s.bytes().filter(|c| !matches!(c, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')).collect();
    if d.len() % 4 == 0 {
        if d.ends_with(b"==") {
            d.truncate(d.len() - 2);
        } else if d.ends_with(b"=") {
            d.truncate(d.len() - 1);
        }
    }
    if d.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(d.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in d {
        let v = B64.iter().position(|&x| x == c)? as u32;
        buf = buf << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

// ---- named access on the Window object (HTML §7.2.2.3) ----

/// The class of the WindowProperties object (WebIDL "named properties object"), which is
/// no interface of its own.
pub const WINDOW_PROPERTIES: u32 = 0xffff_0001;

/// Whether element `x` of `d` is a named object for `name` (HTML §7.2.2.3, without
/// navigables: embed, form, img and object by name; any HTML element by id).
fn is_named(d: &bb_dom::Document, x: NodeId, name: &str) -> bool {
    let Some(e) = d.element(x) else { return false };
    if e.ns != bb_dom::Namespace::Html {
        return false;
    }
    if matches!(e.name.as_str(), "embed" | "form" | "img" | "object") && e.attr("name") == Some(name) {
        return true;
    }
    e.attr("id") == Some(name)
}

/// The named objects for `name`, in tree order.
pub fn named_objects(h: &Host, name: &str) -> Vec<NodeId> {
    if name.is_empty() {
        return Vec::new();
    }
    let Ok(docs) = h.docs.try_borrow() else { return Vec::new() };
    let d = &docs[h.main() as usize];
    d.descendants(bb_dom::Document::ROOT).filter(|&x| is_named(d, x, name)).collect()
}

/// The Window's supported property names, in tree order without duplicates.
fn window_names(h: &Host) -> Vec<String> {
    let Ok(docs) = h.docs.try_borrow() else { return Vec::new() };
    let d = &docs[h.main() as usize];
    let mut out: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for x in d.descendants(bb_dom::Document::ROOT) {
        let Some(e) = d.element(x) else { continue };
        if e.ns != bb_dom::Namespace::Html {
            continue;
        }
        let mut push = |s: &str| {
            if !s.is_empty() && seen.insert(s.to_string()) {
                out.push(s.to_string());
            }
        };
        if matches!(e.name.as_str(), "embed" | "form" | "img" | "object") {
            if let Some(n) = e.attr("name") {
                push(n);
            }
        }
        if let Some(i) = e.attr("id") {
            push(i);
        }
    }
    out
}

/// The named property's value: the element, or an HTMLCollection when there are several.
fn named_value(vm: &mut Vm, h: &Host, name: &str) -> JsResult<Option<Value>> {
    let nodes = named_objects(h, name);
    match nodes.len() {
        0 => Ok(None),
        1 => wrap(vm, h, NodeRef { doc: h.main(), id: nodes[0] }).map(Some),
        _ => crate::collections::collection(vm, h, CollKind::WindowNamed(name.to_string()), None).map(Some),
    }
}

/// WebIDL named property visibility for the Window `w` (the named properties object's global).
fn visible(vm: &mut Vm, w: ObjRef, k: &PropKey) -> JsResult<bool> {
    if vm.heap.obj(w).props.get(k).is_some() {
        return Ok(false);
    }
    let mut p = vm.heap.obj(w).proto;
    while let Some(o) = p {
        let named = matches!(vm.host_data(&Value::Object(o)), Some((c, _)) if c == WINDOW_PROPERTIES);
        if !named && vm.heap.obj(o).props.get(k).is_some() {
            return Ok(false);
        }
        p = vm.heap.obj(o).proto;
    }
    Ok(true)
}

/// The named properties object's [[GetOwnProperty]] (WebIDL §3.7.4.1).
pub fn properties_get_own(vm: &mut Vm, k: &PropKey) -> JsResult<Option<bb_js::vm::object::PropDesc>> {
    // The WindowProxy's indexed properties: the child windows (HTML §7.2.3.1), served here.
    if let PropKey::Index(i) = k {
        return Ok(crate::frames::child_by_index(vm, *i)?
            .map(|v| bb_js::vm::object::PropDesc::data(v, false, false, true)));
    }
    let PropKey::Str(_) = k else { return Ok(None) };
    let h = host(vm)?;
    let Some(w) = h.window.get() else { return Ok(None) };
    let name = k.display();
    if !visible(vm, w, k)? {
        return Ok(None);
    }
    // Child windows by name come first (HTML §7.2.2.3).
    if let Some(v) = crate::frames::child_by_name(vm, &name)? {
        return Ok(Some(bb_js::vm::object::PropDesc::data(v, true, false, true)));
    }
    Ok(named_value(vm, &h, &name)?.map(|v| bb_js::vm::object::PropDesc::data(v, true, false, true)))
}

pub fn properties_keys(vm: &mut Vm) -> JsResult<Vec<PropKey>> {
    let h = host(vm)?;
    let mut keys: Vec<PropKey> = (0..crate::frames::child_count(&h) as u32).map(PropKey::Index).collect();
    let mut names = crate::frames::child_names(&h);
    for n in window_names(&h) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    keys.extend(names.iter().map(|n| PropKey::named(n)));
    Ok(keys)
}

/// Put the WindowProperties object between Window.prototype and EventTarget.prototype.
pub fn install_window_properties(vm: &mut Vm, h: &Host) {
    let wp = h.proto(C::Window);
    let et = h.proto(C::EventTarget);
    let o = vm.new_host_object(Some(et), WINDOW_PROPERTIES, 0, true);
    realm::to_string_tag(vm, o, "WindowProperties");
    vm.heap.obj_mut(wp).proto = Some(o);
    // WebIDL §3.7.3, §3.7.4: the prototype objects on a [Global] interface's chain and its
    // named properties object are immutable prototype exotic objects.
    for x in [wp, o, et] {
        vm.heap.obj_mut(x).immutable_proto = true;
    }
    h.misc.borrow_mut().insert("WindowProperties", o);
}
