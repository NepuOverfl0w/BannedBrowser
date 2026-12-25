//! The Navigator interface (HTML §8.9.1) and the interfaces it hands out: UserActivation
//! (§6.4.4), PluginArray, MimeTypeArray, Plugin and MimeType (§8.9.1.6), and the obsolete
//! External (§16.1.2).
//!
//! Its members are prototype attributes, so they're brand-checked. With no PDF viewer
//! (`pdfViewerEnabled` is false), `plugins` and `mimeTypes` are empty, as HTML §8.9.1.6
//! says.

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::*;
use crate::idl::{attr, op};

type R = JsResult<Value>;

fn nav_host(vm: &mut Vm, c: &NativeCall) -> JsResult<std::rc::Rc<Host>> {
    // WorkerNavigator has some of the same mixins.
    if !matches!(vm.host_data(&c.this), Some((cl, _)) if cl == C::WorkerNavigator as u32) {
        this_of(vm, &c.this, C::Navigator)?;
    }
    host(vm)
}

/// A [SameObject] object of `class`, made once per window.
fn same_object(vm: &mut Vm, h: &Host, key: &'static str, class: C) -> Value {
    if let Some(&o) = h.misc.borrow().get(key) {
        return Value::Object(o);
    }
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, 0, false);
    h.misc.borrow_mut().insert(key, o);
    Value::Object(o)
}

/// String attribute `STRINGS[index]`, whose getter finds its value function by index.
fn string_attr(vm: &mut Vm, proto: ObjRef, index: usize) {
    let name = STRINGS[index].0;
    crate::idl::attr_with(
        vm,
        proto,
        name,
        |vm, c| {
            let h = nav_host(vm, &c)?;
            let i = match crate::idl::callee_slots(vm, c.callee).first() {
                Some(Value::Number(n)) => *n as usize,
                _ => 0,
            };
            Ok(js(&(STRINGS[i].1)(&h)))
        },
        None,
        vec![Value::Number(index as f64)],
    );
}

fn user_agent(h: &Host) -> String {
    h.embedder.user_agent()
}

/// NavigatorID, NavigatorLanguage and the other string attributes (HTML §8.9.1.1–2: the
/// values of the Gecko compatibility mode that vendor "" selects).
const STRINGS: &[(&str, fn(&Host) -> String)] = &[
    ("userAgent", user_agent),
    ("appVersion", |h| {
        let ua = user_agent(h);
        ua.strip_prefix("Mozilla/").unwrap_or(&ua).to_string()
    }),
    ("appName", |_| "Netscape".into()),
    ("appCodeName", |_| "Mozilla".into()),
    ("product", |_| "Gecko".into()),
    ("productSub", |_| "20100101".into()),
    ("vendor", |_| String::new()),
    ("vendorSub", |_| String::new()),
    ("language", |_| "en-US".into()),
    ("platform", |_| crate::window::platform().into()),
    ("oscpu", |_| crate::window::platform().into()),
    ("doNotTrack", |_| "unspecified".into()),
];

/// WorkerNavigator's prototype (HTML §10.3.1): of Navigator's mixins, NavigatorID (without
/// its [Exposed=Window] members), NavigatorLanguage, NavigatorOnLine and
/// NavigatorConcurrentHardware.
pub fn setup_worker_navigator(vm: &mut Vm, proto: ObjRef) {
    let names = ["userAgent", "appVersion", "appName", "appCodeName", "product", "language", "platform"];
    for (i, (name, _)) in STRINGS.iter().enumerate() {
        if names.contains(name) {
            string_attr(vm, proto, i);
        }
    }
    setup_common(vm, proto);
    attr(
        vm,
        proto,
        "onLine",
        |vm, c| {
            nav_host(vm, &c)?;
            Ok(Value::Bool(true))
        },
        None,
    );
}

