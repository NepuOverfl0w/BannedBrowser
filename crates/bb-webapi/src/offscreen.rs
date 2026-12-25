//! OffscreenCanvas (HTML §4.12.5.3) and ImageBitmapRenderingContext (HTML §4.12.5.2).
//!
//! An OffscreenCanvas's payload is a key with the `OFFSCREEN` bit set; its 2D context
//! lives in `CanvasState::contexts` under that key, beside the canvas elements' contexts
//! (keyed by packed node), and shares their members (canvas.rs). An
//! ImageBitmapRenderingContext keeps its output bitmap in `CanvasState::renderers` under
//! its canvas's key, either kind.
//!
//! A canvas element whose control went to an OffscreenCanvas (transferControlToOffscreen)
//! is a placeholder: in each rendering update of its event loop the OffscreenCanvas's
//! bitmap is pushed to it as its frame. Once the OffscreenCanvas moves to another agent
//! (a worker), the placeholder keeps its last frame: frames don't cross threads yet.

use std::rc::Rc;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};
use bb_paint::canvas2d::Bitmap;

use crate::canvas::{set_slot, slot, space_profile, Tagged, X_CANVAS, X_FILL, X_STROKE};
use crate::class::C;
use crate::exception::throw;
use crate::host::{host, rstr, this_of, Host, NodeRef};
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// The key bit of OffscreenCanvas objects (packed nodes never set it).
pub const OFFSCREEN: u64 = 1 << 63;

/// The largest bitmap side (as for canvas elements).
const MAX_SIDE: u64 = 1 << 15;

/// An OffscreenCanvas's context mode (HTML §4.12.5.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    None,
    TwoD,
    BitmapRenderer,
    /// Transferred away ([[Detached]]).
    Detached,
}

pub struct Offscreen {
    pub width: u64,
    pub height: u64,
    pub mode: Mode,
    /// The placeholder canvas element, in this agent.
    pub placeholder: Option<NodeRef>,
}

/// An ImageBitmapRenderingContext's state.
pub struct Renderer {
    pub alpha: bool,
    /// The output bitmap: None is the blank one (transparent black of the canvas's size).
    pub bitmap: Option<Tagged>,
}

impl Renderer {
    /// The output bitmap (None: blank); with alpha false it is shown opaque (HTML
    /// §4.12.5.2: over an opaque black backdrop, which premultiplied is alpha 255).
    pub fn output(&self) -> Option<Tagged> {
        let (mut b, p) = self.bitmap.clone()?;
        if !self.alpha {
            for i in (0..b.data.len()).step_by(4) {
                let mut px = b.px(i);
                px[3] = 255.0;
                b.set_px(i, px);
            }
        }
        Some((b, p))
    }
}

/// A placeholder canvas element's state.
pub struct Placeholder {
    pub width: u32,
    pub height: u32,
    /// The last frame pushed from the OffscreenCanvas.
    pub frame: Option<Tagged>,
}

fn side(v: u64) -> u32 {
    v.min(MAX_SIDE) as u32
}

fn index(key: u64) -> usize {
    (key & !OFFSCREEN) as usize
}

/// The key of the OffscreenCanvas that placeholder canvas `n` shows, if any.
pub(crate) fn placeholder_key(st: &crate::canvas::CanvasState, n: NodeRef) -> Option<u64> {
    st.offscreens.iter().position(|o| o.placeholder == Some(n)).map(|i| OFFSCREEN | i as u64)
}

/// WebIDL §3.2.4.8 ConvertToInt for `[EnforceRange] unsigned long long`.
fn enforce_range(vm: &mut Vm, v: &Value) -> JsResult<u64> {
    let x = vm.to_number(v)?;
    if !x.is_finite() {
        return vm.type_error("the value is not a finite number");
    }
    let x = x.trunc();
    if !(0.0..=9007199254740991.0).contains(&x) {
        return vm.type_error("the value is out of range for an unsigned long long");
    }
    Ok(x as u64)
}

fn new_offscreen(vm: &mut Vm, h: &Host, width: u64, height: u64, placeholder: Option<NodeRef>) -> ObjRef {
    let proto = h.proto(C::OffscreenCanvas);
    new_offscreen_with(vm, h, proto, (width, height), placeholder)
}

