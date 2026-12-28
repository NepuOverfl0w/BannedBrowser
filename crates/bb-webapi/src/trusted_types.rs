//! Trusted Types (W3C Trusted Types): strings that a page's policies vouch for, and the check
//! that the places that would run a string as code (the "injection sinks") get one, when the
//! Content Security Policy asks for it (`require-trusted-types-for 'script'`).
//!
//! A policy is an object with its callbacks in its slots, a trusted string one with its string.
//! A window's or worker's factory (`trustedTypes`) keeps its default policy and the two empty
//! strings in slots, and the names of the policies made so far. The sinks convert what they are
//! given with [`Input::from`] and turn it into a string with [`compliant`] (or, for markup that
//! is parsed with options, [`compliant_markup`] and [`compliant_options`]).

use std::rc::Rc;

use bb_dom::Namespace;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::{js_str, to_rust, Compiling, JsString};
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::host::{dict_get, host, js, rstr, rstr_opt, this_of, with_doc, Host, NodeRef};
use crate::html_insert::{convert_options, Mode, Options};
use crate::idl::{attr, op, require};
use crate::sanitizer::{Config, SanitizerInput};

type R = JsResult<Value>;

/// The three kinds of trusted strings (§2.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Type {
    Html,
    Script,
    ScriptUrl,
}

impl Type {
    const ALL: [Type; 3] = [Type::Html, Type::Script, Type::ScriptUrl];

    fn class(self) -> C {
        match self {
            Type::Html => C::TrustedHTML,
            Type::Script => C::TrustedScript,
            Type::ScriptUrl => C::TrustedScriptURL,
        }
    }

    fn name(self) -> &'static str {
        crate::class::name(self.class())
    }

    /// The slot of a policy that has the callback for these.
    fn callback(self) -> usize {
        match self {
            Type::Html => CREATE_HTML,
            Type::Script => CREATE_SCRIPT,
            Type::ScriptUrl => CREATE_SCRIPT_URL,
        }
    }
}

// The slots of a policy.
const NAME: usize = 0;
const CREATE_HTML: usize = 1;
const CREATE_PARSER_OPTIONS: usize = 2;
const CREATE_SCRIPT: usize = 3;
const CREATE_SCRIPT_URL: usize = 4;

// The slots of a factory.
const DEFAULT: usize = 0;
const EMPTY_HTML: usize = 1;
const EMPTY_SCRIPT: usize = 2;

/// What a TrustedHTMLParserOptions object holds.
#[derive(Clone)]
struct ParserOptions {
    sanitizer: Option<Config>,
    run_scripts: bool,
}

impl ParserOptions {
    fn into_options(self) -> Options {
        let sanitizer = self.sanitizer.map(SanitizerInput::Sanitizer);
        Options { sanitizer, run_scripts: self.run_scripts, trusted: true }
    }
}

fn slot(vm: &Vm, o: ObjRef, i: usize) -> Value {
    vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or_default()
}

fn object(vm: &mut Vm, h: &Host, class: C, slots: Vec<Value>) -> ObjRef {
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = slots;
    }
    o
}

/// `v`'s kind and string, if it is a trusted string (of any realm).
fn trusted(vm: &Vm, v: &Value) -> Option<(Type, JsString)> {
    let Value::Object(o) = v else { return None };
    let ho = vm.host_obj(*o)?;
    let ty = Type::ALL.into_iter().find(|t| t.class() as u32 == ho.class)?;
    match ho.slots.first() {
        Some(Value::String(s)) => Some((ty, s.clone())),
        _ => None,
    }
}

/// HostGetCodeForEval: a TrustedScript's string.
pub fn code_for_eval(vm: &Vm, v: &Value) -> Option<JsString> {
    trusted(vm, v).filter(|(ty, _)| *ty == Type::Script).map(|(_, s)| s)
}

/// What a sink was given: a string, or a trusted one.
pub struct Input {
    ty: Option<Type>,
    value: JsString,
}

