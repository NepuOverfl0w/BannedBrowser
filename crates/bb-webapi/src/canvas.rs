//! The canvas element's 2D context (HTML §4.12.5): HTMLCanvasElement's getContext, toDataURL
//! and toBlob; CanvasRenderingContext2D over bb-paint's `Context2D`; CanvasGradient,
//! CanvasPattern, ImageData, TextMetrics and Path2D.
//!
//! A canvas's context lives in `Host::canvases`, by the element (packed node). Gradients,
//! patterns and Path2D objects keep their Rust data in host tables by the objects' payloads.
//!
//! Colour spaces (HTML PredefinedColorSpace): a context's bitmap is in its `colorSpace`;
//! images keep their own (their colour profile) until they are drawn or made into a
//! pattern, and ImageData converts on the way in and out.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use bb_image::color::{ColorSpace, Profile};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::typed::TaKind;
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_paint::canvas::Color;
use bb_paint::canvas2d::{
    Bitmap, CanvasPath, Composite, Context2D, Gradient, GradientKind, LineCap, LineJoin, Matrix, PathBuilder,
    Pattern, Style,
};

use crate::class::C;
use crate::exception::throw;
use crate::host::{dict_get, host, js, rstr, this_node, this_of, with_doc, Host, NodeRef};
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// The canvases' contexts and the 2D API objects' data.
#[derive(Default)]
pub struct CanvasState {
    pub contexts: HashMap<u64, Context2D>,
    /// The context object of each canvas ([SameObject] from getContext).
    pub objects: HashMap<u64, ObjRef>,
    pub gradients: Vec<Gradient>,
    pub patterns: Vec<Pattern>,
    pub paths: Vec<CanvasPath>,
    /// ImageBitmaps' pixels (None once closed or transferred).
    pub bitmaps: Vec<Option<Tagged>>,
    /// Bumped by each drawing operation (the embedder repaints).
    pub generation: u64,
    /// OffscreenCanvas objects, by `key & !OFFSCREEN` (see crate::offscreen).
    pub offscreens: Vec<crate::offscreen::Offscreen>,
    /// ImageBitmapRenderingContexts' output bitmaps, by their canvas's key (None: blank).
    pub renderers: HashMap<u64, crate::offscreen::Renderer>,
    /// Placeholder canvas elements (their control went to an OffscreenCanvas), by element.
    pub placeholders: HashMap<u64, crate::offscreen::Placeholder>,
    /// HTML §4.12.5 origin-clean flags that are false: canvases (element or OffscreenCanvas
    /// keys), ImageBitmaps and CanvasPatterns (by id) that hold CORS-cross-origin pixels.
    pub tainted: HashSet<u64>,
    pub tainted_bitmaps: HashSet<u64>,
    pub tainted_patterns: HashSet<u64>,
}

impl CanvasState {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.objects.values());
    }

    /// What each canvas element of the window's documents shows (HTML §4.12.5): its 2D
    /// context's bitmap, its ImageBitmapRenderingContext's bitmap, or a placeholder
    /// canvas's last frame from its OffscreenCanvas; with the pixels' colour space.
    pub fn element_bitmaps(&self) -> Vec<(NodeRef, Bitmap, Option<Arc<Profile>>)> {
        let elements = |k: &u64| k & crate::offscreen::OFFSCREEN == 0;
        let mut out: Vec<_> = self
            .contexts
            .iter()
            .filter(|(k, _)| elements(k))
            .map(|(&k, c)| (NodeRef::unpack(k), c.bitmap.clone(), space_profile(c.color_space)))
            .collect();
        for (&k, r) in self.renderers.iter().filter(|(k, _)| elements(k)) {
            if let Some((b, p)) = r.output() {
                out.push((NodeRef::unpack(k), b, p));
            }
        }
        for (&k, p) in &self.placeholders {
            if let Some((b, profile)) = &p.frame {
                out.push((NodeRef::unpack(k), b.clone(), profile.clone()));
            }
        }
        out
    }
}

/// Pixels with their colour space (None: sRGB).
pub type Tagged = (Bitmap, Option<Arc<Profile>>);

/// The profile of a predefined colour space (None for sRGB).
pub(crate) fn space_profile(s: ColorSpace) -> Option<Arc<Profile>> {
    (s != ColorSpace::Srgb).then(|| s.profile().clone())
}

/// Premultiplied pixels converted from their colour space to `dest`.
fn to_space((mut b, profile): Tagged, dest: ColorSpace) -> Bitmap {
    let from = profile.as_ref().unwrap_or(ColorSpace::Srgb.profile());
    bb_image::color::convert_pixels(&mut b.data, from, dest.profile());
    b
}

/// Pixels converted for drawing into a context in colour space `dest`: clipped to its gamut,
/// or for a float16 context (`wide`) kept in extended range.
fn to_canvas(t: Tagged, dest: ColorSpace, wide: bool) -> Bitmap {
    if !wide && t.0.wide.is_none() {
        return to_space(t, dest);
    }
    let (b, profile) = t;
    let mut f = b.wide.unwrap_or_else(|| b.data.iter().map(|&v| v as f32).collect());
    let from = profile.as_ref().unwrap_or(ColorSpace::Srgb.profile());
    bb_image::color::convert_premultiplied_f32(&mut f, from, dest.profile(), !wide);
    let mut out = Bitmap::new(b.w, b.h);
    out.wide = Some(f);
    for i in (0..out.data.len()).step_by(4) {
        let p = out.px(i);
        out.set_px(i, p);
    }
    if !wide {
        out.wide = None;
    }
    out
}

/// A PredefinedColorSpace value (WebIDL enum conversion: other strings are a TypeError).
fn color_space_arg(vm: &mut Vm, dict: &Value) -> JsResult<Option<ColorSpace>> {
    match dict_get(vm, dict, "colorSpace")? {
        Value::Undefined => Ok(None),
        v => {
            let name = rstr(vm, &v)?;
            match ColorSpace::from_name(&name) {
                Some(s) => Ok(Some(s)),
                None => vm.type_error(&format!("'{name}' is not a PredefinedColorSpace")),
            }
        }
    }
}

// Context slots: canvas element, fill style object, stroke style object.
pub(crate) const X_CANVAS: usize = 0;
pub(crate) const X_FILL: usize = 1;
pub(crate) const X_STROKE: usize = 2;

pub(crate) fn slot(vm: &Vm, o: ObjRef, i: usize) -> Value {
    vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or(Value::Undefined)
}

pub(crate) fn set_slot(vm: &mut Vm, o: ObjRef, i: usize, v: Value) {
    if let Some(h) = vm.host_obj_mut(o) {
        if h.slots.len() <= i {
            h.slots.resize(i + 1, Value::Null);
        }
        h.slots[i] = v;
    }
}