fn new_offscreen_with(
    vm: &mut Vm,
    h: &Host,
    proto: ObjRef,
    (width, height): (u64, u64),
    placeholder: Option<NodeRef>,
) -> ObjRef {
    let key = {
        let mut st = h.canvas.borrow_mut();
        st.offscreens.push(Offscreen { width, height, mode: Mode::None, placeholder });
        OFFSCREEN | (st.offscreens.len() as u64 - 1)
    };
    vm.new_host_object(Some(proto), C::OffscreenCanvas as u32, key, false)
}

/// new OffscreenCanvas(width, height).
pub fn ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("OffscreenCanvas requires 'new'") };
    let w = enforce_range(vm, &c.arg(0))?;
    let ht = enforce_range(vm, &c.arg(1))?;
    let h = host(vm)?;
    // WebIDL §3.7.1 step: the prototype comes from NewTarget (subclasses).
    let proto = match vm.get(nt, &bb_js::vm::PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::OffscreenCanvas),
    };
    Ok(Value::Object(new_offscreen_with(vm, &h, proto, (w, ht), None)))
}

/// HTMLCanvasElement transferControlToOffscreen() (the element's checks are done).
pub(crate) fn transfer_control(vm: &mut Vm, h: &Host, n: NodeRef, (w, ht): (u32, u32)) -> R {
    h.canvas.borrow_mut().placeholders.insert(n.pack(), Placeholder { width: w, height: ht, frame: None });
    Ok(Value::Object(new_offscreen(vm, h, w as u64, ht as u64, Some(n))))
}

fn this_offscreen(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, u64)> {
    let (_, key) = this_of(vm, &c.this, C::OffscreenCanvas)?;
    Ok((host(vm)?, key))
}

fn mode(h: &Host, key: u64) -> Mode {
    h.canvas.borrow().offscreens.get(index(key)).map_or(Mode::Detached, |o| o.mode)
}

/// An OffscreenCanvas's bitmap with its colour space, for drawing or encoding it (Err:
/// why it can't be used: detached or without pixels).
pub(crate) fn output(h: &Host, key: u64) -> Result<Tagged, &'static str> {
    let st = h.canvas.borrow();
    let Some(o) = st.offscreens.get(index(key)) else { return Err("not an OffscreenCanvas") };
    if o.mode == Mode::Detached {
        return Err("the OffscreenCanvas is detached");
    }
    if o.width == 0 || o.height == 0 {
        return Err("the OffscreenCanvas has no pixels");
    }
    let blank = || (Bitmap::new(side(o.width), side(o.height)), None);
    Ok(match o.mode {
        Mode::TwoD => st
            .contexts
            .get(&key)
            .map(|c| (c.bitmap.clone(), space_profile(c.color_space)))
            .unwrap_or_else(blank),
        Mode::BitmapRenderer => st.renderers.get(&key).and_then(Renderer::output).unwrap_or_else(blank),
        _ => blank(),
    })
}

/// The width/height setters: a new size resets a 2D context (HTML §4.12.5.3).
fn set_size(vm: &mut Vm, c: &NativeCall, width: bool) -> R {
    let v = enforce_range(vm, &c.arg(0))?;
    let (h, key) = this_offscreen(vm, c)?;
    let (w, ht, m) = {
        let mut st = h.canvas.borrow_mut();
        let Some(o) = st.offscreens.get_mut(index(key)) else { return Ok(Value::Undefined) };
        if width {
            o.width = v;
        } else {
            o.height = v;
        }
        (o.width, o.height, o.mode)
    };
    if m == Mode::TwoD {
        let obj = {
            let mut st = h.canvas.borrow_mut();
            if let Some(ctx) = st.contexts.get_mut(&key) {
                ctx.reset(side(w), side(ht));
            }
            st.generation += 1;
            st.objects.get(&key).copied()
        };
        if let Some(o) = obj {
            set_slot(vm, o, X_FILL, Value::Null);
            set_slot(vm, o, X_STROKE, Value::Null);
        }
    }
    Ok(Value::Undefined)
}