impl Input {
    /// WebIDL's conversion to a union of trusted strings and DOMString. (A sink takes one kind of
    /// them, but the string of another is the one that it stringifies to.)
    pub fn from(vm: &mut Vm, v: &Value) -> JsResult<Input> {
        if let Some((ty, value)) = trusted(vm, v) {
            return Ok(Input { ty: Some(ty), value });
        }
        Ok(Input { ty: None, value: vm.to_string(v)? })
    }

    /// The same with `[LegacyNullToEmptyString] DOMString`.
    pub fn from_nullable(vm: &mut Vm, v: &Value) -> JsResult<Input> {
        if matches!(v, Value::Null) {
            return Ok(Input::string(""));
        }
        Input::from(vm, v)
    }

    /// The same with USVString.
    pub fn from_url(vm: &mut Vm, v: &Value) -> JsResult<Input> {
        let input = Input::from(vm, v)?;
        Ok(Input { value: js_str(&to_rust(&input.value)), ..input })
    }

    pub fn string(s: &str) -> Input {
        Input { ty: None, value: js_str(s) }
    }

    /// `document.write()`'s: the strings together, trusted if all of them are (HTML §8.4.3).
    pub fn joined(parts: &[Input]) -> Input {
        let ty = parts.iter().all(|p| p.ty == Some(Type::Html)).then_some(Type::Html);
        let units: Vec<u16> = parts.iter().flat_map(|p| p.value.iter().copied()).collect();
        Input { ty, value: units.into() }
    }

    pub fn text(&self) -> String {
        to_rust(&self.value)
    }
}

/// §4.2.3 "does sink type require trusted types", for the policies that are enforced and those
/// that only report.
fn required(h: &Host) -> bool {
    h.integrity_policies.borrow().csp.0.iter().any(|p| p.requires_trusted_types())
}

/// The window whose policies are about the nodes of document `doc`: its relevant global object,
/// for a document that isn't shown the one that made it.
fn global_of(vm: &Vm, h: &Host, doc: u32) -> Option<Rc<Host>> {
    if doc == h.main() {
        return None;
    }
    let realm = h.doc_realm.borrow().get(doc as usize).copied()?;
    vm.realm_host::<Host>(realm)
}

/// Run `f` in the realm of window or worker `h`.
fn within<T>(vm: &mut Vm, h: &Host, f: impl FnOnce(&mut Vm, &Host) -> JsResult<T>) -> JsResult<T> {
    if host(vm).is_ok_and(|current| std::ptr::eq(&*current, h)) {
        return f(vm, h);
    }
    let realm = h.frames.borrow().realm;
    match vm.try_in_realm(realm, |vm| f(vm, h)) {
        Some(r) => r,
        None => vm.type_error("the document's window is gone"),
    }
}

/// §3.4 "get trusted type compliant string" for a sink of window or worker `h`.
pub fn compliant(vm: &mut Vm, h: &Host, ty: Type, input: &Input, sink: &str) -> JsResult<String> {
    if input.ty == Some(ty) || !required(h) {
        return Ok(input.text());
    }
    // (The error is of the realm that the member is of.)
    match within(vm, h, |vm, h| compliant_string(vm, h, ty, &input.value, sink))? {
        Some(s) => Ok(to_rust(&s)),
        None => vm.type_error(&format!("{sink} needs a {}", ty.name())),
    }
}

/// The same for a sink that is a member of a node of document `doc`.
pub fn compliant_in(
    vm: &mut Vm,
    h: &Host,
    doc: u32,
    ty: Type,
    input: &Input,
    sink: &str,
) -> JsResult<String> {
    match global_of(vm, h, doc) {
        Some(w) => compliant(vm, &w, ty, input, sink),
        None => compliant(vm, h, ty, input, sink),
    }
}

