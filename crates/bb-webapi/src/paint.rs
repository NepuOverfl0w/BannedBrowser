//! Paint Timing (w3c.github.io/paint-timing): a window's `first-paint` and
//! `first-contentful-paint` entries (PerformancePaintTiming), marked in the rendering update
//! (§4.2 "mark paint timing").
//!
//! Without a layout of its own, bb-webapi decides what got painted from the document and the
//! embedder's computed styles: an element is rendered when it and its ancestors aren't
//! `display: none`, it's `visibility: visible`, and no ancestor has `opacity: 0`. First paint
//! is the first rendered background or content; first contentful paint the first rendered
//! text, available image, SVG, canvas with a context, background image or text input value.
//! Positions (an element moved out of the viewport, transforms) aren't known here.

use std::collections::HashMap;

use bb_dom::{Document, Namespace, NodeData, NodeId};
use bb_js::Vm;

use crate::host::{Host, NodeRef};

/// Elements whose backgrounds are looked at, at most (each costs a computed style).
const BACKGROUND_LIMIT: usize = 400;

/// What the last look found, so an unchanged document isn't looked at again.
#[derive(Default)]
pub struct PaintState {
    pub first_paint: bool,
    pub first_contentful_paint: bool,
    /// The document generation, a hash of its elements' class and style attributes and
    /// text controls' values (which change without a new generation), and the image and
    /// canvas counts of the last look.
    seen: Option<(u64, u64, usize, usize, usize)>,
}

/// Computed styles asked for in one look, by element.
struct Styles<'a> {
    h: &'a Host,
    doc: &'a Document,
    cache: HashMap<NodeId, Vec<(String, String)>>,
    rendered: HashMap<NodeId, bool>,
}

impl Styles<'_> {
    fn get(&mut self, n: NodeId, name: &str) -> Option<String> {
        let (h, doc) = (self.h, self.doc);
        let style = self.cache.entry(n).or_insert_with(|| h.embedder.computed_style(doc, n));
        style.iter().find(|(k, _)| k == name).map(|(_, v)| v.trim().to_ascii_lowercase())
    }

    /// Element `n` and its ancestors take part in rendering (not `display: none`, no
    /// `opacity: 0`).
    fn displayed(&mut self, n: NodeId) -> bool {
        if let Some(&r) = self.rendered.get(&n) {
            return r;
        }
        let own = self.get(n, "display").as_deref() != Some("none")
            && self.get(n, "opacity").is_none_or(|o| o.parse::<f64>().map_or(true, |v| v > 0.0));
        let r = own
            && match self.doc.parent(n) {
                Some(p) if self.doc.element(p).is_some() => self.displayed(p),
                _ => true,
            };
        self.rendered.insert(n, r);
        r
    }

    /// Element `n` paints (displayed and visible).
    fn paints(&mut self, n: NodeId) -> bool {
        self.displayed(n) && !matches!(self.get(n, "visibility").as_deref(), Some("hidden" | "collapse"))
    }
}

/// What a document has painted: (anything, contentful content).
fn look(h: &Host, doc: &Document) -> (bool, bool) {
    let mut styles = Styles { h, doc, cache: HashMap::new(), rendered: HashMap::new() };
    let mut contentful_candidates: Vec<NodeId> = Vec::new();
    let mut elements: Vec<NodeId> = Vec::new();
    for n in doc.descendants(Document::ROOT) {
        match &doc.node(n).data {
            NodeData::Text(t) if t.chars().any(|c| !c.is_ascii_whitespace()) => {
                if let Some(p) = doc.parent(n).filter(|&p| doc.element(p).is_some()) {
                    contentful_candidates.push(p);
                }
            }
            NodeData::Element(e) => {
                let key = NodeRef { doc: h.main(), id: n }.pack();
                let contentful = match (e.ns, e.name.as_str()) {
                    (Namespace::Html, "img") => crate::image::available(h, NodeRef { doc: h.main(), id: n }),
                    (Namespace::Html, "canvas") => h.canvas.borrow().contexts.contains_key(&key),
                    // A text control's value is text it paints.
                    (Namespace::Html, "input") => {
                        matches!(
                            e.attr("type").map(str::to_ascii_lowercase).as_deref(),
                            None | Some("text" | "search" | "url" | "tel" | "email" | "password")
                        ) && doc.control_value(n).chars().any(|c| !c.is_ascii_whitespace())
                    }
                    (Namespace::Html, "textarea") => {
                        doc.control_value(n).chars().any(|c| !c.is_ascii_whitespace())
                    }
                    (Namespace::Html, "video") => e.attr("poster").is_some_and(|p| !p.trim().is_empty()),
                    (Namespace::Svg, "svg") => doc.children(n).any(|c| doc.element(c).is_some()),
                    _ => false,
                };
                if contentful {
                    contentful_candidates.push(n);
                }
                elements.push(n);
            }
            _ => {}
        }
    }
    if contentful_candidates.into_iter().any(|n| styles.paints(n)) {
        return (true, true);
    }
    // Backgrounds: an image is contentful, a colour only paints.
    let mut painted = false;
    for n in elements.into_iter().take(BACKGROUND_LIMIT) {
        // An image (a url(); a gradient isn't contentful, Paint Timing §2 "contentful image").
        let image = styles.get(n, "background-image").is_some_and(|v| v.contains("url("));
        let color = styles.get(n, "background-color").is_some_and(|v| !transparent(&v));
        if (image || color) && styles.paints(n) {
            if image {
                return (true, true);
            }
            painted = true;
        }
    }
    (painted, false)
}