/// The canvas's size from its width and height attributes (HTML §4.12.5: 300 × 150 by
/// default; non-negative integers).
fn canvas_size(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<(u32, u32)> {
    with_doc(vm, h, n.doc, |d| {
        let get = |name: &str, def: u32| {
            // HTML §2.3.4.2 rules for parsing non-negative integers.
            d.attr(n.id, name)
                .and_then(crate::html::parse_int)
                .filter(|v| *v >= 0)
                .map_or(def, |v| v.min(1 << 15) as u32)
        };
        (get("width", 300), get("height", 150))
    })
}

/// A canvas's width or height attribute changed: a new bitmap and a reset context.
pub fn size_changed(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let has = h.canvas.borrow().contexts.contains_key(&n.pack());
    if !has {
        return Ok(());
    }
    let (w, ht) = canvas_size(vm, h, n)?;
    let mut st = h.canvas.borrow_mut();
    if let Some(c) = st.contexts.get_mut(&n.pack()) {
        c.reset(w, ht);
    }
    st.generation += 1;
    drop(st);
    if let Some(o) = h.canvas.borrow().objects.get(&n.pack()).copied() {
        set_slot(vm, o, X_FILL, Value::Null);
        set_slot(vm, o, X_STROKE, Value::Null);
    }
    h.mark_dirty();
    Ok(())
}

/// A canvas's bitmap (a copy), for the embedder to paint: None without a 2D context.
pub fn bitmap_of(h: &Host, n: NodeRef) -> Option<Bitmap> {
    h.canvas.borrow().contexts.get(&n.pack()).map(|c| c.bitmap.clone())
}

/// A canvas element's output bitmap and its colour space (HTML §4.12.5): its context's
/// bitmap, a placeholder's last frame, or transparent black of the canvas's size.
fn element_output(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Tagged> {
    let key = n.pack();
    {
        let st = h.canvas.borrow();
        if let Some(p) = st.placeholders.get(&key) {
            return Ok(p.frame.clone().unwrap_or_else(|| (Bitmap::new(p.width, p.height), None)));
        }
        if let Some(c) = st.contexts.get(&key) {
            return Ok((c.bitmap.clone(), space_profile(c.color_space)));
        }
    }
    let (w, ht) = canvas_size(vm, h, n)?;
    let out = h.canvas.borrow().renderers.get(&key).and_then(|r| r.output());
    Ok(out.unwrap_or_else(|| (Bitmap::new(w, ht), None)))
}

/// A new 2D context of class `class` (CanvasRenderingContext2D or
/// OffscreenCanvasRenderingContext2D) for the canvas with key `key` (HTML §4.12.5.1 "2D
/// context creation algorithm": its CanvasRenderingContext2DSettings).
pub(crate) fn new_2d_context(
    vm: &mut Vm,
    h: &Host,
    key: u64,
    canvas: Value,
    options: &Value,
    (w, ht): (u32, u32),
    class: C,
) -> JsResult<ObjRef> {
    let alpha = match dict_get(vm, options, "alpha")? {
        Value::Undefined => true,
        v => vm.to_boolean(&v),
    };
    let space = color_space_arg(vm, options)?.unwrap_or_default();
    // CanvasColorType: "unorm8" (the default) or "float16".
    let float16 = match dict_get(vm, options, "colorType")? {
        Value::Undefined => false,
        v => match rstr(vm, &v)?.as_str() {
            "unorm8" => false,
            "float16" => true,
            other => return vm.type_error(&format!("'{other}' is not a CanvasColorType")),
        },
    };
    // The rest of the dictionary's members, in WebIDL order (their getters run); neither
    // changes how this implementation draws.
    for member in ["desynchronized", "willReadFrequently"] {
        let v = dict_get(vm, options, member)?;
        vm.to_boolean(&v);
    }
    let mut ctx = Context2D::new(w, ht);
    ctx.opaque = !alpha;
    ctx.float16 = float16;
    ctx.color_space = space;
    ctx.reset(w, ht);
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, key, false);
    set_slot(vm, o, X_CANVAS, canvas);
    set_slot(vm, o, X_FILL, Value::Null);
    set_slot(vm, o, X_STROKE, Value::Null);
    let mut st = h.canvas.borrow_mut();
    st.contexts.insert(key, ctx);
    st.objects.insert(key, o);
    Ok(o)
}

pub fn setup_canvas_element(vm: &mut Vm, proto: ObjRef) {
    // HTML §4.12.5 getContext(contextId, options): "2d" and "bitmaprenderer" (WebGL and
    // WebGPU aren't supported: null); null for another kind than the canvas already has.
    op(vm, proto, "getContext", 1, |vm, c| {
        let id = rstr(vm, &c.arg(0))?;
        let (h, n) = this_node(vm, &c.this, C::HTMLCanvasElement)?;
        let key = n.pack();
        if h.canvas.borrow().placeholders.contains_key(&key) {
            return throw(vm, "InvalidStateError", "the canvas's control went to an OffscreenCanvas");
        }
        let existing = h.canvas.borrow().objects.get(&key).copied();
        if let Some(o) = existing {
            let class = vm.host_obj(o).map(|x| x.class);
            let same = match id.as_str() {
                "2d" => class == Some(C::CanvasRenderingContext2D as u32),
                "bitmaprenderer" => class == Some(C::ImageBitmapRenderingContext as u32),
                _ => false,
            };
            return Ok(if same { Value::Object(o) } else { Value::Null });
        }
        match id.as_str() {
            "2d" => {
                let size = canvas_size(vm, &h, n)?;
                new_2d_context(vm, &h, key, c.this.clone(), &c.arg(1), size, C::CanvasRenderingContext2D)
                    .map(Value::Object)
            }
            "bitmaprenderer" => {
                crate::offscreen::new_renderer(vm, &h, key, c.this.clone(), &c.arg(1)).map(Value::Object)
            }
            _ => Ok(Value::Null),
        }
    });
    // HTML §4.12.5 transferControlToOffscreen(): the canvas becomes a placeholder for a new
    // OffscreenCanvas of its size.
    op(vm, proto, "transferControlToOffscreen", 0, |vm, c| {
        let (h, n) = this_node(vm, &c.this, C::HTMLCanvasElement)?;
        let key = n.pack();
        let busy = {
            let st = h.canvas.borrow();
            st.objects.contains_key(&key) || st.placeholders.contains_key(&key)
        };
        if busy {
            return throw(vm, "InvalidStateError", "the canvas already has a context or an OffscreenCanvas");
        }
        let size = canvas_size(vm, &h, n)?;
        crate::offscreen::transfer_control(vm, &h, n, size)
    });
    // HTML §4.12.5 toDataURL(type, quality): PNG (other types fall back to it).
    op(vm, proto, "toDataURL", 0, |vm, c| {
        let (h, n) = this_node(vm, &c.this, C::HTMLCanvasElement)?;
        check_element_clean(vm, &h, n)?;
        let png = png_of(vm, &h, n)?;
        match png {
            None => Ok(js("data:,")),
            Some(b) => Ok(js(&format!("data:image/png;base64,{}", crate::window::base64_encode(&b)))),
        }
    });
    // HTML §4.12.5 toBlob(callback, type, quality): the callback gets a PNG Blob in a task.
    op(vm, proto, "toBlob", 1, |vm, c| {
        let cb = c.arg(0);
        if !vm.is_callable(&cb) {
            return vm.type_error("toBlob needs a callback");
        }
        let (h, n) = this_node(vm, &c.this, C::HTMLCanvasElement)?;
        check_element_clean(vm, &h, n)?;
        let blob = match png_of(vm, &h, n)? {
            Some(b) => Value::Object(crate::blob::new_blob(vm, &h, b, "image/png", None, None)),
            None => Value::Null,
        };
        h.tasks.borrow_mut().push_back(crate::host::Task::Call(cb, Value::Undefined, vec![blob]));
        Ok(Value::Undefined)
    });
}

/// A canvas element's pixels may be read (its own context's, or its OffscreenCanvas's for
/// a placeholder).
fn check_element_clean(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let offscreen = crate::offscreen::placeholder_key(&h.canvas.borrow(), n);
    check_clean(vm, h, n.pack())?;
    match offscreen {
        Some(k) => check_clean(vm, h, k),
        None => Ok(()),
    }
}

/// The canvas's bitmap as PNG (None for a zero-sized canvas).
fn png_of(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Option<Vec<u8>>> {
    let (bmp, _) = element_output(vm, h, n)?;
    if bmp.w == 0 || bmp.h == 0 {
        return Ok(None);
    }
    Ok(Some(bmp.encode_png()))
}

// ---- the context ----

/// `this` as a 2D context (CanvasRenderingContext2D or OffscreenCanvasRenderingContext2D,
/// which share their members here): its host, canvas key and object.
fn ctx_key(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, u64, ObjRef)> {
    let id = match vm.host_data(&c.this) {
        Some((class, id))
            if class == C::CanvasRenderingContext2D as u32
                || class == C::OffscreenCanvasRenderingContext2D as u32 =>
        {
            id
        }
        _ => return vm.type_error("Illegal invocation: not a CanvasRenderingContext2D"),
    };
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    Ok((host(vm)?, id, o))
}

/// Run `f` on the context of `this`; drawing bumps the generation.
fn with_ctx<T>(vm: &mut Vm, c: &NativeCall, draw: bool, f: impl FnOnce(&mut Context2D) -> T) -> JsResult<T> {
    let (h, key, _) = ctx_key(vm, c)?;
    let mut st = h.canvas.borrow_mut();
    if draw {
        st.generation += 1;
        h.dirty.set(true);
    }
    match st.contexts.get_mut(&key) {
        Some(ctx) => Ok(f(ctx)),
        None => vm.type_error("the context's canvas is gone"),
    }
}

/// `with_ctx` for text: the context first takes the web fonts its canvas may use (the
/// FontFaceSet of the canvas's document, or of the global for an OffscreenCanvas).
fn with_text_ctx<T>(
    vm: &mut Vm,
    c: &NativeCall,
    draw: bool,
    f: impl FnOnce(&mut Context2D) -> T,
) -> JsResult<T> {
    let (h, key, _) = ctx_key(vm, c)?;
    let element = (key & crate::offscreen::OFFSCREEN == 0).then(|| NodeRef::unpack(key));
    // The document's @font-face rules (a worker has no document).
    let doc = element.map_or(h.main(), |n| n.doc);
    if h.docs.borrow().get(doc as usize).is_some() {
        crate::fonts::sync_css(vm, &h, doc)?;
    }
    let scope = crate::fonts::scope_for(&h, element);
    with_ctx(vm, c, draw, |x| {
        x.fonts = scope;
        f(x)
    })
}

/// `unrestricted double` arguments as f32: None if any is not finite (the many methods
/// that do nothing then).
fn finite_args(vm: &mut Vm, c: &NativeCall, n: usize) -> JsResult<Option<Vec<f32>>> {
    crate::idl::require(vm, c, n)?;
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        v.push(vm.to_number(&c.arg(i))?);
    }
    if v.iter().all(|x| x.is_finite()) {
        Ok(Some(v.into_iter().map(|x| x as f32).collect()))
    } else {
        Ok(None)
    }
}

/// `double` arguments (restricted: TypeError when not finite).
fn doubles(vm: &mut Vm, c: &NativeCall, n: usize) -> JsResult<Vec<f32>> {
    crate::idl::require(vm, c, n)?;
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        let x = vm.to_number(&c.arg(i))?;
        if !x.is_finite() {
            return vm.type_error("the argument is not a finite number");
        }
        v.push(x as f32);
    }
    Ok(v)
}

/// CSS color text for a canvas color (HTML "serialization of a color" for canvas).
fn serialize_color(c: Color) -> String {
    if c.a == 255 {
        format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
    } else {
        let a = c.a as f64 / 255.0;
        // The shortest decimal that round-trips the 8-bit alpha.
        let mut s = String::new();
        for digits in 1..=6 {
            s = format!("{:.*}", digits, a);
            if ((s.parse::<f64>().unwrap_or(0.0) * 255.0).round() as u8) == c.a {
                break;
            }
        }
        let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
        let s = if s.is_empty() { "0".to_string() } else { s };
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, s)
    }
}

/// Parse a CSS color for the canvas (currentColor is black: the canvas's own color isn't
/// computed here).
pub fn parse_color(s: &str) -> Option<Color> {
    let cvs = bb_css::parser::parse_component_values(s);
    let v = bb_css::values::parse_color(&cvs)?;
    let c = v.resolve(bb_css::values::Rgba { r: 0, g: 0, b: 0, a: 255 }, false);
    Some(Color::rgba(c.r, c.g, c.b, c.a))
}

fn style_get(vm: &mut Vm, c: &NativeCall, stroke: bool) -> R {
    let (_, _, o) = ctx_key(vm, c)?;
    let obj = slot(vm, o, if stroke { X_STROKE } else { X_FILL });
    if matches!(obj, Value::Object(_)) {
        return Ok(obj);
    }
    let s = with_ctx(vm, c, false, |ctx| match if stroke { &ctx.state.stroke } else { &ctx.state.fill } {
        Style::Color(col) => serialize_color(*col),
        _ => String::new(),
    })?;
    Ok(js(&s))
}

fn style_set(vm: &mut Vm, c: &NativeCall, stroke: bool) -> R {
    let v = c.arg(0);
    let (h, _, o) = ctx_key(vm, c)?;
    let i = if stroke { X_STROKE } else { X_FILL };
    if let Some((cls, id)) = vm.host_data(&v) {
        if cls == C::CanvasGradient as u32 {
            let g = h.canvas.borrow().gradients.get(id as usize).cloned();
            if let Some(g) = g {
                with_ctx(vm, c, false, |ctx| {
                    let s = Style::Gradient(Arc::new(g));
                    if stroke {
                        ctx.state.stroke = s;
                    } else {
                        ctx.state.fill = s;
                    }
                })?;
                set_slot(vm, o, i, v);
            }
            return Ok(Value::Undefined);
        }
        if cls == C::CanvasPattern as u32 {
            let p = h.canvas.borrow().patterns.get(id as usize).cloned();
            if let Some(p) = p {
                // A pattern that isn't origin-clean taints the canvas when set as a style.
                if h.canvas.borrow().tainted_patterns.contains(&id) {
                    let (_, key, _) = ctx_key(vm, c)?;
                    h.canvas.borrow_mut().tainted.insert(key);
                }
                with_ctx(vm, c, false, |ctx| {
                    let s = Style::Pattern(Arc::new(p));
                    if stroke {
                        ctx.state.stroke = s;
                    } else {
                        ctx.state.fill = s;
                    }
                })?;
                set_slot(vm, o, i, v);
            }
            return Ok(Value::Undefined);
        }
    }
    let s = rstr(vm, &v)?;
    let col = if s.trim().eq_ignore_ascii_case("currentcolor") {
        // HTML: currentColor is the canvas element's computed color (when it is set).
        let canvas = crate::host::node_of(vm, &slot(vm, o, X_CANVAS));
        Some(canvas.and_then(|n| computed_color(vm, &h, n)).unwrap_or(Color::rgba(0, 0, 0, 255)))
    } else {
        parse_color(&s)
    };
    if let Some(col) = col {
        with_ctx(vm, c, false, |ctx| {
            if stroke {
                ctx.state.stroke = Style::Color(col);
            } else {
                ctx.state.fill = Style::Color(col);
            }
        })?;
        set_slot(vm, o, i, Value::Null);
    }
    Ok(Value::Undefined)
}

/// Element `n`'s computed `color`, from the embedder's style.
fn computed_color(vm: &mut Vm, h: &Host, n: NodeRef) -> Option<Color> {
    let values = {
        let docs = h.docs.try_borrow().ok()?;
        let d = docs.get(n.doc as usize)?;
        h.embedder.computed_style(d, n.id)
    };
    let _ = vm;
    let v = values.into_iter().find(|(k, _)| k == "color")?.1;
    parse_color(&v)
}

/// A path argument: a Path2D's path, or None for the current default path.
fn path_arg(vm: &mut Vm, h: &Host, v: &Value) -> Option<CanvasPath> {
    let (cls, id) = vm.host_data(v)?;
    if cls != C::Path2D as u32 {
        return None;
    }
    h.canvas.borrow().paths.get(id as usize).cloned()
}