/// The string that `sink` may use for `value`. None: the policies are against it.
fn compliant_string(
    vm: &mut Vm,
    h: &Host,
    ty: Type,
    value: &JsString,
    sink: &str,
) -> JsResult<Option<JsString>> {
    if let Some(s) = by_default_policy(vm, h, ty, value, sink)? {
        return Ok(Some(s));
    }
    // A function's source text is reported from its parameters on.
    let text = to_rust(value);
    let kinds = ["function", "function*", "async function", "async function*"];
    let source = match sink {
        "Function" => {
            let rest = kinds.iter().find_map(|k| text.strip_prefix(k)?.strip_prefix(" anonymous"));
            rest.unwrap_or(&text)
        }
        _ => &text,
    };
    let blocked = crate::violation::blocks_sink(vm, h, sink, source);
    Ok((!blocked).then(|| value.clone()))
}

fn factory(h: &Host) -> Option<ObjRef> {
    h.misc.borrow().get("trustedTypes").copied()
}

fn default_policy(vm: &Vm, h: &Host) -> Option<ObjRef> {
    match slot(vm, factory(h)?, DEFAULT) {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// §3.6 "process value with a default policy".
fn by_default_policy(
    vm: &mut Vm,
    h: &Host,
    ty: Type,
    value: &JsString,
    sink: &str,
) -> JsResult<Option<JsString>> {
    let Some(policy) = default_policy(vm, h) else { return Ok(None) };
    let function = slot(vm, policy, ty.callback());
    if function.is_undefined() {
        return Ok(None);
    }
    policy_value(vm, &function, ty, vec![Value::String(value.clone()), js(ty.name()), js(sink)])
}

/// Call a policy's `function` for a string: its result (a `DOMString?`, or a `USVString?`).
fn policy_value(vm: &mut Vm, function: &Value, ty: Type, args: Vec<Value>) -> JsResult<Option<JsString>> {
    let r = vm.call(function, Value::Undefined, args)?;
    if matches!(r, Value::Null | Value::Undefined) {
        return Ok(None);
    }
    let s = vm.to_string(&r)?;
    Ok(Some(if ty == Type::ScriptUrl { js_str(&to_rust(&s)) } else { s }))
}

// ---- parser options ----

/// A TrustedHTMLParserOptions object's options.
pub(crate) fn parser_options(vm: &Vm, v: &Value) -> Option<Options> {
    let Value::Object(o) = v else { return None };
    let options = vm.host_obj(*o)?.native.as_ref()?.downcast_ref::<ParserOptions>()?;
    Some(options.clone().into_options())
}

/// §3.5 "create a parser options callback argument".
fn callback_argument(vm: &mut Vm, h: &Host, options: &Options) -> R {
    let argument = vm.new_object();
    crate::idl::json_field(vm, argument, "runScripts", Value::Bool(options.run_scripts))?;
    if let Some(input) = &options.sanitizer {
        let config = crate::sanitizer::resolve(vm, input)?;
        let sanitizer = crate::sanitizer::new_object(vm, h.proto(C::Sanitizer), config);
        crate::idl::json_field(vm, argument, "sanitizer", sanitizer)?;
    }
    Ok(Value::Object(argument))
}

/// Call a policy's createParserOptions: its result (a `SetHTMLUnsafeOptions?`), its sanitizer
/// copied ("get a sanitizer config copy from dictionary").
fn policy_options(vm: &mut Vm, function: &Value, args: Vec<Value>) -> JsResult<Option<ParserOptions>> {
    let r = vm.call(function, Value::Undefined, args)?;
    if matches!(r, Value::Null | Value::Undefined) {
        return Ok(None);
    }
    let options = convert_options(vm, &r, Mode::Unsafe)?;
    let sanitizer = match &options.sanitizer {
        Some(input) => Some(crate::sanitizer::resolve(vm, input)?),
        None => None,
    };
    Ok(Some(ParserOptions { sanitizer, run_scripts: options.run_scripts }))
}

/// Whose options a sink parses with.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum From {
    /// The caller's.
    Author,
    /// The sink's own.
    Sink,
}

/// §3.5 "get trusted type compliant parser options" for a sink of window `h`. `needed`: nothing
/// else can be checked, because the markup is yet to come.
pub(crate) fn compliant_options(
    vm: &mut Vm,
    h: &Host,
    options: Options,
    needed: bool,
    sink: &str,
    from: From,
) -> JsResult<Options> {
    if options.trusted || !required(h) {
        return Ok(options);
    }
    let made = within(vm, h, |vm, h| {
        // "Needs vetting": the options could make markup that was vetted unsafe.
        let empty = |s: &SanitizerInput| matches!(s, SanitizerInput::Dict(c) if *c == Config::default());
        let vet = options.run_scripts || options.sanitizer.as_ref().is_some_and(|s| !empty(s));
        let needed = needed || from == From::Author && vet;
        let function = default_policy(vm, h).map(|p| slot(vm, p, CREATE_PARSER_OPTIONS));
        let made = match function.filter(|f| !f.is_undefined()) {
            None if !needed => return Ok(Some(options)),
            None => None,
            Some(function) => {
                let argument = callback_argument(vm, h, &options)?;
                let name = crate::class::name(C::TrustedHTMLParserOptions);
                policy_options(vm, &function, vec![argument, js(name), js(sink)])?
            }
        };
        match made {
            Some(made) => Ok(Some(made.into_options())),
            None if crate::violation::blocks_sink(vm, h, sink, "") => Ok(None),
            None => Ok(Some(options)),
        }
    })?;
    match made {
        Some(options) => Ok(options),
        None => vm.type_error(&format!("{sink} needs a TrustedHTMLParserOptions")),
    }
}

/// The same for a sink that is a member of a node of document `doc`.
pub(crate) fn compliant_options_in(
    vm: &mut Vm,
    h: &Host,
    doc: u32,
    options: Options,
    sink: &str,
) -> JsResult<Options> {
    match global_of(vm, h, doc) {
        Some(w) => compliant_options(vm, &w, options, true, sink, From::Author),
        None => compliant_options(vm, h, options, true, sink, From::Author),
    }
}

/// §3.3 "get trusted type compliant input": markup and what it is parsed with. (XML has no such
/// options.)
pub(crate) fn compliant_input(
    vm: &mut Vm,
    h: &Host,
    input: &Input,
    options: Options,
    sink: &str,
    xml: bool,
    from: From,
) -> JsResult<(String, Options)> {
    let options = if xml { options } else { compliant_options(vm, h, options, false, sink, from)? };
    let markup = if options.trusted { input.text() } else { compliant(vm, h, Type::Html, input, sink)? };
    Ok((markup, options))
}

/// The same for a method of node `n` that the caller gives options.
pub(crate) fn compliant_input_in(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    input: &Input,
    options: Options,
    sink: &str,
) -> JsResult<(String, Options)> {
    match global_of(vm, h, n.doc) {
        Some(w) => compliant_input(vm, &w, input, options, sink, false, From::Author),
        None => compliant_input(vm, h, input, options, sink, false, From::Author),
    }
}

/// The same for a member of node `n` that parses as its document's type says, with options of
/// its own.
pub(crate) fn compliant_markup(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    input: &Input,
    sink: &str,
    run_scripts: bool,
) -> JsResult<(String, Options)> {
    let xml = !crate::dom::is_html_doc(h, n.doc);
    let options = Options { sanitizer: None, run_scripts, trusted: false };
    match global_of(vm, h, n.doc) {
        Some(w) => compliant_input(vm, &w, input, options, sink, xml, From::Sink),
        None => compliant_input(vm, h, input, options, sink, xml, From::Sink),
    }
}

// ---- attributes ----

/// §3.9 "get Trusted Type data for attribute": the type that attribute `name` in `ns` of an
/// element takes, and its sink.
fn attribute_data(element: (Namespace, &str), name: &str, ns: Namespace) -> Option<(Type, String)> {
    let (element_ns, local) = element;
    let embeds = matches!(element_ns, Namespace::Html | Namespace::Svg | Namespace::MathMl);
    if ns == Namespace::None
        && embeds
        && name.starts_with("on")
        && crate::sanitizer::event_handler_attributes().any(|n| n == name)
    {
        return Some((Type::Script, format!("Element {name}")));
    }
    let (ty, sink) = match (element_ns, local, ns, name) {
        (Namespace::Html, "iframe", Namespace::None, "srcdoc") => (Type::Html, "HTMLIFrameElement srcdoc"),
        (Namespace::Html, "script", Namespace::None, "src") => (Type::ScriptUrl, "HTMLScriptElement src"),
        (Namespace::Svg, "script", Namespace::None | Namespace::XLink, "href") => {
            (Type::ScriptUrl, "SVGScriptElement href")
        }
        _ => return None,
    };
    Some((ty, sink.to_string()))
}

/// §3.8 "get trusted type compliant attribute value", for attribute `name` in `ns` of element
/// `n`.
pub fn compliant_attribute(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    ns: Namespace,
    name: &str,
    input: &Input,
) -> JsResult<String> {
    let data = with_doc(vm, h, n.doc, |d| {
        d.element(n.id).and_then(|e| attribute_data((e.ns, e.name.as_str()), name, ns))
    })?;
    match data {
        Some((ty, sink)) => compliant_in(vm, h, n.doc, ty, input, &sink),
        None => Ok(input.text()),
    }
}

// ---- scripts ----

fn hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut s = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut s);
    s.finish()
}