/// A hash of the elements' `class` and `style` attributes.
fn styling_hash(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for n in doc.descendants(Document::ROOT) {
        if let Some(e) = doc.element(n) {
            e.attr("class").hash(&mut hasher);
            e.attr("style").hash(&mut hasher);
            if e.is_html("input") || e.is_html("textarea") {
                doc.control_value(n).hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// A computed colour with zero alpha (`transparent`, or an `rgba()`/`rgb()` whose alpha
/// component is 0).
fn transparent(color: &str) -> bool {
    let c = color.trim();
    if c.is_empty() || c == "transparent" {
        return true;
    }
    let Some(args) = c.split_once('(').and_then(|(_, rest)| rest.strip_suffix(')')) else { return false };
    let alpha = match args.split_once('/') {
        Some((_, a)) => Some(a),
        None => {
            let parts: Vec<&str> = args.split(',').collect();
            (parts.len() == 4).then(|| parts[3])
        }
    };
    alpha.is_some_and(|a| {
        let a = a.trim();
        a.strip_suffix('%').unwrap_or(a).trim().parse::<f64>().is_ok_and(|v| v == 0.0)
    })
}

/// Paint Timing §4.2 "mark paint timing" for window `h`'s document, in the rendering update;
/// returns whether it reported a paint (its observers have a task queued).
pub fn mark_paint_timing(vm: &mut Vm, h: &Host) -> bool {
    {
        let f = h.frames.borrow();
        if !f.window_scope || f.destroyed {
            return false;
        }
    }
    let state = {
        let p = h.perf.borrow();
        (p.paint.first_paint, p.paint.first_contentful_paint, p.paint.seen)
    };
    if state.1 {
        return false;
    }
    let (painted, contentful) = {
        let Ok(docs) = h.docs.try_borrow() else { return false };
        let Some(doc) = docs.get(h.main() as usize) else { return false };
        let images = h.images.borrow().completed();
        let canvases = h.canvas.borrow().contexts.len();
        let stamp = (doc.generation, styling_hash(doc), doc.len(), images, canvases);
        if state.2 == Some(stamp) {
            return false;
        }
        h.perf.borrow_mut().paint.seen = Some(stamp);
        look(h, doc)
    };
    let now = crate::perf::coarsen(h.now());
    let mut reported = false;
    if painted && !state.0 {
        h.perf.borrow_mut().paint.first_paint = true;
        crate::perf::paint_entry(vm, h, "first-paint", now);
        reported = true;
    }
    if contentful {
        h.perf.borrow_mut().paint.first_contentful_paint = true;
        crate::perf::paint_entry(vm, h, "first-contentful-paint", now);
        reported = true;
    }
    reported
}

#[cfg(test)]
mod tests {
    use super::transparent;

    #[test]
    fn transparent_colours() {
        for c in ["transparent", "rgba(0, 0, 0, 0)", "rgb(10 20 30 / 0)", "rgba(1, 2, 3, 0%)", ""] {
            assert!(transparent(c), "{c}");
        }
        for c in ["rgb(170, 0, 0)", "rgba(0, 0, 0, 0.5)", "rgb(0 0 0 / 50%)", "red"] {
            assert!(!transparent(c), "{c}");
        }
    }
}