pub fn setup_offscreen(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "width",
        |vm, c| {
            let (h, key) = this_offscreen(vm, &c)?;
            let st = h.canvas.borrow();
            let o = st.offscreens.get(index(key));
            Ok(Value::Number(o.filter(|o| o.mode != Mode::Detached).map_or(0, |o| o.width) as f64))
        },
        Some(|vm, c| set_size(vm, &c, true)),
    );
    attr(
        vm,
        proto,
        "height",
        |vm, c| {
            let (h, key) = this_offscreen(vm, &c)?;
            let st = h.canvas.borrow();
            let o = st.offscreens.get(index(key));
            Ok(Value::Number(o.filter(|o| o.mode != Mode::Detached).map_or(0, |o| o.height) as f64))
        },
        Some(|vm, c| set_size(vm, &c, false)),
    );
    // getContext(contextId, options): contextId is an OffscreenRenderingContextId.
    op(vm, proto, "getContext", 1, |vm, c| {
        let (h, key) = this_offscreen(vm, &c)?;
        let id = rstr(vm, &c.arg(0))?;
        if !matches!(id.as_str(), "2d" | "bitmaprenderer" | "webgl" | "webgl2" | "webgpu") {
            return vm.type_error(&format!("'{id}' is not an OffscreenRenderingContextId"));
        }
        let m = mode(&h, key);
        match (m, id.as_str()) {
            (Mode::Detached, _) => throw(vm, "InvalidStateError", "the OffscreenCanvas is detached"),
            (Mode::TwoD, "2d") | (Mode::BitmapRenderer, "bitmaprenderer") => {
                Ok(h.canvas.borrow().objects.get(&key).copied().map_or(Value::Null, Value::Object))
            }
            (Mode::None, "2d") => {
                let size = {
                    let st = h.canvas.borrow();
                    let o = &st.offscreens[index(key)];
                    (side(o.width), side(o.height))
                };
                let o = crate::canvas::new_2d_context(
                    vm,
                    &h,
                    key,
                    c.this.clone(),
                    &c.arg(1),
                    size,
                    C::OffscreenCanvasRenderingContext2D,
                )?;
                h.canvas.borrow_mut().offscreens[index(key)].mode = Mode::TwoD;
                Ok(Value::Object(o))
            }
            (Mode::None, "bitmaprenderer") => {
                let o = new_renderer(vm, &h, key, c.this.clone(), &c.arg(1))?;
                h.canvas.borrow_mut().offscreens[index(key)].mode = Mode::BitmapRenderer;
                Ok(Value::Object(o))
            }
            // WebGL and WebGPU aren't supported; another kind than the canvas has.
            _ => Ok(Value::Null),
        }
    });
    // transferToImageBitmap(): the bitmap moves to an ImageBitmap and a blank one of the
    // same size replaces it (the 2D context's state stays).
    op(vm, proto, "transferToImageBitmap", 0, |vm, c| {
        let (h, key) = this_offscreen(vm, &c)?;
        let taken = {
            let mut st = h.canvas.borrow_mut();
            let st = &mut *st;
            let Some(o) = st.offscreens.get(index(key)) else {
                return vm.type_error("not an OffscreenCanvas");
            };
            let (w, ht) = (side(o.width), side(o.height));
            match o.mode {
                Mode::TwoD => st.contexts.get_mut(&key).map(|ctx| {
                    let b = std::mem::replace(&mut ctx.bitmap, Bitmap::new(0, 0));
                    ctx.clear_bitmap(w, ht);
                    (b, space_profile(ctx.color_space))
                }),
                Mode::BitmapRenderer => st.renderers.get_mut(&key).map(|r| {
                    let out = r.output().unwrap_or_else(|| (Bitmap::new(w, ht), None));
                    r.bitmap = None;
                    out
                }),
                _ => None,
            }
        };
        match taken {
            Some(t) => {
                let bitmap = crate::canvas::bitmap_object(vm, &h, t);
                // The ImageBitmap's origin-clean flag is the canvas's.
                if h.canvas.borrow().tainted.contains(&key) {
                    crate::canvas::taint_bitmap(vm, &h, &bitmap);
                }
                Ok(bitmap)
            }
            None => throw(vm, "InvalidStateError", "the OffscreenCanvas has no context or is detached"),
        }
    });
    // convertToBlob(options): a promise of the bitmap encoded as PNG (the only type
    // supported; others fall back to it as "image/png", HTML §4.12.5.3 step 7).
    op(vm, proto, "convertToBlob", 0, |vm, c| {
        let Ok((h, key)) = this_offscreen(vm, &c) else {
            return crate::idl::rejected_this(vm, "OffscreenCanvas");
        };
        let p = vm.new_promise(None);
        let (resolve, reject) = vm.create_resolving_functions(p);
        let st = h.canvas.borrow();
        let detached = st.offscreens.get(index(key)).is_none_or(|o| o.mode == Mode::Detached);
        drop(st);
        let r = if detached {
            throw(vm, "InvalidStateError", "the OffscreenCanvas is detached")
        } else if let Err(e) = crate::canvas::check_clean(vm, &h, key) {
            Err(e)
        } else {
            match output(&h, key) {
                Ok((b, _)) => {
                    // Read the type option (a getter may run) even though PNG is all we write.
                    if let Err(e) = crate::host::dict_get(vm, &c.arg(0), "type") {
                        Err(e)
                    } else {
                        Ok(Value::Object(crate::blob::new_blob(
                            vm,
                            &h,
                            b.encode_png(),
                            "image/png",
                            None,
                            None,
                        )))
                    }
                }
                Err(why) => throw(vm, "IndexSizeError", why),
            }
        };
        match r {
            Ok(v) => vm.call(&resolve, Value::Undefined, vec![v])?,
            Err(e) => vm.call(&reject, Value::Undefined, vec![e])?,
        };
        Ok(Value::Object(p))
    });
    crate::events::setup_named_handlers(vm, proto, &["oncontextlost", "oncontextrestored"]);
}