/// `languages` and `hardwareConcurrency`.
fn setup_common(vm: &mut Vm, proto: ObjRef) {
    // NavigatorLanguage: languages is a FrozenArray, the same object until it changes.
    attr(
        vm,
        proto,
        "languages",
        |vm, c| {
            let h = nav_host(vm, &c)?;
            if let Some(&o) = h.misc.borrow().get("navigator.languages") {
                return Ok(Value::Object(o));
            }
            let a = vm.new_array(vec![js("en-US"), js("en")]);
            vm.set_integrity(a, true)?;
            h.misc.borrow_mut().insert("navigator.languages", a);
            Ok(Value::Object(a))
        },
        None,
    );
    attr(
        vm,
        proto,
        "hardwareConcurrency",
        |vm, c| {
            nav_host(vm, &c)?;
            let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
            Ok(Value::Number(cores as f64))
        },
        None,
    );
}

/// Navigator's prototype.
pub fn setup_navigator(vm: &mut Vm, proto: ObjRef) {
    for i in 0..STRINGS.len() {
        string_attr(vm, proto, i);
    }
    setup_common(vm, proto);
    for (name, v) in
        [("onLine", true), ("cookieEnabled", true), ("webdriver", false), ("pdfViewerEnabled", false)]
    {
        let f: bb_js::vm::heap::NativeFn = if v {
            |vm, c| {
                nav_host(vm, &c)?;
                Ok(Value::Bool(true))
            }
        } else {
            |vm, c| {
                nav_host(vm, &c)?;
                Ok(Value::Bool(false))
            }
        };
        attr(vm, proto, name, f, None);
    }
    attr(
        vm,
        proto,
        "maxTouchPoints",
        |vm, c| {
            nav_host(vm, &c)?;
            Ok(Value::Number(0.0))
        },
        None,
    );
    op(vm, proto, "javaEnabled", 0, |vm, c| {
        nav_host(vm, &c)?;
        Ok(Value::Bool(false))
    });
    op(vm, proto, "taintEnabled", 0, |vm, c| {
        nav_host(vm, &c)?;
        Ok(Value::Bool(false))
    });
    attr(vm, proto, "serviceWorker", crate::service_worker::navigator_getter, None);
    attr(
        vm,
        proto,
        "userActivation",
        |vm, c| {
            let h = nav_host(vm, &c)?;
            Ok(same_object(vm, &h, "navigator.userActivation", C::UserActivation))
        },
        None,
    );
    attr(
        vm,
        proto,
        "plugins",
        |vm, c| {
            let h = nav_host(vm, &c)?;
            Ok(same_object(vm, &h, "navigator.plugins", C::PluginArray))
        },
        None,
    );
    attr(
        vm,
        proto,
        "mimeTypes",
        |vm, c| {
            let h = nav_host(vm, &c)?;
            Ok(same_object(vm, &h, "navigator.mimeTypes", C::MimeTypeArray))
        },
        None,
    );
}

/// HTML §8.8.1.3 custom scheme handlers are [SecureContext]: on the prototype only in a
/// secure context's window.
pub fn setup_secure_members(vm: &mut Vm, proto: ObjRef) {
    for name in ["registerProtocolHandler", "unregisterProtocolHandler"] {
        op(vm, proto, name, 2, |vm, c| {
            nav_host(vm, &c)?;
            let scheme = rstr(vm, &c.arg(0))?;
            let url = rstr(vm, &c.arg(1))?;
            crate::window::normalize_protocol_handler(vm, &scheme, &url)?;
            // Registering is up to the user agent, which may ignore the request; this one
            // offers no custom scheme handlers yet.
            Ok(Value::Undefined)
        });
    }
}