/// A CanvasFillRule argument ("nonzero" or "evenodd"; others are a TypeError).
fn fill_rule(vm: &mut Vm, v: &Value) -> JsResult<bool> {
    match v {
        Value::Undefined => Ok(false),
        v => match rstr(vm, v)?.as_str() {
            "nonzero" => Ok(false),
            "evenodd" => Ok(true),
            other => vm.type_error(&format!("'{other}' is not a CanvasFillRule")),
        },
    }
}

/// The (path, rule) of fill/clip/isPointInPath-style overloads: ([path,] [rule]).
fn path_and_rule(
    vm: &mut Vm,
    h: &Host,
    c: &NativeCall,
    first: usize,
) -> JsResult<(Option<CanvasPath>, bool)> {
    match path_arg(vm, h, &c.arg(first)) {
        Some(p) => Ok((Some(p), fill_rule(vm, &c.arg(first + 1))?)),
        None => Ok((None, fill_rule(vm, &c.arg(first))?)),
    }
}

/// An image source's pixels for drawing into a context in colour space `dest` (a float16
/// one if `wide`) (HTML CanvasImageSource).
fn image_source(
    vm: &mut Vm,
    h: &Host,
    v: &Value,
    (dest, wide): (ColorSpace, bool),
) -> JsResult<Option<Bitmap>> {
    Ok(image_source_tagged(vm, h, v)?.map(|t| to_canvas(t, dest, wide)))
}

/// An image source's pixels (HTML CanvasImageSource): a canvas, or a loaded image, with
/// their colour space.
fn image_source_tagged(vm: &mut Vm, h: &Host, v: &Value) -> JsResult<Option<Tagged>> {
    let Some(n) = crate::host::node_of(vm, v) else {
        if let Some((cls, id)) = vm.host_data(v) {
            if cls == C::ImageBitmap as u32 {
                return match bitmap_pixels(h, id) {
                    Some(b) => Ok(Some(b)),
                    None => throw(vm, "InvalidStateError", "the ImageBitmap is closed"),
                };
            }
            if cls == C::ImageData as u32 {
                return vm.type_error("ImageData is not a CanvasImageSource");
            }
            if cls == C::OffscreenCanvas as u32 {
                return match crate::offscreen::output(h, id) {
                    Ok(t) => Ok(Some(t)),
                    Err(why) => throw(vm, "InvalidStateError", why),
                };
            }
        }
        return vm.type_error("the image is not an image, canvas or video element");
    };
    let (is_canvas, is_img, src) = with_doc(vm, h, n.doc, |d| {
        (d.is_html(n.id, "canvas"), d.is_html(n.id, "img"), d.attr(n.id, "src").map(str::to_string))
    })?;
    if is_canvas {
        let out = element_output(vm, h, n)?;
        if out.0.w == 0 || out.0.h == 0 {
            return throw(vm, "InvalidStateError", "the canvas has no pixels");
        }
        return Ok(Some(out));
    }
    if is_img {
        // HTML §4.12.5.1 "check the usability of the image argument": a window's img uses its
        // current request (an img of another document has none: its src decides).
        if n.doc == h.main() {
            return Ok(crate::image::bitmap(vm, h, n)?
                .map(|(w, ht, data, profile)| (Bitmap::from_data(w, ht, data.to_vec()), profile)));
        }
        let base = crate::host::base_url(h, n.doc);
        let Some(url) = src.and_then(|s| bb_url::Url::parse_with_base(&s, Some(&base)).ok()) else {
            return Ok(None);
        };
        return Ok(h
            .embedder
            .image_bitmap(&url)
            .map(|img| (Bitmap::from_data(img.width, img.height, img.pixels().to_vec()), img.profile)));
    }
    vm.type_error("the image is not an image or canvas element")
}

/// Whether an image source is origin-clean (HTML §4.12.5.1.15 "the image argument is not
/// origin-clean": a CORS-cross-origin image, or a canvas or ImageBitmap whose origin-clean
/// flag is false).
pub(crate) fn source_clean(vm: &mut Vm, h: &Host, v: &Value) -> JsResult<bool> {
    let Some(n) = crate::host::node_of(vm, v) else {
        return Ok(match vm.host_data(v) {
            Some((cls, id)) if cls == C::ImageBitmap as u32 => {
                !h.canvas.borrow().tainted_bitmaps.contains(&id)
            }
            Some((cls, id)) if cls == C::OffscreenCanvas as u32 => !h.canvas.borrow().tainted.contains(&id),
            _ => true,
        });
    };
    let (is_canvas, is_img, src) = with_doc(vm, h, n.doc, |d| {
        (d.is_html(n.id, "canvas"), d.is_html(n.id, "img"), d.attr(n.id, "src").map(str::to_string))
    })?;
    if is_canvas {
        let st = h.canvas.borrow();
        // A placeholder canvas shows its OffscreenCanvas's frames.
        let offscreen = crate::offscreen::placeholder_key(&st, n);
        return Ok(!st.tainted.contains(&n.pack()) && offscreen.is_none_or(|k| !st.tainted.contains(&k)));
    }
    if is_img {
        if n.doc == h.main() {
            return Ok(!h.images.borrow().get(n).is_some_and(|r| r.cross_origin));
        }
        // Another document's img: its image came without CORS.
        let base = crate::host::base_url(h, n.doc);
        let url = src.and_then(|s| bb_url::Url::parse_with_base(&s, Some(&base)).ok());
        return Ok(url.is_none_or(|u| {
            u.scheme() == "data" || crate::frames::FrameOrigin::of_url(&u).same(&crate::frames::origin(h))
        }));
    }
    Ok(true)
}

/// A read of a canvas's pixels (getImageData, toDataURL, toBlob, convertToBlob) throws a
/// SecurityError when its origin-clean flag is false.
pub(crate) fn check_clean(vm: &mut Vm, h: &Host, key: u64) -> JsResult<()> {
    if h.canvas.borrow().tainted.contains(&key) {
        return throw(vm, "SecurityError", "the canvas has been tainted by cross-origin data");
    }
    Ok(())
}