/// A script changed the children of `n`, or its data: if that is about a script element, its
/// "script text" stays what it was, even if the parser isn't done with it.
pub fn text_changed(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let script = with_doc(vm, h, n.doc, |d| {
        std::iter::once(n.id).chain(d.parent(n.id)).find(|&x| d.is_html(x, "script"))
    })?;
    if let Some(s) = script {
        h.internals.borrow_mut().script_texts.entry(n.with(s).pack()).or_insert_with(|| hash(""));
    }
    Ok(())
}

/// Script element `s` may run `text`: its "script text" (§4.1.2) is that.
pub fn trust_script(h: &Host, s: NodeRef, text: &str) {
    h.internals.borrow_mut().script_texts.insert(s.pack(), hash(text));
}

/// §3.7 "prepare the script text": the text that script `s` runs, given its child text content.
/// None: it may not run.
pub fn script_text(vm: &mut Vm, h: &Host, s: NodeRef, text: String) -> Option<String> {
    let known = h.internals.borrow().script_texts.get(&s.pack()).copied();
    if !required(h) || known.unwrap_or_else(|| hash("")) == hash(&text) {
        return Some(text);
    }
    let html = with_doc(vm, h, s.doc, |d| d.is_html(s.id, "script")).unwrap_or(true);
    let sink = if html { "HTMLScriptElement text" } else { "SVGScriptElement text" };
    let text = compliant_in(vm, h, s.doc, Type::Script, &Input::string(&text), sink).ok()?;
    trust_script(h, s, &text);
    Some(text)
}