/// UserActivation (HTML §6.4.4): the window's activation state.
pub fn setup_user_activation(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "hasBeenActive",
        |vm, c| {
            this_of(vm, &c.this, C::UserActivation)?;
            Ok(Value::Bool(crate::auxiliary::has_sticky(&*host(vm)?)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "isActive",
        |vm, c| {
            this_of(vm, &c.this, C::UserActivation)?;
            Ok(Value::Bool(crate::auxiliary::has_transient(&*host(vm)?)))
        },
        None,
    );
}

/// PluginArray and MimeTypeArray (HTML §8.9.1.6): empty without a PDF viewer.
pub fn setup_empty_array(vm: &mut Vm, proto: ObjRef, class: C) {
    if class == C::PluginArray {
        op(vm, proto, "refresh", 0, |vm, c| {
            this_of(vm, &c.this, C::PluginArray)?;
            Ok(Value::Undefined)
        });
    }
    fn len(vm: &mut Vm, c: NativeCall) -> R {
        let Some((cl, _)) = vm.host_data(&c.this) else { return vm.type_error("Illegal invocation") };
        if cl != C::PluginArray as u32 && cl != C::MimeTypeArray as u32 {
            return vm.type_error("Illegal invocation");
        }
        Ok(Value::Number(0.0))
    }
    fn none(vm: &mut Vm, c: NativeCall) -> R {
        crate::idl::require(vm, &c, 1)?;
        len(vm, NativeCall { args: Vec::new(), ..c })?;
        Ok(Value::Null)
    }
    attr(vm, proto, "length", len, None);
    op(vm, proto, "item", 1, none);
    op(vm, proto, "namedItem", 1, none);
}

/// Plugin and MimeType (HTML §8.9.1.6): never made without a PDF viewer, so their members
/// only brand-check.
pub fn setup_plugin(vm: &mut Vm, proto: ObjRef, class: C) {
    let names: &[&str] = if class == C::Plugin {
        &["name", "description", "filename", "length"]
    } else {
        &["type", "description", "suffixes", "enabledPlugin"]
    };
    for &name in names {
        let f: bb_js::vm::heap::NativeFn = if class == C::Plugin {
            |vm, c| {
                this_of(vm, &c.this, C::Plugin)?;
                Ok(Value::Undefined)
            }
        } else {
            |vm, c| {
                this_of(vm, &c.this, C::MimeType)?;
                Ok(Value::Undefined)
            }
        };
        attr(vm, proto, name, f, None);
    }
    if class == C::Plugin {
        for name in ["item", "namedItem"] {
            op(vm, proto, name, 1, |vm, c| {
                crate::idl::require(vm, &c, 1)?;
                this_of(vm, &c.this, C::Plugin)?;
                Ok(Value::Null)
            });
        }
    }
}

/// External (HTML §16.1.2): the obsolete search provider methods do nothing.
pub fn setup_external(vm: &mut Vm, proto: ObjRef) {
    for name in ["AddSearchProvider", "IsSearchProviderInstalled"] {
        op(vm, proto, name, 0, |vm, c| {
            this_of(vm, &c.this, C::External)?;
            Ok(Value::Undefined)
        });
    }
}

/// The window's navigator (and clientInformation, the same object).
pub fn install(vm: &mut Vm, g: ObjRef) {
    let Ok(h) = host(vm) else { return };
    let proto = h.proto(C::Navigator);
    let secure = matches!(h.url.borrow().scheme(), "https" | "file" | "about");
    if secure {
        setup_secure_members(vm, proto);
    }
    let nav = vm.new_host_object(Some(proto), C::Navigator as u32, 0, false);
    crate::idl::constant(vm, g, "navigator", Value::Object(nav));
    if let Some(p) = vm.heap.obj_mut(g).props.get_mut(&bb_js::vm::PropKey::lit("navigator")) {
        p.configurable = true;
    }
    // HTML §8.10.1: clientInformation is the same object, [Replaceable].
    crate::idl::constant(vm, g, "clientInformation", Value::Object(nav));
    if let Some(p) = vm.heap.obj_mut(g).props.get_mut(&bb_js::vm::PropKey::lit("clientInformation")) {
        p.configurable = true;
        p.writable = true;
    }
}