pub fn setup_context(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "canvas",
        |vm, c| {
            let (_, _, o) = ctx_key(vm, &c)?;
            Ok(slot(vm, o, X_CANVAS))
        },
        None,
    );
    op(vm, proto, "getContextAttributes", 0, |vm, c| {
        ctx_key(vm, &c)?;
        let (opaque, space, float16) =
            with_ctx(vm, &c, false, |ctx| (ctx.opaque, ctx.color_space, ctx.float16))?;
        let o = vm.new_object();
        vm.create_data_property(o, PropKey::lit("alpha"), Value::Bool(!opaque))?;
        vm.create_data_property(o, PropKey::lit("colorSpace"), js(space.name()))?;
        vm.create_data_property(
            o,
            PropKey::lit("colorType"),
            js(if float16 { "float16" } else { "unorm8" }),
        )?;
        vm.create_data_property(o, PropKey::lit("desynchronized"), Value::Bool(false))?;
        vm.create_data_property(o, PropKey::lit("willReadFrequently"), Value::Bool(false))?;
        Ok(Value::Object(o))
    });
    op(vm, proto, "isContextLost", 0, |vm, c| {
        ctx_key(vm, &c)?;
        Ok(Value::Bool(false))
    });
    // State (HTML §4.12.5.1.2).
    op(vm, proto, "save", 0, |vm, c| with_ctx(vm, &c, false, |x| x.save()).map(|_| Value::Undefined));
    op(vm, proto, "restore", 0, |vm, c| {
        let (_, _, o) = ctx_key(vm, &c)?;
        // Style objects are part of the state; restoring a color drops the object.
        with_ctx(vm, &c, false, |x| x.restore())?;
        let (fill_obj, stroke_obj) = with_ctx(vm, &c, false, |x| {
            (!matches!(x.state.fill, Style::Color(_)), !matches!(x.state.stroke, Style::Color(_)))
        })?;
        if !fill_obj {
            set_slot(vm, o, X_FILL, Value::Null);
        }
        if !stroke_obj {
            set_slot(vm, o, X_STROKE, Value::Null);
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "reset", 0, |vm, c| {
        let (_, _, o) = ctx_key(vm, &c)?;
        with_ctx(vm, &c, true, |x| {
            let (w, h) = (x.bitmap.w, x.bitmap.h);
            x.reset(w, h);
        })?;
        set_slot(vm, o, X_FILL, Value::Null);
        set_slot(vm, o, X_STROKE, Value::Null);
        Ok(Value::Undefined)
    });
    // Transformations (HTML §4.12.5.1.8).
    op(vm, proto, "scale", 2, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 2)?;
        let Some(a) = finite_args(vm, &c, 2)? else { return Ok(Value::Undefined) };
        with_ctx(vm, &c, false, |x| {
            x.state.transform = x.state.transform.mul(&Matrix::new(a[0], 0.0, 0.0, a[1], 0.0, 0.0))
        })?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "rotate", 1, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 1)?;
        let Some(a) = finite_args(vm, &c, 1)? else { return Ok(Value::Undefined) };
        let (s, co) = a[0].sin_cos();
        with_ctx(vm, &c, false, |x| {
            x.state.transform = x.state.transform.mul(&Matrix::new(co, s, -s, co, 0.0, 0.0))
        })?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "translate", 2, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 2)?;
        let Some(a) = finite_args(vm, &c, 2)? else { return Ok(Value::Undefined) };
        with_ctx(vm, &c, false, |x| {
            x.state.transform = x.state.transform.mul(&Matrix::new(1.0, 0.0, 0.0, 1.0, a[0], a[1]))
        })?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "transform", 6, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 6)?;
        let Some(a) = finite_args(vm, &c, 6)? else { return Ok(Value::Undefined) };
        with_ctx(vm, &c, false, |x| {
            x.state.transform = x.state.transform.mul(&Matrix::new(a[0], a[1], a[2], a[3], a[4], a[5]))
        })?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "setTransform", 0, |vm, c| {
        ctx_key(vm, &c)?;
        let m = if c.args.len() >= 6 {
            let Some(a) = finite_args(vm, &c, 6)? else { return Ok(Value::Undefined) };
            Matrix::new(a[0], a[1], a[2], a[3], a[4], a[5])
        } else {
            let Some(m) = matrix_init(vm, &c.arg(0))? else { return Ok(Value::Undefined) };
            m
        };
        with_ctx(vm, &c, false, |x| x.state.transform = m)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "resetTransform", 0, |vm, c| {
        ctx_key(vm, &c)?;
        with_ctx(vm, &c, false, |x| x.state.transform = Matrix::IDENTITY).map(|_| Value::Undefined)
    });
    op(vm, proto, "getTransform", 0, |vm, c| {
        ctx_key(vm, &c)?;
        let m = with_ctx(vm, &c, false, |x| x.state.transform)?;
        let f = |x: f32| x as f64;
        let mat = crate::geometry::Mat::from_2d(f(m.a), f(m.b), f(m.c), f(m.d), f(m.e), f(m.f));
        let h = host(vm)?;
        Ok(crate::geometry::new_matrix(vm, &h, C::DOMMatrix, &mat))
    });
    // Compositing and image smoothing.
    num_attr(
        vm,
        proto,
        "globalAlpha",
        |x| x.state.alpha,
        |x, v| {
            if (0.0..=1.0).contains(&v) {
                x.state.alpha = v;
            }
        },
    );
    attr(
        vm,
        proto,
        "globalCompositeOperation",
        |vm, c| {
            let s = with_ctx(vm, &c, false, |x| x.state.composite.name())?;
            Ok(js(s))
        },
        Some(|vm, c| {
            ctx_key(vm, &c)?;
            let s = rstr(vm, &c.arg(0))?;
            if let Some(op) = Composite::parse(&s) {
                with_ctx(vm, &c, false, |x| x.state.composite = op)?;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "imageSmoothingEnabled",
        |vm, c| Ok(Value::Bool(with_ctx(vm, &c, false, |x| x.state.smoothing)?)),
        Some(|vm, c| {
            ctx_key(vm, &c)?;
            let b = vm.to_boolean(&c.arg(0));
            with_ctx(vm, &c, false, |x| x.state.smoothing = b)?;
            Ok(Value::Undefined)
        }),
    );
    // Fill and stroke styles (HTML §4.12.5.1.10).
    attr(vm, proto, "fillStyle", |vm, c| style_get(vm, &c, false), Some(|vm, c| style_set(vm, &c, false)));
    attr(vm, proto, "strokeStyle", |vm, c| style_get(vm, &c, true), Some(|vm, c| style_set(vm, &c, true)));
    op(vm, proto, "createLinearGradient", 4, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 4)?;
        let a = doubles(vm, &c, 4)?;
        new_gradient(vm, GradientKind::Linear { x0: a[0], y0: a[1], x1: a[2], y1: a[3] })
    });
    op(vm, proto, "createRadialGradient", 6, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 6)?;
        let a = doubles(vm, &c, 6)?;
        if a[2] < 0.0 || a[5] < 0.0 {
            return throw(vm, "IndexSizeError", "a radius is negative");
        }
        new_gradient(vm, GradientKind::Radial { x0: a[0], y0: a[1], r0: a[2], x1: a[3], y1: a[4], r1: a[5] })
    });
    op(vm, proto, "createConicGradient", 3, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 3)?;
        let a = doubles(vm, &c, 3)?;
        new_gradient(vm, GradientKind::Conic { angle: a[0], x: a[1], y: a[2] })
    });
    op(vm, proto, "createPattern", 2, |vm, c| {
        let (h, _, _) = ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 2)?;
        let space = with_ctx(vm, &c, false, |x| (x.color_space, x.float16))?;
        let img = image_source(vm, &h, &c.arg(0), space)?;
        let clean = source_clean(vm, &h, &c.arg(0))?;
        let rep = match c.arg(1) {
            Value::Null => String::new(),
            v => rstr(vm, &v)?,
        };
        let (rx, ry) = match rep.as_str() {
            "" | "repeat" => (true, true),
            "repeat-x" => (true, false),
            "repeat-y" => (false, true),
            "no-repeat" => (false, false),
            _ => return throw(vm, "SyntaxError", &format!("'{rep}' is not a repetition")),
        };
        let Some(img) = img else { return Ok(Value::Null) };
        let id = {
            let mut st = h.canvas.borrow_mut();
            st.patterns.push(Pattern {
                image: Arc::new(img),
                repeat_x: rx,
                repeat_y: ry,
                transform: Matrix::IDENTITY,
            });
            let id = st.patterns.len() as u64 - 1;
            if !clean {
                st.tainted_patterns.insert(id);
            }
            id
        };
        let o = vm.new_host_object(Some(h.proto(C::CanvasPattern)), C::CanvasPattern as u32, id, false);
        Ok(Value::Object(o))
    });
    // Shadows (HTML §4.12.5.1.17).
    num_attr(vm, proto, "shadowOffsetX", |x| x.state.shadow_x, |x, v| x.state.shadow_x = v);
    num_attr(vm, proto, "shadowOffsetY", |x| x.state.shadow_y, |x, v| x.state.shadow_y = v);
    num_attr(
        vm,
        proto,
        "shadowBlur",
        |x| x.state.shadow_blur,
        |x, v| {
            if v >= 0.0 {
                x.state.shadow_blur = v;
            }
        },
    );
    attr(
        vm,
        proto,
        "shadowColor",
        |vm, c| {
            let col = with_ctx(vm, &c, false, |x| x.state.shadow_color)?;
            Ok(js(&serialize_color(col)))
        },
        Some(|vm, c| {
            ctx_key(vm, &c)?;
            let s = rstr(vm, &c.arg(0))?;
            if let Some(col) = parse_color(&s) {
                with_ctx(vm, &c, false, |x| x.state.shadow_color = col)?;
            }
            Ok(Value::Undefined)
        }),
    );
    // Line styles (HTML §4.12.5.1.4).
    num_attr(
        vm,
        proto,
        "lineWidth",
        |x| x.state.line_width,
        |x, v| {
            if v > 0.0 {
                x.state.line_width = v;
            }
        },
    );
    num_attr(
        vm,
        proto,
        "miterLimit",
        |x| x.state.miter_limit,
        |x, v| {
            if v > 0.0 {
                x.state.miter_limit = v;
            }
        },
    );
    num_attr(vm, proto, "lineDashOffset", |x| x.state.dash_offset, |x, v| x.state.dash_offset = v);
    attr(
        vm,
        proto,
        "lineCap",
        |vm, c| {
            let s = with_ctx(vm, &c, false, |x| match x.state.cap {
                LineCap::Butt => "butt",
                LineCap::Round => "round",
                LineCap::Square => "square",
            })?;
            Ok(js(s))
        },
        Some(|vm, c| {
            ctx_key(vm, &c)?;
            let s = rstr(vm, &c.arg(0))?;
            let cap = match s.as_str() {
                "butt" => LineCap::Butt,
                "round" => LineCap::Round,
                "square" => LineCap::Square,
                _ => return Ok(Value::Undefined),
            };
            with_ctx(vm, &c, false, |x| x.state.cap = cap)?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "lineJoin",
        |vm, c| {
            let s = with_ctx(vm, &c, false, |x| match x.state.join {
                LineJoin::Round => "round",
                LineJoin::Bevel => "bevel",
                LineJoin::Miter => "miter",
            })?;
            Ok(js(s))
        },
        Some(|vm, c| {
            ctx_key(vm, &c)?;
            let s = rstr(vm, &c.arg(0))?;
            let j = match s.as_str() {
                "round" => LineJoin::Round,
                "bevel" => LineJoin::Bevel,
                "miter" => LineJoin::Miter,
                _ => return Ok(Value::Undefined),
            };
            with_ctx(vm, &c, false, |x| x.state.join = j)?;
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "setLineDash", 1, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 1)?;
        let arr = c.arg(0);
        let Value::Object(o) = &arr else { return vm.type_error("setLineDash needs a sequence") };
        let key = PropKey::Sym(vm.realm.sym_iterator.clone());
        let f = vm.get(*o, &key)?;
        let items = crate::url::iter_values(vm, &arr, &f)?;
        let mut v = Vec::with_capacity(items.len());
        for i in items {
            let x = vm.to_number(&i)?;
            if !x.is_finite() || x < 0.0 {
                return Ok(Value::Undefined);
            }
            v.push(x as f32);
        }
        if v.len() % 2 == 1 {
            let copy = v.clone();
            v.extend(copy);
        }
        with_ctx(vm, &c, false, |x| x.state.dash = v)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "getLineDash", 0, |vm, c| {
        ctx_key(vm, &c)?;
        let d = with_ctx(vm, &c, false, |x| x.state.dash.clone())?;
        let vals = d.into_iter().map(|x| Value::Number(x as f64)).collect();
        Ok(Value::Object(vm.new_array(vals)))
    });
    // Text styles (HTML §4.12.5.1.5).
    str_attr(
        vm,
        proto,
        "font",
        |x| serialize_font(&x.state.font),
        |x, v| {
            if bb_paint::canvas2d::parse_font(v).is_some() {
                x.state.font = v.to_string();
            }
        },
    );
    str_attr(
        vm,
        proto,
        "textAlign",
        |x| x.state.text_align.clone(),
        |x, v| {
            if matches!(v, "start" | "end" | "left" | "right" | "center") {
                x.state.text_align = v.to_string();
            }
        },
    );
    str_attr(
        vm,
        proto,
        "textBaseline",
        |x| x.state.text_baseline.clone(),
        |x, v| {
            if matches!(v, "top" | "hanging" | "middle" | "alphabetic" | "ideographic" | "bottom") {
                x.state.text_baseline = v.to_string();
            }
        },
    );
    str_attr(
        vm,
        proto,
        "direction",
        |x| x.state.direction.clone(),
        |x, v| {
            if matches!(v, "ltr" | "rtl" | "inherit") {
                x.state.direction = v.to_string();
            }
        },
    );
    // HTML §4.12.5.1.8: letterSpacing and wordSpacing are CSS lengths (others are ignored).
    str_attr(
        vm,
        proto,
        "letterSpacing",
        |x| x.state.letter_spacing.css(),
        |x, v| {
            if let Some(sp) = bb_paint::canvas2d::Spacing::parse(v) {
                x.state.letter_spacing = sp;
            }
        },
    );
    str_attr(
        vm,
        proto,
        "wordSpacing",
        |x| x.state.word_spacing.css(),
        |x, v| {
            if let Some(sp) = bb_paint::canvas2d::Spacing::parse(v) {
                x.state.word_spacing = sp;
            }
        },
    );
    // The enumerated text styles (CanvasFontKerning, CanvasFontStretch,
    // CanvasFontVariantCaps, CanvasTextRendering): a value outside the enum is ignored.
    // HTML §4.12.5.1.18 imageSmoothingQuality: an enumerated hint (invalid values are
    // ignored); this user agent smooths the same way at every quality.
    str_attr(
        vm,
        proto,
        "imageSmoothingQuality",
        |x| x.state.smoothing_quality.to_string(),
        |x, v| {
            if let Some(k) = pick(v, &["low", "medium", "high"]) {
                x.state.smoothing_quality = k;
            }
        },
    );
    str_attr(
        vm,
        proto,
        "fontKerning",
        |x| x.state.font_kerning.to_string(),
        |x, v| {
            if let Some(k) = pick(v, &["auto", "normal", "none"]) {
                x.state.font_kerning = k;
            }
        },
    );
    str_attr(
        vm,
        proto,
        "fontStretch",
        |x| x.state.font_stretch.to_string(),
        |x, v| {
            if let Some(k) = pick(v, &FONT_STRETCHES) {
                x.state.font_stretch = k;
            }
        },
    );
    str_attr(
        vm,
        proto,
        "fontVariantCaps",
        |x| x.state.font_variant_caps.to_string(),
        |x, v| {
            if let Some(k) = pick(
                v,
                &[
                    "normal",
                    "small-caps",
                    "all-small-caps",
                    "petite-caps",
                    "all-petite-caps",
                    "unicase",
                    "titling-caps",
                ],
            ) {
                x.state.font_variant_caps = k;
            }
        },
    );
    str_attr(
        vm,
        proto,
        "textRendering",
        |x| x.state.text_rendering.to_string(),
        |x, v| {
            if let Some(k) = pick(v, &["auto", "optimizeSpeed", "optimizeLegibility", "geometricPrecision"]) {
                x.state.text_rendering = k;
            }
        },
    );
    // Rectangles (HTML §4.12.5.1.14).
    for (name, kind) in [("fillRect", 0.0), ("strokeRect", 1.0), ("clearRect", 2.0)] {
        let f = bb_js::vm::realm::native_with(vm, name, 4, rect_op, false, vec![Value::Number(kind)]);
        vm.heap.obj_mut(proto).props.insert(PropKey::named(name), method_prop(f));
    }
    // Paths (HTML §4.12.5.1.6 CanvasPath, and the current default path).
    setup_path_methods(vm, proto, PathOwner::Context);
    op(vm, proto, "beginPath", 0, |vm, c| {
        ctx_key(vm, &c)?;
        with_ctx(vm, &c, false, |x| x.path = CanvasPath::new()).map(|_| Value::Undefined)
    });
    op(vm, proto, "fill", 0, |vm, c| {
        let (h, _, _) = ctx_key(vm, &c)?;
        let (p, rule) = path_and_rule(vm, &h, &c, 0)?;
        with_ctx(vm, &c, true, |x| x.fill(p.as_ref(), rule))?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "stroke", 0, |vm, c| {
        let (h, _, _) = ctx_key(vm, &c)?;
        let p = path_arg(vm, &h, &c.arg(0));
        with_ctx(vm, &c, true, |x| x.stroke(p.as_ref()))?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "clip", 0, |vm, c| {
        let (h, _, _) = ctx_key(vm, &c)?;
        let (p, rule) = path_and_rule(vm, &h, &c, 0)?;
        with_ctx(vm, &c, false, |x| x.clip(p.as_ref(), rule))?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "isPointInPath", 2, |vm, c| {
        let (h, _, _) = ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 2)?;
        let p = path_arg(vm, &h, &c.arg(0));
        let first = if p.is_some() { 1 } else { 0 };
        let x = vm.to_number(&c.arg(first))? as f32;
        let y = vm.to_number(&c.arg(first + 1))? as f32;
        let rule = fill_rule(vm, &c.arg(first + 2))?;
        let r = with_ctx(vm, &c, false, |cx| cx.point_in_path(p.as_ref(), x, y, rule))?;
        Ok(Value::Bool(r))
    });
    op(vm, proto, "isPointInStroke", 2, |vm, c| {
        let (h, _, _) = ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 2)?;
        let p = path_arg(vm, &h, &c.arg(0));
        let first = if p.is_some() { 1 } else { 0 };
        let x = vm.to_number(&c.arg(first))? as f32;
        let y = vm.to_number(&c.arg(first + 1))? as f32;
        let r = with_ctx(vm, &c, false, |cx| cx.point_in_stroke(p.as_ref(), x, y))?;
        Ok(Value::Bool(r))
    });
    // Text (HTML §4.12.5.1.7).
    for (name, stroke) in [("fillText", false), ("strokeText", true)] {
        let f: bb_js::vm::heap::NativeFn =
            if stroke { |vm, c| text_op(vm, &c, true) } else { |vm, c| text_op(vm, &c, false) };
        op(vm, proto, name, 3, f);
    }
    op(vm, proto, "measureText", 1, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 1)?;
        let s = rstr(vm, &c.arg(0))?;
        let m = with_text_ctx(vm, &c, false, |x| x.measure_text(&s))?;
        let h = host(vm)?;
        let o = vm.new_host_object(Some(h.proto(C::TextMetrics)), C::TextMetrics as u32, 0, false);
        let vals = [
            m.width,
            m.actual_left,
            m.actual_right,
            m.font_ascent,
            m.font_descent,
            m.actual_ascent,
            m.actual_descent,
            m.em_ascent,
            m.em_descent,
            m.hanging,
            m.alphabetic,
            m.ideographic,
        ];
        if let Some(ho) = vm.host_obj_mut(o) {
            ho.slots = vals.iter().map(|&v| Value::Number(v as f64)).collect();
        }
        Ok(Value::Object(o))
    });
    // Images (HTML §4.12.5.1.15).
    op(vm, proto, "drawImage", 3, |vm, c| {
        let (h, _, _) = ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 3)?;
        let n = c.args.len();
        if !(n == 3 || n == 5 || n == 9) {
            return vm.type_error("drawImage takes 3, 5 or 9 arguments");
        }
        let mut v = Vec::with_capacity(n - 1);
        for i in 1..n {
            v.push(vm.to_number(&c.arg(i))? as f32);
        }
        let space = with_ctx(vm, &c, false, |x| (x.color_space, x.float16))?;
        let Some(img) = image_source(vm, &h, &c.arg(0), space)? else { return Ok(Value::Undefined) };
        let (iw, ih) = (img.w as f32, img.h as f32);
        let (sx, sy, sw, sh, dx, dy, dw, dh) = match n {
            3 => (0.0, 0.0, iw, ih, v[0], v[1], iw, ih),
            5 => (0.0, 0.0, iw, ih, v[0], v[1], v[2], v[3]),
            _ => (v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]),
        };
        with_ctx(vm, &c, true, |x| x.draw_image(&img, sx, sy, sw, sh, dx, dy, dw, dh))?;
        // Step 6 of the drawImage steps: a source that isn't origin-clean taints the canvas.
        if !source_clean(vm, &h, &c.arg(0))? {
            let (_, key, _) = ctx_key(vm, &c)?;
            h.canvas.borrow_mut().tainted.insert(key);
        }
        Ok(Value::Undefined)
    });
    // Pixel manipulation (HTML §4.12.5.1.16).
    op(vm, proto, "createImageData", 1, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 1)?;
        let (w, ht, space) = if vm.host_data(&c.arg(0)).is_some_and(|(k, _)| k == C::ImageData as u32) {
            // createImageData(imagedata): the same size and colour space.
            let Value::Object(o) = c.arg(0) else { return Ok(Value::Undefined) };
            (num_slot(vm, o, 1) as u32, num_slot(vm, o, 2) as u32, image_data_space(vm, o))
        } else {
            let w = long(vm, &c.arg(0))?;
            let ht = long(vm, &c.arg(1))?;
            let space = color_space_arg(vm, &c.arg(2))?;
            if w == 0 || ht == 0 {
                return throw(vm, "IndexSizeError", "the size is zero");
            }
            let space = match space {
                Some(s) => s,
                None => with_ctx(vm, &c, false, |x| x.color_space)?,
            };
            (w.unsigned_abs() as u32, ht.unsigned_abs() as u32, space)
        };
        new_image_data(vm, vec![0; (w as usize) * (ht as usize) * 4], w, ht, space)
    });
    op(vm, proto, "getImageData", 4, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 4)?;
        let mut a = [0i64; 4];
        for (i, slot) in a.iter_mut().enumerate() {
            *slot = long(vm, &c.arg(i))?;
        }
        if a[2] == 0 || a[3] == 0 {
            return throw(vm, "IndexSizeError", "the size is zero");
        }
        let (h, key, _) = ctx_key(vm, &c)?;
        check_clean(vm, &h, key)?;
        let (mut sx, mut sy, mut sw, mut sh) = (a[0], a[1], a[2], a[3]);
        if sw < 0 {
            sx += sw;
            sw = -sw;
        }
        if sh < 0 {
            sy += sh;
            sh = -sh;
        }
        if sw.saturating_mul(sh) > (1 << 28) {
            return throw(vm, "IndexSizeError", "the rectangle is too large");
        }
        let wanted = color_space_arg(vm, &c.arg(4))?;
        let (sx, sy, sw, sh) = (sx as i32, sy as i32, sw as u32, sh as u32);
        let (space, float16) = with_ctx(vm, &c, false, |x| (x.color_space, x.float16))?;
        // The ImageData's colour space: the settings' or the context's.
        let out = wanted.unwrap_or(space);
        let data = if float16 {
            // Convert before quantizing: colours outside the canvas's gamut may be inside
            // the ImageData's.
            let mut f = with_ctx(vm, &c, false, |x| x.get_image_data_f32(sx, sy, sw, sh))?;
            bb_image::color::convert_straight_f32(&mut f, space.profile(), out.profile(), true);
            f.iter().map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8).collect()
        } else {
            let mut data = with_ctx(vm, &c, false, |x| x.get_image_data(sx, sy, sw, sh))?;
            bb_image::color::convert_straight(&mut data, space.profile(), out.profile());
            data
        };
        new_image_data(vm, data, sw, sh, out)
    });
    op(vm, proto, "putImageData", 3, |vm, c| {
        ctx_key(vm, &c)?;
        crate::idl::require(vm, &c, 3)?;
        let img = c.arg(0);
        if !vm.host_data(&img).is_some_and(|(k, _)| k == C::ImageData as u32) {
            return vm.type_error("putImageData needs an ImageData");
        }
        let Value::Object(io) = img else { return Ok(Value::Undefined) };
        let dx = long(vm, &c.arg(1))? as i32;
        let dy = long(vm, &c.arg(2))? as i32;
        let (w, ht) = (num_slot(vm, io, 1) as u32, num_slot(vm, io, 2) as u32);
        let dirty = if c.args.len() >= 7 {
            let mut d = [0i32; 4];
            for (i, slot) in d.iter_mut().enumerate() {
                *slot = long(vm, &c.arg(3 + i))? as i32;
            }
            (d[0], d[1], d[2], d[3])
        } else {
            (0, 0, w as i32, ht as i32)
        };
        let mut bytes = vm.buffer_source_bytes(&slot(vm, io, 0)).unwrap_or_default();
        let from = image_data_space(vm, io);
        with_ctx(vm, &c, true, |x| {
            if x.float16 {
                let mut f: Vec<f32> = bytes.iter().map(|&v| v as f32 / 255.0).collect();
                bb_image::color::convert_straight_f32(&mut f, from.profile(), x.color_space.profile(), false);
                x.put_image_data_f32(&f, w, ht, dx, dy, dirty)
            } else {
                bb_image::color::convert_straight(&mut bytes, from.profile(), x.color_space.profile());
                x.put_image_data(&bytes, w, ht, dx, dy, dirty)
            }
        })?;
        Ok(Value::Undefined)
    });
}