/// §4.2.1.1 the pre-navigation check of `require-trusted-types-for`, for `javascript:` URL
/// `original` that the document of window `h` navigates to: the URL to go to instead (its own when nothing
/// asks for more). None: it is blocked.
pub fn script_url(vm: &mut Vm, h: &Host, original: &Url) -> Option<Url> {
    if !required(h) {
        return Some(original.clone());
    }
    let href = original.href();
    let source = js_str(href.split_once(':').map_or("", |(_, rest)| rest));
    let sink = "Location href";
    let made = within(vm, h, |vm, h| {
        // (What the policy's function throws isn't reported.)
        let made = by_default_policy(vm, h, Type::Script, &source, sink).ok().flatten();
        let url = made.and_then(|s| Url::parse(&format!("javascript:{}", to_rust(&s))).ok());
        Ok(match url {
            None if crate::violation::blocks_sink(vm, h, sink, &to_rust(&source)) => None,
            None => Some(original.clone()),
            made => made,
        })
    });
    made.ok().flatten()
}

/// CSP3 §4.4 "EnsureCSPDoesNotBlockStringCompilation" for `eval` and the Function constructor:
/// whether the current realm can't compile `code`.
pub fn blocks_code(vm: &mut Vm, code: &Compiling) -> bool {
    let Ok(h) = host(vm) else { return false };
    if required(&h) {
        let vouched = |(v, s): &(&Value, &JsString)| {
            trusted(vm, v).is_some_and(|(ty, data)| ty == Type::Script && data == **s)
        };
        let all = !code.args.is_empty() && code.args.iter().all(vouched);
        if !all {
            let sink = if code.function { "Function" } else { "eval" };
            match compliant_string(vm, &h, Type::Script, code.source, sink) {
                Ok(Some(s)) if s == *code.source => {}
                _ => return true,
            }
        }
    }
    crate::violation::blocks_eval(vm, &to_rust(code.source))
}