// ---- ImageBitmapRenderingContext ----

/// A new ImageBitmapRenderingContext for the canvas with key `key` (HTML §4.12.5.2
/// "ImageBitmapRenderingContext creation algorithm").
pub(crate) fn new_renderer(
    vm: &mut Vm,
    h: &Host,
    key: u64,
    canvas: Value,
    options: &Value,
) -> JsResult<ObjRef> {
    let alpha = match crate::host::dict_get(vm, options, "alpha")? {
        Value::Undefined => true,
        v => vm.to_boolean(&v),
    };
    let o = vm.new_host_object(
        Some(h.proto(C::ImageBitmapRenderingContext)),
        C::ImageBitmapRenderingContext as u32,
        key,
        false,
    );
    set_slot(vm, o, X_CANVAS, canvas);
    let mut st = h.canvas.borrow_mut();
    st.renderers.insert(key, Renderer { alpha, bitmap: None });
    st.objects.insert(key, o);
    Ok(o)
}

pub fn setup_renderer(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "canvas",
        |vm, c| {
            this_of(vm, &c.this, C::ImageBitmapRenderingContext)?;
            let Value::Object(o) = c.this else { return Ok(Value::Undefined) };
            Ok(slot(vm, o, X_CANVAS))
        },
        None,
    );
    // transferFromImageBitmap(bitmap): the bitmap's pixels become the output bitmap and the
    // ImageBitmap is detached; null sets the blank bitmap.
    op(vm, proto, "transferFromImageBitmap", 1, |vm, c| {
        let (_, key) = this_of(vm, &c.this, C::ImageBitmapRenderingContext)?;
        let h = host(vm)?;
        let bitmap = match c.arg(0) {
            Value::Null | Value::Undefined => None,
            v => match vm.host_data(&v) {
                Some((class, id)) if class == C::ImageBitmap as u32 => {
                    let taken = h.canvas.borrow_mut().bitmaps.get_mut(id as usize).and_then(Option::take);
                    // The output bitmap's origin-clean flag becomes the ImageBitmap's.
                    let mut st = h.canvas.borrow_mut();
                    if st.tainted_bitmaps.contains(&id) {
                        st.tainted.insert(key);
                    } else {
                        st.tainted.remove(&key);
                    }
                    drop(st);
                    match taken {
                        Some(t) => Some(t),
                        None => return throw(vm, "InvalidStateError", "the ImageBitmap is detached"),
                    }
                }
                _ => return vm.type_error("the argument is not an ImageBitmap"),
            },
        };
        let mut st = h.canvas.borrow_mut();
        // A blank output bitmap is origin-clean.
        if bitmap.is_none() {
            st.tainted.remove(&key);
        }
        if let Some(r) = st.renderers.get_mut(&key) {
            r.bitmap = bitmap;
        }
        st.generation += 1;
        h.dirty.set(true);
        Ok(Value::Undefined)
    });
}