fn method_prop(f: ObjRef) -> bb_js::vm::heap::Prop {
    bb_js::vm::heap::Prop {
        slot: bb_js::vm::heap::Slot::Data(Value::Object(f)),
        writable: true,
        enumerable: true,
        configurable: true,
    }
}

fn num_slot(vm: &Vm, o: ObjRef, i: usize) -> f64 {
    match slot(vm, o, i) {
        Value::Number(n) => n,
        _ => 0.0,
    }
}

/// WebIDL `long` conversion.
fn long(vm: &mut Vm, v: &Value) -> JsResult<i64> {
    Ok(vm.to_int32(v)? as i64)
}

/// DOMMatrix2DInit (a, b, c, d, e, f with m11 … m42 aliases), for setTransform.
/// A DOMMatrix2DInit, validated and fixed up (Geometry §6.1); None if an entry isn't finite
/// (the canvas methods then do nothing).
fn matrix_init(vm: &mut Vm, v: &Value) -> JsResult<Option<Matrix>> {
    let m = crate::geometry::matrix_2d_init(vm, v)?;
    let vals = [m.m[0][0], m.m[0][1], m.m[1][0], m.m[1][1], m.m[3][0], m.m[3][1]];
    if vals.iter().any(|x| !x.is_finite()) {
        return Ok(None);
    }
    let f = |x: f64| x as f32;
    Ok(Some(Matrix::new(f(vals[0]), f(vals[1]), f(vals[2]), f(vals[3]), f(vals[4]), f(vals[5]))))
}