// ---- the interfaces ----

/// Is `v` a trusted string of kind `ty`?
fn is(vm: &Vm, v: &Value, ty: Type) -> R {
    Ok(Value::Bool(trusted(vm, v).is_some_and(|(t, _)| t == ty)))
}

/// TrustedHTML, TrustedScript and TrustedScriptURL (§2.2): what they stringify to.
pub fn setup_string(vm: &mut Vm, proto: ObjRef, class: C) {
    macro_rules! text {
        ($name:literal, $ty:expr) => {
            op(vm, proto, $name, 0, |vm, c| match trusted(vm, &c.this) {
                Some((ty, s)) if ty == $ty => Ok(Value::String(s)),
                _ => vm.type_error(concat!("Illegal invocation: ", $name, " on another object")),
            })
        };
    }
    match class {
        C::TrustedHTML => {
            text!("toString", Type::Html);
            text!("toJSON", Type::Html);
        }
        C::TrustedScript => {
            text!("toString", Type::Script);
            text!("toJSON", Type::Script);
        }
        _ => {
            text!("toString", Type::ScriptUrl);
            text!("toJSON", Type::ScriptUrl);
        }
    }
}

fn this_object(vm: &mut Vm, c: &NativeCall, class: C) -> JsResult<ObjRef> {
    this_of(vm, &c.this, class)?;
    match c.this {
        Value::Object(o) => Ok(o),
        _ => vm.type_error("Illegal invocation"),
    }
}

/// §3.1 "create a Trusted Type Policy".
fn create_policy(vm: &mut Vm, c: NativeCall) -> R {
    require(vm, &c, 1)?;
    let factory = this_object(vm, &c, C::TrustedTypePolicyFactory)?;
    let name = vm.to_string(&c.arg(0))?;
    let options = c.arg(1);
    if !matches!(options, Value::Object(_) | Value::Null | Value::Undefined) {
        return vm.type_error("the policy's options must be a dictionary");
    }
    let mut slots = vec![Value::String(name.clone())];
    // (In the order of a dictionary's members, which is the slots'.)
    for member in ["createHTML", "createParserOptions", "createScript", "createScriptURL"] {
        let f = dict_get(vm, &options, member)?;
        if !f.is_undefined() && !vm.is_callable(&f) {
            return vm.type_error(&format!("{member} must be a function"));
        }
        slots.push(f);
    }
    let h = host(vm)?;
    let text = to_rust(&name);
    let names = |vm: &Vm| {
        let names = vm.host_obj(factory).and_then(|o| o.native.as_ref()?.downcast_ref::<Vec<JsString>>());
        names.is_some_and(|names| names.contains(&name))
    };
    let exists = names(vm);
    if crate::violation::blocks_policy(vm, &h, &text, exists) {
        return vm.type_error(&format!("the page's policy doesn't allow a trusted type policy '{text}'"));
    }
    let default = text == "default";
    if default && !slot(vm, factory, DEFAULT).is_nullish() {
        return vm.type_error("there is a default policy already");
    }
    let policy = object(vm, &h, C::TrustedTypePolicy, slots);
    if let Some(ho) = vm.host_obj_mut(factory) {
        if default {
            ho.slots[DEFAULT] = Value::Object(policy);
        }
        if let Some(names) = ho.native.as_mut().and_then(|n| n.downcast_mut::<Vec<JsString>>()) {
            if !exists {
                names.push(name);
            }
        }
    }
    Ok(Value::Object(policy))
}