// ---- placeholders ----

/// HTML §8.1.7.3 "update the rendering": each OffscreenCanvas with a placeholder in this
/// agent pushes its bitmap to it.
pub fn push_frames(h: &Host) {
    let mut st = h.canvas.borrow_mut();
    let pushes: Vec<(NodeRef, u64)> = st
        .offscreens
        .iter()
        .enumerate()
        .filter(|(_, o)| o.mode != Mode::Detached)
        .filter_map(|(i, o)| o.placeholder.map(|n| (n, OFFSCREEN | i as u64)))
        .collect();
    if pushes.is_empty() {
        return;
    }
    drop(st);
    let frames: Vec<(NodeRef, Option<Tagged>, u32, u32)> = pushes
        .into_iter()
        .map(|(n, key)| {
            let st = h.canvas.borrow();
            let o = &st.offscreens[index(key)];
            let (w, ht) = (side(o.width), side(o.height));
            drop(st);
            (n, output(h, key).ok(), w, ht)
        })
        .collect();
    st = h.canvas.borrow_mut();
    let mut changed = false;
    for (n, frame, w, ht) in frames {
        if let Some(p) = st.placeholders.get_mut(&n.pack()) {
            p.width = w;
            p.height = ht;
            p.frame = frame;
            changed = true;
        }
    }
    if changed {
        st.generation += 1;
    }
}

// ---- transfer (HTML §4.12.5.3: OffscreenCanvas is [Transferable]) ----

/// An OffscreenCanvas in transit: its size.
struct Transferred {
    width: u64,
    height: u64,
}

/// Whether `o` is a transferable OffscreenCanvas: not detached (DataCloneError), though one
/// with a context fails in the transfer steps (None: not an OffscreenCanvas).
pub(crate) fn transferable(vm: &Vm, o: ObjRef) -> Option<bool> {
    let (class, key) = vm.host_data(&Value::Object(o))?;
    if class != C::OffscreenCanvas as u32 {
        return None;
    }
    let h = vm.host::<Host>()?;
    Some(mode(&h, key) != Mode::Detached)
}

/// The transfer steps: a canvas with a context can't move; this one is detached.
pub(crate) fn transfer(vm: &mut Vm, o: ObjRef) -> Option<JsResult<Box<dyn std::any::Any + Send>>> {
    let (class, key) = vm.host_data(&Value::Object(o))?;
    if class != C::OffscreenCanvas as u32 {
        return None;
    }
    let h = match host(vm) {
        Ok(h) => h,
        Err(e) => return Some(Err(e)),
    };
    let mut st = h.canvas.borrow_mut();
    let Some(oc) = st.offscreens.get_mut(index(key)).filter(|o| o.mode == Mode::None) else {
        drop(st);
        return Some(throw(vm, "InvalidStateError", "the OffscreenCanvas has a context or is detached"));
    };
    oc.mode = Mode::Detached;
    oc.placeholder = None;
    let t = Transferred { width: oc.width, height: oc.height };
    Some(Ok(Box::new(t)))
}

/// The transfer-receiving steps (Err(b): not a transferred OffscreenCanvas).
pub(crate) fn receive(
    vm: &mut Vm,
    b: Box<dyn std::any::Any + Send>,
) -> Result<R, Box<dyn std::any::Any + Send>> {
    let t = b.downcast::<Transferred>()?;
    Ok(host(vm).map(|h| Value::Object(new_offscreen(vm, &h, t.width, t.height, None))))
}