/// A numeric attribute of the context (unrestricted double: non-finite values are ignored).
fn num_attr(
    vm: &mut Vm,
    proto: ObjRef,
    name: &str,
    get: fn(&Context2D) -> f32,
    set: fn(&mut Context2D, f32),
) {
    // Natives can't capture: the getter and setter find theirs in a table, by index.
    NUM_ATTRS.with(|t| t.borrow_mut().push((name.to_string(), get, set)));
    let idx = NUM_ATTRS.with(|t| t.borrow().len() - 1);
    crate::idl::attr_with(
        vm,
        proto,
        name,
        |vm, c| {
            let i = attr_index(vm, &c);
            let Some(get) = NUM_ATTRS.with(|t| t.borrow().get(i).map(|x| x.1)) else {
                return Ok(Value::Undefined);
            };
            let v = with_ctx(vm, &c, false, |x| get(x))?;
            Ok(Value::Number(v as f64))
        },
        Some(|vm, c| {
            ctx_key(vm, &c)?;
            let v = vm.to_number(&c.arg(0))?;
            if !v.is_finite() {
                return Ok(Value::Undefined);
            }
            let i = attr_index(vm, &c);
            let Some(set) = NUM_ATTRS.with(|t| t.borrow().get(i).map(|x| x.2)) else {
                return Ok(Value::Undefined);
            };
            with_ctx(vm, &c, false, |x| set(x, v as f32))?;
            Ok(Value::Undefined)
        }),
        vec![Value::Number(idx as f64)],
    );
}

type NumAttr = (String, fn(&Context2D) -> f32, fn(&mut Context2D, f32));
type StrAttr = (String, fn(&Context2D) -> String, fn(&mut Context2D, &str));

thread_local! {
    static NUM_ATTRS: std::cell::RefCell<Vec<NumAttr>> = const { std::cell::RefCell::new(Vec::new()) };
    static STR_ATTRS: std::cell::RefCell<Vec<StrAttr>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn attr_index(vm: &Vm, c: &NativeCall) -> usize {
    match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as usize,
        _ => usize::MAX,
    }
}

/// A string attribute of the context (DOMString; the setter ignores unknown values).
/// CanvasFontStretch's values.
const FONT_STRETCHES: [&str; 9] = [
    "ultra-condensed",
    "extra-condensed",
    "condensed",
    "semi-condensed",
    "normal",
    "semi-expanded",
    "expanded",
    "extra-expanded",
    "ultra-expanded",
];

/// `v` as one of an enum's values (WebIDL enums match exactly).
fn pick(v: &str, values: &[&'static str]) -> Option<&'static str> {
    values.iter().copied().find(|k| *k == v)
}

fn str_attr(
    vm: &mut Vm,
    proto: ObjRef,
    name: &str,
    get: fn(&Context2D) -> String,
    set: fn(&mut Context2D, &str),
) {
    STR_ATTRS.with(|t| t.borrow_mut().push((name.to_string(), get, set)));
    let idx = STR_ATTRS.with(|t| t.borrow().len() - 1);
    crate::idl::attr_with(
        vm,
        proto,
        name,
        |vm, c| {
            let i = attr_index(vm, &c);
            let Some(get) = STR_ATTRS.with(|t| t.borrow().get(i).map(|x| x.1)) else {
                return Ok(Value::Undefined);
            };
            let v = with_ctx(vm, &c, false, |x| get(x))?;
            Ok(js(&v))
        },
        Some(|vm, c| {
            ctx_key(vm, &c)?;
            let v = rstr(vm, &c.arg(0))?;
            let i = attr_index(vm, &c);
            let Some(set) = STR_ATTRS.with(|t| t.borrow().get(i).map(|x| x.2)) else {
                return Ok(Value::Undefined);
            };
            with_ctx(vm, &c, false, |x| set(x, &v))?;
            Ok(Value::Undefined)
        }),
        vec![Value::Number(idx as f64)],
    );
}

/// The canvas font serialized as CSS (HTML: the font attribute's getter).
fn serialize_font(s: &str) -> String {
    let Some(f) = bb_paint::canvas2d::parse_font(s) else { return s.to_string() };
    let mut out = String::new();
    if f.italic {
        out.push_str("italic ");
    }
    match f.weight {
        400 => {}
        700 => out.push_str("bold "),
        w => out.push_str(&format!("{w} ")),
    }
    let size = if f.size.fract() == 0.0 { format!("{}", f.size as i64) } else { format!("{}", f.size) };
    out.push_str(&format!("{size}px "));
    let fams: Vec<String> =
        f.families.iter().map(|x| if x.contains(' ') { format!("\"{x}\"") } else { x.clone() }).collect();
    out.push_str(&fams.join(", "));
    out
}

fn rect_op(vm: &mut Vm, c: NativeCall) -> R {
    ctx_key(vm, &c)?;
    let kind = match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as u8,
        _ => 0,
    };
    let Some(a) = finite_args(vm, &c, 4)? else {
        ctx_key(vm, &c)?;
        return Ok(Value::Undefined);
    };
    with_ctx(vm, &c, true, |x| match kind {
        0 => x.fill_rect(a[0], a[1], a[2], a[3]),
        1 => x.stroke_rect(a[0], a[1], a[2], a[3]),
        _ => x.clear_rect(a[0], a[1], a[2], a[3]),
    })?;
    Ok(Value::Undefined)
}

fn text_op(vm: &mut Vm, c: &NativeCall, stroke: bool) -> R {
    ctx_key(vm, c)?;
    crate::idl::require(vm, c, 3)?;
    let s = rstr(vm, &c.arg(0))?;
    let x = vm.to_number(&c.arg(1))? as f32;
    let y = vm.to_number(&c.arg(2))? as f32;
    let max = match c.arg(3) {
        Value::Undefined => None,
        v => Some(vm.to_number(&v)? as f32),
    };
    with_text_ctx(vm, c, true, |cx| cx.text(&s, x, y, max, stroke))?;
    Ok(Value::Undefined)
}

fn new_gradient(vm: &mut Vm, kind: GradientKind) -> R {
    let h = host(vm)?;
    let id = {
        let mut st = h.canvas.borrow_mut();
        st.gradients.push(Gradient { kind, stops: Vec::new() });
        st.gradients.len() as u64 - 1
    };
    Ok(Value::Object(vm.new_host_object(
        Some(h.proto(C::CanvasGradient)),
        C::CanvasGradient as u32,
        id,
        false,
    )))
}

pub fn setup_gradient(vm: &mut Vm, proto: ObjRef) {
    // HTML addColorStop(offset, color).
    op(vm, proto, "addColorStop", 2, |vm, c| {
        let (_, id) = this_of(vm, &c.this, C::CanvasGradient)?;
        let off = vm.to_number(&c.arg(0))?;
        if !off.is_finite() {
            return vm.type_error("the offset is not finite");
        }
        let s = rstr(vm, &c.arg(1))?;
        if !(0.0..=1.0).contains(&off) {
            return throw(vm, "IndexSizeError", "the offset must be in 0–1");
        }
        let Some(col) = parse_color(&s) else {
            return throw(vm, "SyntaxError", &format!("'{s}' is not a color"));
        };
        let h = host(vm)?;
        if let Some(g) = h.canvas.borrow_mut().gradients.get_mut(id as usize) {
            g.add_stop(off as f32, col);
        }
        Ok(Value::Undefined)
    });
}

pub fn setup_pattern(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "setTransform", 0, |vm, c| {
        let (_, id) = this_of(vm, &c.this, C::CanvasPattern)?;
        let Some(m) = matrix_init(vm, &c.arg(0))? else { return Ok(Value::Undefined) };
        let h = host(vm)?;
        if let Some(p) = h.canvas.borrow_mut().patterns.get_mut(id as usize) {
            p.transform = m;
        }
        Ok(Value::Undefined)
    });
}

pub fn setup_text_metrics(vm: &mut Vm, proto: ObjRef) {
    let names = [
        "width",
        "actualBoundingBoxLeft",
        "actualBoundingBoxRight",
        "fontBoundingBoxAscent",
        "fontBoundingBoxDescent",
        "actualBoundingBoxAscent",
        "actualBoundingBoxDescent",
        "emHeightAscent",
        "emHeightDescent",
        "hangingBaseline",
        "alphabeticBaseline",
        "ideographicBaseline",
    ];
    for (i, name) in names.iter().enumerate() {
        crate::idl::attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                this_of(vm, &c.this, C::TextMetrics)?;
                let i = attr_index(vm, &c);
                let Value::Object(o) = c.this else { return Ok(Value::Undefined) };
                Ok(slot(vm, o, i))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
}

// ---- ImageData (HTML §4.12.5.1.16) ----

fn image_data_object(vm: &mut Vm, value: &Value) -> JsResult<ObjRef> {
    match value {
        Value::Object(object)
            if vm.host_obj(*object).is_some_and(|host| host.class == C::ImageData as u32) =>
        {
            Ok(*object)
        }
        _ => vm.type_error("Illegal invocation: not an ImageData"),
    }
}

/// HTML §4.12.5.1.16: serialize the actual pixel array through the shared graph
/// memory, not through the author's data getter or by flattening its buffer.
pub(crate) fn serialize_image_data(vm: &Vm, object: ObjRef) -> bb_js::vm::clone::HostSerialization {
    bb_js::vm::clone::HostSerialization {
        data: bb_js::vm::clone::HostSer {
            class: C::ImageData as u32,
            strings: vec![image_data_space(vm, object).name().to_string()],
            numbers: vec![num_slot(vm, object, 1), num_slot(vm, object, 2)],
            ..Default::default()
        },
        fields: vec![slot(vm, object, 0)],
    }
}

pub(crate) fn deserialize_image_data(vm: &mut Vm, data: &bb_js::vm::clone::HostSer) -> R {
    let h = host(vm)?;
    let object = vm.new_host_object(Some(h.proto(C::ImageData)), C::ImageData as u32, 0, false);
    if let Some(host) = vm.host_obj_mut(object) {
        host.slots = vec![
            Value::Undefined,
            Value::Number(data.numbers.first().copied().unwrap_or(0.0)),
            Value::Number(data.numbers.get(1).copied().unwrap_or(0.0)),
            js(data.strings.first().map_or("srgb", String::as_str)),
        ];
    }
    Ok(Value::Object(object))
}

pub(crate) fn deserialize_image_data_fields(vm: &mut Vm, object: ObjRef, values: Vec<Value>) -> JsResult<()> {
    let [Value::Object(array)] = values.as_slice() else {
        return throw(vm, "DataCloneError", "missing ImageData pixel array");
    };
    if !vm.ta_view(*array).is_some_and(|view| view.0 == TaKind::Uint8Clamped) {
        return throw(vm, "DataCloneError", "invalid ImageData pixel array");
    }
    set_slot(vm, object, 0, Value::Object(*array));
    Ok(())
}

/// An ImageData's colour space (its fourth slot).
fn image_data_space(vm: &Vm, o: ObjRef) -> ColorSpace {
    match slot(vm, o, 3) {
        Value::String(s) => ColorSpace::from_name(&bb_js::vm::to_rust(&s)).unwrap_or_default(),
        _ => ColorSpace::Srgb,
    }
}

fn new_image_data(vm: &mut Vm, data: Vec<u8>, w: u32, h: u32, space: ColorSpace) -> R {
    let host = host(vm)?;
    let buf = vm.new_array_buffer(data);
    let ctor = vm.realm.ta_ctors[TaKind::Uint8Clamped.index()];
    let arr = vm.construct(ctor, vec![Value::Object(buf)], None)?;
    let o = vm.new_host_object(Some(host.proto(C::ImageData)), C::ImageData as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![arr, Value::Number(w as f64), Value::Number(h as f64), js(space.name())];
    }
    Ok(Value::Object(o))
}

pub fn image_data_ctor(vm: &mut Vm, c: NativeCall) -> R {
    if c.new_target.is_none() {
        return vm.type_error("ImageData requires 'new'");
    }
    if c.args.len() < 2 {
        return vm.type_error("ImageData needs at least 2 arguments");
    }
    // new ImageData(data, sw [, sh]) or new ImageData(sw, sh).
    let first = c.arg(0);
    let is_array =
        matches!(&first, Value::Object(o) if vm.ta_view(*o).is_some_and(|v| v.0 == TaKind::Uint8Clamped));
    if is_array {
        let Value::Object(arr) = first else { return Ok(Value::Undefined) };
        let len = vm.ta_view(arr).map_or(0, |v| v.3) as u64;
        let sw = vm.to_uint32(&c.arg(1))? as u64;
        if len == 0 || len % 4 != 0 {
            return throw(vm, "InvalidStateError", "the data length is not a non-zero multiple of 4");
        }
        if sw == 0 || (len / 4) % sw != 0 {
            return throw(vm, "IndexSizeError", "the data length is not a multiple of the width");
        }
        let sh = len / 4 / sw;
        if !c.arg(2).is_undefined() && vm.to_uint32(&c.arg(2))? as u64 != sh {
            return throw(vm, "IndexSizeError", "the height doesn't match the data");
        }
        let space = color_space_arg(vm, &c.arg(3))?.unwrap_or_default();
        let h = host(vm)?;
        let o = vm.new_host_object(Some(h.proto(C::ImageData)), C::ImageData as u32, 0, false);
        if let Some(ho) = vm.host_obj_mut(o) {
            ho.slots = vec![
                Value::Object(arr),
                Value::Number(sw as f64),
                Value::Number(sh as f64),
                js(space.name()),
            ];
        }
        return Ok(Value::Object(o));
    }
    let sw = vm.to_uint32(&c.arg(0))?;
    let sh = vm.to_uint32(&c.arg(1))?;
    let space = color_space_arg(vm, &c.arg(2))?.unwrap_or_default();
    if sw == 0 || sh == 0 {
        return throw(vm, "IndexSizeError", "the size is zero");
    }
    if (sw as u64) * (sh as u64) > (1 << 28) {
        return throw(vm, "IndexSizeError", "the image data is too large");
    }
    new_image_data(vm, vec![0; sw as usize * sh as usize * 4], sw, sh, space)
}

pub fn setup_image_data(vm: &mut Vm, proto: ObjRef) {
    for (name, i) in [("data", 0usize), ("width", 1), ("height", 2)] {
        crate::idl::attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let o = image_data_object(vm, &c.this)?;
                let i = attr_index(vm, &c);
                Ok(slot(vm, o, i))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    attr(
        vm,
        proto,
        "colorSpace",
        |vm, c| {
            let o = image_data_object(vm, &c.this)?;
            Ok(js(image_data_space(vm, o).name()))
        },
        None,
    );
}

// ---- Path2D (HTML §4.12.5.1.6) ----

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathOwner {
    Context,
    Path2D,
}

pub fn path2d_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Path2D requires 'new'") };
    let h = host(vm)?;
    let path = match c.arg(0) {
        Value::Undefined => CanvasPath::new(),
        v => match path_arg(vm, &h, &v) {
            Some(p) => p,
            None => {
                let d = rstr(vm, &v)?;
                bb_paint::canvas2d::parse_svg_path(&d)
            }
        },
    };
    let id = {
        let mut st = h.canvas.borrow_mut();
        st.paths.push(path);
        st.paths.len() as u64 - 1
    };
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::Path2D),
    };
    Ok(Value::Object(vm.new_host_object(Some(proto), C::Path2D as u32, id, false)))
}