/// An `optional DOMString? = ""` namespace argument.
fn namespace_arg(vm: &mut Vm, v: &Value) -> JsResult<String> {
    Ok(rstr_opt(vm, v, true)?.unwrap_or_default())
}

/// An element's namespace as getAttributeType() and getPropertyType() take it.
fn element_namespace(url: &str) -> Namespace {
    if url.is_empty() {
        Namespace::Html
    } else {
        Namespace::from_url(url)
    }
}

/// TrustedTypePolicyFactory (§2.3.1).
pub fn setup_factory(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "createPolicy", 1, create_policy);
    macro_rules! test {
        ($name:literal, $ty:expr) => {
            op(vm, proto, $name, 1, |vm, c| {
                this_of(vm, &c.this, C::TrustedTypePolicyFactory)?;
                is(vm, &c.arg(0), $ty)
            });
        };
    }
    test!("isHTML", Type::Html);
    test!("isScript", Type::Script);
    test!("isScriptURL", Type::ScriptUrl);
    macro_rules! part {
        ($name:literal, $slot:expr) => {
            attr(
                vm,
                proto,
                $name,
                |vm, c| {
                    let o = this_object(vm, &c, C::TrustedTypePolicyFactory)?;
                    Ok(slot(vm, o, $slot))
                },
                None,
            );
        };
    }
    part!("emptyHTML", EMPTY_HTML);
    part!("emptyScript", EMPTY_SCRIPT);
    part!("defaultPolicy", DEFAULT);
    op(vm, proto, "getAttributeType", 2, |vm, c| {
        this_of(vm, &c.this, C::TrustedTypePolicyFactory)?;
        let tag = rstr(vm, &c.arg(0))?.to_ascii_lowercase();
        let name = rstr(vm, &c.arg(1))?.to_ascii_lowercase();
        let ns = namespace_arg(vm, &c.arg(2))?;
        let attr_ns = namespace_arg(vm, &c.arg(3))?;
        let data = attribute_data((element_namespace(&ns), &tag), &name, Namespace::from_url(&attr_ns));
        Ok(data.map_or(Value::Null, |(ty, _)| js(ty.name())))
    });
    op(vm, proto, "getPropertyType", 2, |vm, c| {
        this_of(vm, &c.this, C::TrustedTypePolicyFactory)?;
        let tag = rstr(vm, &c.arg(0))?.to_ascii_lowercase();
        let property = rstr(vm, &c.arg(1))?;
        let ns = namespace_arg(vm, &c.arg(2))?;
        let html = element_namespace(&ns) == Namespace::Html;
        let ty = match (tag.as_str(), property.as_str()) {
            (_, "innerHTML" | "outerHTML") => Some(Type::Html),
            ("iframe", "srcdoc") if html => Some(Type::Html),
            ("script", "src") if html => Some(Type::ScriptUrl),
            ("script", "innerText" | "text" | "textContent") if html => Some(Type::Script),
            _ => None,
        };
        Ok(ty.map_or(Value::Null, |ty| js(ty.name())))
    });
}

/// §3.2 "create a trusted type", with policy `c.this`.
fn create(vm: &mut Vm, c: &NativeCall, ty: Type) -> R {
    require(vm, c, 1)?;
    let policy = this_object(vm, c, C::TrustedTypePolicy)?;
    let mut args = vec![Value::String(vm.to_string(&c.arg(0))?)];
    args.extend(c.args.iter().skip(1).cloned());
    let function = slot(vm, policy, ty.callback());
    if function.is_undefined() {
        return vm.type_error(&format!("the policy makes no {}", ty.name()));
    }
    let made = policy_value(vm, &function, ty, args)?.unwrap_or_else(|| js_str(""));
    let h = host(vm)?;
    Ok(Value::Object(object(vm, &h, ty.class(), vec![Value::String(made)])))
}