pub fn setup_path2d(vm: &mut Vm, proto: ObjRef) {
    setup_path_methods(vm, proto, PathOwner::Path2D);
    op(vm, proto, "addPath", 1, |vm, c| {
        let (_, id) = this_of(vm, &c.this, C::Path2D)?;
        let h = host(vm)?;
        let Some(other) = path_arg(vm, &h, &c.arg(0)) else { return vm.type_error("addPath needs a Path2D") };
        let Some(m) = matrix_init(vm, &c.arg(1))? else { return Ok(Value::Undefined) };
        if let Some(p) = h.canvas.borrow_mut().paths.get_mut(id as usize) {
            p.add(&other.transformed(&m));
        }
        Ok(Value::Undefined)
    });
}

/// Run `f` with the path builder of `this`: the context's default path (with its
/// transform) or a Path2D's (identity).
fn with_builder(vm: &mut Vm, c: &NativeCall, f: impl FnOnce(&mut PathBuilder)) -> JsResult<()> {
    if let Some((cls, id)) = vm.host_data(&c.this) {
        if cls == C::Path2D as u32 {
            let h = host(vm)?;
            let mut st = h.canvas.borrow_mut();
            if let Some(p) = st.paths.get_mut(id as usize) {
                f(&mut PathBuilder { path: p, m: Matrix::IDENTITY });
            }
            return Ok(());
        }
    }
    with_ctx(vm, c, false, |x| f(&mut x.builder()))
}

fn path_this_check(vm: &mut Vm, c: &NativeCall, owner: PathOwner) -> JsResult<()> {
    match owner {
        PathOwner::Context => ctx_key(vm, c).map(|_| ()),
        PathOwner::Path2D => this_of(vm, &c.this, C::Path2D).map(|_| ()),
    }
}

fn setup_path_methods(vm: &mut Vm, proto: ObjRef, owner: PathOwner) {
    let tag = Value::Number(if owner == PathOwner::Context { 0.0 } else { 1.0 });
    let define = |vm: &mut Vm, name: &str, len: u32, f: bb_js::vm::heap::NativeFn| {
        let m = bb_js::vm::realm::native_with(vm, name, len, f, false, vec![tag.clone()]);
        vm.heap.obj_mut(proto).props.insert(PropKey::named(name), method_prop(m));
    };
    fn owner_of(vm: &Vm, c: &NativeCall) -> PathOwner {
        match crate::idl::callee_slots(vm, c.callee).first() {
            Some(Value::Number(n)) if *n == 1.0 => PathOwner::Path2D,
            _ => PathOwner::Context,
        }
    }
    define(vm, "closePath", 0, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        with_builder(vm, &c, |b| b.close())?;
        Ok(Value::Undefined)
    });
    define(vm, "moveTo", 2, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 2)? else { return Ok(Value::Undefined) };
        with_builder(vm, &c, |b| b.move_to(a[0], a[1]))?;
        Ok(Value::Undefined)
    });
    define(vm, "lineTo", 2, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 2)? else { return Ok(Value::Undefined) };
        with_builder(vm, &c, |b| b.line_to(a[0], a[1]))?;
        Ok(Value::Undefined)
    });
    define(vm, "quadraticCurveTo", 4, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 4)? else { return Ok(Value::Undefined) };
        with_builder(vm, &c, |b| b.quad_to(a[0], a[1], a[2], a[3]))?;
        Ok(Value::Undefined)
    });
    define(vm, "bezierCurveTo", 6, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 6)? else { return Ok(Value::Undefined) };
        with_builder(vm, &c, |b| b.cubic_to(a[0], a[1], a[2], a[3], a[4], a[5]))?;
        Ok(Value::Undefined)
    });
    define(vm, "arcTo", 5, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 5)? else { return Ok(Value::Undefined) };
        if a[4] < 0.0 {
            return throw(vm, "IndexSizeError", "the radius is negative");
        }
        with_builder(vm, &c, |b| b.arc_to(a[0], a[1], a[2], a[3], a[4]))?;
        Ok(Value::Undefined)
    });
    define(vm, "rect", 4, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 4)? else { return Ok(Value::Undefined) };
        with_builder(vm, &c, |b| b.rect(a[0], a[1], a[2], a[3]))?;
        Ok(Value::Undefined)
    });
    define(vm, "roundRect", 4, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 4)? else { return Ok(Value::Undefined) };
        let radii = round_rect_radii(vm, &c.arg(4))?;
        let Some(radii) = radii else { return Ok(Value::Undefined) };
        with_builder(vm, &c, |b| b.round_rect(a[0], a[1], a[2], a[3], radii))?;
        Ok(Value::Undefined)
    });
    define(vm, "arc", 5, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 5)? else { return Ok(Value::Undefined) };
        if a[2] < 0.0 {
            return throw(vm, "IndexSizeError", "the radius is negative");
        }
        let ccw = vm.to_boolean(&c.arg(5));
        with_builder(vm, &c, |b| b.ellipse(a[0], a[1], a[2], a[2], 0.0, a[3], a[4], ccw))?;
        Ok(Value::Undefined)
    });
    define(vm, "ellipse", 7, |vm, c| {
        path_this_check(vm, &c, owner_of(vm, &c))?;
        let Some(a) = finite_args(vm, &c, 7)? else { return Ok(Value::Undefined) };
        if a[2] < 0.0 || a[3] < 0.0 {
            return throw(vm, "IndexSizeError", "a radius is negative");
        }
        let ccw = vm.to_boolean(&c.arg(7));
        with_builder(vm, &c, |b| b.ellipse(a[0], a[1], a[2], a[3], a[4], a[5], a[6], ccw))?;
        Ok(Value::Undefined)
    });
}

/// roundRect's radii argument (HTML roundRect steps 1–8): 1 to 4 numbers or DOMPointInits.
/// None when a value isn't finite (the call does nothing).
fn round_rect_radii(vm: &mut Vm, v: &Value) -> JsResult<Option<[(f32, f32); 4]>> {
    let items: Vec<Value> = match v {
        Value::Undefined => vec![Value::Number(0.0)],
        Value::Object(o)
            if !vm.is_callable(v)
                && vm.get(*o, &PropKey::Sym(vm.realm.sym_iterator.clone()))?.is_nullish() =>
        {
            vec![v.clone()]
        }
        Value::Object(o) => {
            let key = PropKey::Sym(vm.realm.sym_iterator.clone());
            let f = vm.get(*o, &key)?;
            crate::url::iter_values(vm, v, &f)?
        }
        v => vec![v.clone()],
    };
    if items.is_empty() || items.len() > 4 {
        return vm.range_error("roundRect takes 1 to 4 radii");
    }
    let mut rs = Vec::with_capacity(items.len());
    for it in items {
        let (x, y) = match &it {
            Value::Object(_) => {
                let x = dict_get(vm, &it, "x")?;
                let y = dict_get(vm, &it, "y")?;
                let x = if x.is_undefined() { 0.0 } else { vm.to_number(&x)? };
                let y = if y.is_undefined() { 0.0 } else { vm.to_number(&y)? };
                (x, y)
            }
            _ => {
                let n = vm.to_number(&it)?;
                (n, n)
            }
        };
        if !x.is_finite() || !y.is_finite() {
            return Ok(None);
        }
        if x < 0.0 || y < 0.0 {
            return vm.range_error("a radius is negative");
        }
        rs.push((x as f32, y as f32));
    }
    Ok(Some(match rs.len() {
        1 => [rs[0]; 4],
        2 => [rs[0], rs[1], rs[0], rs[1]],
        3 => [rs[0], rs[1], rs[2], rs[1]],
        _ => [rs[0], rs[1], rs[2], rs[3]],
    }))
}

// ---- ImageBitmap (HTML §8.10) ----

pub(crate) fn bitmap_object(vm: &mut Vm, h: &Host, b: Tagged) -> Value {
    let id = {
        let mut st = h.canvas.borrow_mut();
        st.bitmaps.push(Some(b));
        st.bitmaps.len() as u64 - 1
    };
    Value::Object(vm.new_host_object(Some(h.proto(C::ImageBitmap)), C::ImageBitmap as u32, id, false))
}

/// Clear an ImageBitmap's origin-clean flag.
pub(crate) fn taint_bitmap(vm: &Vm, h: &Host, bitmap: &Value) {
    if let Some((_, id)) = vm.host_data(bitmap) {
        h.canvas.borrow_mut().tainted_bitmaps.insert(id);
    }
}

/// An ImageBitmap's pixels (None once closed).
pub(crate) fn bitmap_pixels(h: &Host, id: u64) -> Option<Tagged> {
    h.canvas.borrow().bitmaps.get(id as usize).and_then(|b| b.clone())
}

pub fn setup_image_bitmap(vm: &mut Vm, proto: ObjRef) {
    for (name, w) in [("width", true), ("height", false)] {
        let f: bb_js::vm::heap::NativeFn = if w {
            |vm, c| {
                let (_, id) = this_of(vm, &c.this, C::ImageBitmap)?;
                let h = host(vm)?;
                Ok(Value::Number(bitmap_pixels(&h, id).map_or(0.0, |b| b.0.w as f64)))
            }
        } else {
            |vm, c| {
                let (_, id) = this_of(vm, &c.this, C::ImageBitmap)?;
                let h = host(vm)?;
                Ok(Value::Number(bitmap_pixels(&h, id).map_or(0.0, |b| b.0.h as f64)))
            }
        };
        attr(vm, proto, name, f, None);
    }
    op(vm, proto, "close", 0, |vm, c| {
        let (_, id) = this_of(vm, &c.this, C::ImageBitmap)?;
        let h = host(vm)?;
        if let Some(b) = h.canvas.borrow_mut().bitmaps.get_mut(id as usize) {
            *b = None;
        }
        Ok(Value::Undefined)
    });
}

/// The pixels of an ImageBitmapSource (HTML §8.10 createImageBitmap step 3 by type).
fn bitmap_source(vm: &mut Vm, h: &Host, v: &Value) -> JsResult<Result<Tagged, &'static str>> {
    if let Some((cls, id)) = vm.host_data(v) {
        if cls == C::ImageBitmap as u32 {
            return Ok(bitmap_pixels(h, id).ok_or("the ImageBitmap is closed"));
        }
        if cls == C::ImageData as u32 {
            let &Value::Object(o) = v else { return Ok(Err("not an ImageData")) };
            let (w, ht) = (num_slot(vm, o, 1) as u32, num_slot(vm, o, 2) as u32);
            let mut data = vm.buffer_source_bytes(&slot(vm, o, 0)).unwrap_or_default();
            bb_image::premultiply(&mut data);
            return Ok(Ok((Bitmap::from_data(w, ht, data), space_profile(image_data_space(vm, o)))));
        }
        if let Some((bytes, _, _)) = crate::blob::blob_data(vm, v) {
            return Ok(match bb_image::decode_tagged(&bytes) {
                Ok(img) => Ok((Bitmap::from_data(img.width, img.height, img.pixels().to_vec()), img.profile)),
                Err(_) => Err("the blob isn't a decodable image"),
            });
        }
    }
    match image_source_tagged(vm, h, v)? {
        Some(b) => Ok(Ok(b)),
        None => Ok(Err("the image isn't available")),
    }
}

/// createImageBitmap(image [, sx, sy, sw, sh] [, options]) (HTML §8.10).
pub fn create_image_bitmap(vm: &mut Vm, c: NativeCall) -> R {
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.create_resolving_functions(p);
    let r = (|| -> JsResult<Value> {
        let h = host(vm)?;
        let src = bitmap_source(vm, &h, &c.arg(0))?;
        // The bitmap's origin-clean flag is the source's (HTML §8.10 createImageBitmap).
        let clean = source_clean(vm, &h, &c.arg(0))?;
        let crop = if c.args.len() >= 5 {
            let mut a = [0i64; 4];
            for (i, s) in a.iter_mut().enumerate() {
                *s = long(vm, &c.arg(1 + i))?;
            }
            if a[2] == 0 || a[3] == 0 {
                return vm.range_error("the crop rectangle is empty");
            }
            Some(a)
        } else {
            None
        };
        let opts = if crop.is_some() { c.arg(5) } else { c.arg(1) };
        let rw = dict_get(vm, &opts, "resizeWidth")?;
        let rh = dict_get(vm, &opts, "resizeHeight")?;
        let rw = if rw.is_undefined() { None } else { Some(vm.to_uint32(&rw)?) };
        let rh = if rh.is_undefined() { None } else { Some(vm.to_uint32(&rh)?) };
        if rw == Some(0) || rh == Some(0) {
            return throw(vm, "InvalidStateError", "the resize size is zero");
        }
        let orient = dict_get(vm, &opts, "imageOrientation")?;
        let flip = !orient.is_undefined() && rstr(vm, &orient)? == "flipY";
        // colorSpaceConversion "none": the encoded values, without their colour profile.
        let conversion = dict_get(vm, &opts, "colorSpaceConversion")?;
        let convert = match conversion {
            Value::Undefined => true,
            v => match rstr(vm, &v)?.as_str() {
                "default" => true,
                "none" => false,
                other => return vm.type_error(&format!("'{other}' is not a ColorSpaceConversion")),
            },
        };
        let (src, profile) = match src {
            Ok((b, p)) => (b, p.filter(|_| convert)),
            Err(why) => return throw(vm, "InvalidStateError", why),
        };
        // Crop (areas outside the source are transparent), then resize and flip.
        let (sx, sy, sw, sh) = match crop {
            Some([x, y, w, ht]) => {
                let (x, w) = if w < 0 { (x + w, -w) } else { (x, w) };
                let (y, ht) = if ht < 0 { (y + ht, -ht) } else { (y, ht) };
                (x, y, w as u32, ht as u32)
            }
            None => (0, 0, src.w, src.h),
        };
        if sw == 0 || sh == 0 || (sw as u64) * (sh as u64) > (1 << 28) {
            return throw(vm, "InvalidStateError", "the image has no pixels");
        }
        let (ow, oh) = match (rw, rh) {
            (Some(w), Some(ht)) => (w, ht),
            (Some(w), None) => (w, ((sh as u64 * w as u64) / sw as u64).max(1) as u32),
            (None, Some(ht)) => (((sw as u64 * ht as u64) / sh as u64).max(1) as u32, ht),
            (None, None) => (sw, sh),
        };
        if (ow as u64) * (oh as u64) > (1 << 28) {
            return throw(vm, "InvalidStateError", "the image is too large");
        }
        let mut ctx = Context2D::new(ow, oh);
        ctx.state.smoothing = true;
        if flip {
            ctx.state.transform = Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, oh as f32);
        }
        ctx.state.composite = Composite::Copy;
        ctx.draw_image(&src, sx as f32, sy as f32, sw as f32, sh as f32, 0.0, 0.0, ow as f32, oh as f32);
        let bitmap = bitmap_object(vm, &h, (ctx.bitmap, profile));
        if !clean {
            taint_bitmap(vm, &h, &bitmap);
        }
        Ok(bitmap)
    })();
    match r {
        Ok(v) => vm.call(&resolve, Value::Undefined, vec![v])?,
        Err(e) => vm.call(&reject, Value::Undefined, vec![e])?,
    };
    Ok(Value::Object(p))
}

// ImageBitmap is serializable and transferable (HTML §8.10): its pixels and colour space
// travel; a closed (detached) bitmap can't be cloned.

/// The serialization steps (None: not an ImageBitmap; Err: it is closed).
pub(crate) fn serialize_bitmap(vm: &mut Vm, o: ObjRef) -> Option<JsResult<bb_js::vm::clone::HostSer>> {
    let (class, id) = vm.host_data(&Value::Object(o))?;
    if class != C::ImageBitmap as u32 {
        return None;
    }
    let h = host(vm).ok()?;
    // HTML §8.10 serialization steps 1: a bitmap that isn't origin-clean can't be cloned.
    if h.canvas.borrow().tainted_bitmaps.contains(&id) {
        return Some(throw(vm, "DataCloneError", "the ImageBitmap is not origin-clean"));
    }
    let Some((b, profile)) = bitmap_pixels(&h, id) else {
        return Some(throw(vm, "DataCloneError", "the ImageBitmap is detached"));
    };
    let mut numbers = vec![b.w as f64, b.h as f64];
    numbers.extend(profile.map(|p| p.to_numbers()).unwrap_or_default());
    Some(Ok(bb_js::vm::clone::HostSer { class, bytes: b.data, strings: Vec::new(), numbers }))
}

/// The deserialization steps.
pub(crate) fn deserialize_bitmap(vm: &mut Vm, s: &bb_js::vm::clone::HostSer) -> R {
    let h = host(vm)?;
    let (w, ht) =
        (s.numbers.first().copied().unwrap_or(0.0) as u32, s.numbers.get(1).copied().unwrap_or(0.0) as u32);
    if (w as usize) * (ht as usize) * 4 != s.bytes.len() {
        return throw(vm, "DataCloneError", "a malformed ImageBitmap");
    }
    let profile = s.numbers.get(2..).and_then(Profile::from_numbers).map(Arc::new);
    Ok(bitmap_object(vm, &h, (Bitmap::from_data(w, ht, s.bytes.clone()), profile)))
}

/// A transferred ImageBitmap's pixels.
struct TransferredBitmap(Bitmap, Option<Arc<Profile>>);

pub(crate) fn bitmap_transferable(vm: &Vm, o: ObjRef) -> Option<bool> {
    let (class, id) = vm.host_data(&Value::Object(o))?;
    if class != C::ImageBitmap as u32 {
        return None;
    }
    let h = vm.host::<Host>()?;
    let open = h.canvas.borrow().bitmaps.get(id as usize).is_some_and(Option::is_some);
    Some(open)
}

/// The transfer steps: the bitmap here is detached (closed) and its pixels move.
pub(crate) fn transfer_bitmap(vm: &mut Vm, o: ObjRef) -> Option<JsResult<Box<dyn std::any::Any + Send>>> {
    let (class, id) = vm.host_data(&Value::Object(o))?;
    if class != C::ImageBitmap as u32 {
        return None;
    }
    let h = match host(vm) {
        Ok(h) => h,
        Err(e) => return Some(Err(e)),
    };
    // HTML §8.10 transfer steps 1: a bitmap that isn't origin-clean can't be transferred.
    if h.canvas.borrow().tainted_bitmaps.contains(&id) {
        return Some(throw(vm, "DataCloneError", "the ImageBitmap is not origin-clean"));
    }
    let taken = h.canvas.borrow_mut().bitmaps.get_mut(id as usize).and_then(Option::take);
    Some(match taken {
        Some((b, p)) => Ok(Box::new(TransferredBitmap(b, p))),
        None => throw(vm, "DataCloneError", "the ImageBitmap is detached"),
    })
}

/// The transfer-receiving steps (Err(b): not a transferred bitmap).
pub(crate) fn receive_bitmap(
    vm: &mut Vm,
    b: Box<dyn std::any::Any + Send>,
) -> Result<R, Box<dyn std::any::Any + Send>> {
    let t = b.downcast::<TransferredBitmap>()?;
    Ok(host(vm).map(|h| bitmap_object(vm, &h, (t.0, t.1))))
}