/// TrustedTypePolicy (§2.3.2). `worker`: without createParserOptions(), which is a window's.
pub fn setup_policy(vm: &mut Vm, proto: ObjRef, worker: bool) {
    attr(
        vm,
        proto,
        "name",
        |vm, c| {
            let o = this_object(vm, &c, C::TrustedTypePolicy)?;
            Ok(slot(vm, o, NAME))
        },
        None,
    );
    op(vm, proto, "createHTML", 1, |vm, c| create(vm, &c, Type::Html));
    op(vm, proto, "createScript", 1, |vm, c| create(vm, &c, Type::Script));
    op(vm, proto, "createScriptURL", 1, |vm, c| create(vm, &c, Type::ScriptUrl));
    if worker {
        return;
    }
    op(vm, proto, "createParserOptions", 0, |vm, c| {
        let policy = this_object(vm, &c, C::TrustedTypePolicy)?;
        let options = convert_options(vm, &c.arg(0), Mode::Unsafe)?;
        let function = slot(vm, policy, CREATE_PARSER_OPTIONS);
        if function.is_undefined() {
            return vm.type_error("the policy makes no TrustedHTMLParserOptions");
        }
        let h = host(vm)?;
        let mut args = vec![callback_argument(vm, &h, &options)?];
        args.extend(c.args.iter().skip(1).cloned());
        let Some(made) = policy_options(vm, &function, args)? else {
            return vm.type_error("the policy didn't allow the options");
        };
        let o = object(vm, &h, C::TrustedHTMLParserOptions, Vec::new());
        if let Some(ho) = vm.host_obj_mut(o) {
            ho.native = Some(Box::new(made));
        }
        Ok(Value::Object(o))
    });
}

/// `trustedTypes` (WindowOrWorkerGlobalScope).
pub fn install(vm: &mut Vm, h: &Host, on: ObjRef) {
    let html = object(vm, h, C::TrustedHTML, vec![js("")]);
    let script = object(vm, h, C::TrustedScript, vec![js("")]);
    let slots = vec![Value::Null, Value::Object(html), Value::Object(script)];
    let factory = object(vm, h, C::TrustedTypePolicyFactory, slots);
    if let Some(ho) = vm.host_obj_mut(factory) {
        ho.native = Some(Box::new(Vec::<JsString>::new()));
    }
    h.misc.borrow_mut().insert("trustedTypes", factory);
    attr(
        vm,
        on,
        "trustedTypes",
        |vm, _| {
            let h = host(vm)?;
            let o = h.misc.borrow().get("trustedTypes").copied();
            Ok(o.map_or(Value::Undefined, Value::Object))
        },
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_that_are_sinks() {
        let data = |ns, tag, name, attr_ns| attribute_data((ns, tag), name, attr_ns);
        let (html, svg, none) = (Namespace::Html, Namespace::Svg, Namespace::None);
        assert_eq!(data(html, "p", "onclick", none), Some((Type::Script, "Element onclick".into())));
        assert_eq!(data(html, "p", "onclick", Namespace::XLink), None);
        assert_eq!(data(html, "p", "once", none), None);
        assert_eq!(data(none, "p", "onclick", none), None);
        assert_eq!(data(html, "script", "src", none).map(|d| d.0), Some(Type::ScriptUrl));
        assert_eq!(data(svg, "script", "src", none), None);
        assert_eq!(data(svg, "script", "href", Namespace::XLink).map(|d| d.0), Some(Type::ScriptUrl));
        assert_eq!(data(html, "iframe", "srcdoc", none).map(|d| d.0), Some(Type::Html));
        assert_eq!(data(html, "img", "src", none), None);
    }

    #[test]
    fn joined_input_is_trusted_if_all_of_it_is() {
        let html = |s: &str| Input { ty: Some(Type::Html), value: js_str(s) };
        assert_eq!(Input::joined(&[html("a"), html("b")]).ty, Some(Type::Html));
        let mixed = Input::joined(&[html("a"), Input::string("b")]);
        assert_eq!((mixed.ty, mixed.text().as_str()), (None, "ab"));
    }
}
