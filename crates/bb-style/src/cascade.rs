//! CSS Cascade 5: collecting, ordering and applying declarations.

use crate::animate::{self, Stage};
use crate::computed::{ComputedStyle, Display, Float, Position};
use crate::layers::{Layers, ATTACHED, UNLAYERED};
use crate::properties::{self, contains_var, substitute_vars, Ctx};
use crate::rollback::{apply_all, close, may_go_back, Back, Cascade, Search, Sets};
use bb_css::parser::Keyframes;
use bb_css::selectors::{
    host_part, matches, Combinator, Element, HostPart, Pointed, PseudoClass, PseudoElement, Selector, Simple,
};
use bb_css::{Declaration, MediaContext, MediaQueryList, Rule, Stylesheet};
use bb_dom::{Document, Namespace, NodeData, NodeFlags, NodeId, QuirksMode};
use rustc_hash::FxHashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Origin {
    UserAgent,
    User,
    Author,
}

/// A stylesheet with its origin and the media it applies to.
#[derive(Clone)]
pub struct Sheet {
    pub origin: Origin,
    pub stylesheet: Rc<Stylesheet>,
    /// `<link media>` / `@import` media.
    pub media: MediaQueryList,
    /// The shadow root whose tree the sheet is in (CSS Scoping §3: it styles that tree
    /// only); None for the document's sheets and the UA's.
    pub scope: Option<NodeId>,
    /// What each `@import` rule of the sheet stands for, in order: None where it imports nothing.
    pub imports: Vec<Option<Imported>>,
}

/// An imported stylesheet, with what it imports itself.
#[derive(Clone)]
pub struct Imported {
    pub stylesheet: Rc<Stylesheet>,
    pub imports: Vec<Option<Imported>>,
}

struct IndexedRule {
    selector: Selector,
    /// The ids and classes that its selector needs above the element.
    above: NameSet,
    decls: Rc<Vec<Declaration>>,
    origin: Origin,
    order: u32,
    scope: Option<NodeId>,
    /// The place of its cascade layer in the order of those.
    layer: u32,
    /// Some of its declarations may have a keyword that rolls back the cascade.
    goes_back: bool,
    /// It is in `@starting-style`.
    starting: bool,
}

/// A set of ids and classes that can seem to have more than it does (a Bloom filter): most rules
/// that need something above an element are ruled out by it without a walk up the tree.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct NameSet([u64; 4]);

impl NameSet {
    fn add(&mut self, kind: u8, name: &str) {
        let mut h = rustc_hash::FxHasher::default();
        (kind, name).hash(&mut h);
        let h = h.finish();
        for bits in [h >> 56, h >> 48 & 0xff] {
            self.0[bits as usize >> 6] |= 1 << (bits & 63);
        }
    }

    fn has_all(&self, of: &NameSet) -> bool {
        self.0.iter().zip(of.0).all(|(a, b)| a & b == b)
    }

    /// What `sel` needs above its subject.
    fn needed_by(sel: &Selector) -> NameSet {
        let mut set = NameSet::default();
        set.need(sel, false, &mut 256);
        set
    }

    /// Add what `sel` needs above the elements that it matches, and with `itself` of them too, from no
    /// more than `most` selectors in it.
    fn need(&mut self, sel: &Selector, itself: bool, most: &mut usize) {
        // Whether the next compound is about something above the subject (or it, with `itself`).
        let mut counts = itself;
        for (i, compound) in sel.compounds.iter().enumerate() {
            if i > 0 {
                counts = match sel.combinators[i - 1] {
                    Combinator::Child | Combinator::Descendant => true,
                    Combinator::NextSibling | Combinator::SubsequentSibling => false,
                    // (What follows is above the slot, in another tree.)
                    Combinator::Slotted => return,
                };
            }
            for simple in compound {
                match simple {
                    Simple::Id(id) if counts => self.add(0, id),
                    Simple::Class(class) if counts => self.add(1, class),
                    // What is above a sibling is above the subject too.
                    Simple::Nesting(Some(p)) => self.need_one_of(p.selectors(), counts, most),
                    Simple::Pseudo(PseudoClass::Is(l) | PseudoClass::Where(l)) => {
                        self.need_one_of(l, counts, most)
                    }
                    _ => {}
                }
            }
        }
    }

    /// Add what all of `list` need: one of them matches.
    fn need_one_of(&mut self, list: &[Selector], itself: bool, most: &mut usize) {
        let mut all = None;
        for sel in list {
            if *most == 0 {
                return;
            }
            *most -= 1;
            let mut one = NameSet::default();
            one.need(sel, itself, most);
            let of = all.get_or_insert(one).0;
            all = Some(NameSet(std::array::from_fn(|i| of[i] & one.0[i])));
        }
        if let Some(all) = all {
            self.0.iter_mut().zip(all.0).for_each(|(a, b)| *a |= b);
        }
    }

    /// The ids and classes above `node` in its tree. (In quirks mode, where they match in any
    /// case, everything.)
    fn above(doc: &Document, node: NodeId) -> NameSet {
        if doc.quirks_mode == QuirksMode::Quirks {
            return NameSet([u64::MAX; 4]);
        }
        let mut set = NameSet::default();
        let mut at = doc.parent(node);
        while let Some(n) = at {
            if let bb_dom::NodeData::Element(e) = &doc.node(n).data {
                if let Some(id) = e.id() {
                    set.add(0, id);
                }
                e.classes().for_each(|c| set.add(1, c));
            }
            at = doc.parent(n);
        }
        set
    }
}

/// What matching rules keeps from one element to the next.
#[derive(Default)]
struct Scratch {
    candidates: Vec<usize>,
    /// The ids and classes above the children of a node.
    above: Option<(NodeId, NameSet)>,
}

/// An `@font-face` rule, whose descriptors `bb_css::font_face` reads.
#[derive(Debug, Clone, PartialEq)]
pub struct FontFaceRule {
    pub declarations: Rc<Vec<Declaration>>,
    /// It is in a sheet that scripts may not look into (`Stylesheet::hidden`).
    pub hidden: bool,
}

/// A stylesheet set prepared for matching.
pub struct Stylist {
    rules: Vec<IndexedRule>,
    by_id: FxHashMap<String, Vec<usize>>,
    by_class: FxHashMap<String, Vec<usize>>,
    by_tag: FxHashMap<String, Vec<usize>>,
    other: Vec<usize>,
    /// The document's `@font-face` rules. (Those in shadow trees aren't: CSS Scoping §3.4 has them
    /// for their trees only.)
    pub font_faces: Vec<FontFaceRule>,
    pub media: MediaContext,
    /// Pseudo-elements that at least one rule targets.
    pseudo_rules: Vec<PseudoElement>,
    /// Whether any rule is a `:host` or `::slotted()` rule.
    shadow_rules: bool,
    host_rules: Vec<usize>,
    slotted_rules: Vec<usize>,
    /// The `@keyframes` rules, with the trees they are in.
    keyframes: Vec<(Option<NodeId>, Rc<Keyframes>)>,
    /// What the rules with `:hover` and `:active` ask of the elements those are about.
    pointed: Vec<Pointed>,
}

/// A style rule that applies.
struct FlatRule {
    declarations: Rc<Vec<Declaration>>,
    selectors: Vec<Selector>,
    /// It is in `@starting-style`.
    starting: bool,
    /// Its layer, by its number in `Layers`.
    layer: u32,
}

/// The rules of a sheet that apply, with those of the sheets that it imports.
struct Flat<'a> {
    media: &'a MediaContext,
    /// The layers of its origin and tree.
    layers: &'a mut Layers,
    styles: Vec<FlatRule>,
    /// With their layers.
    faces: Vec<(u32, FontFaceRule)>,
    keyframes: Vec<(u32, Rc<Keyframes>)>,
}

/// Where rules are.
#[derive(Clone, Copy)]
struct Within<'a> {
    /// The selectors of the style rule around them, if any.
    selectors: &'a [Selector],
    starting: bool,
    layer: u32,
    /// `Stylesheet::hidden` of their sheet.
    hidden: bool,
}

impl Flat<'_> {
    fn style(&mut self, declarations: &[Declaration], selectors: &[Selector], at: Within) {
        // (A rule may only be there for those in it.)
        if !declarations.is_empty() {
            self.styles.push(FlatRule {
                declarations: Rc::new(declarations.to_vec()),
                selectors: selectors.to_vec(),
                starting: at.starting,
                layer: at.layer,
            });
        }
    }

    /// Add those of `rules` that apply. `imports` has what the `@import` rules in them import.
    fn add(&mut self, rules: &[Rule], imports: &[Option<Imported>], at: Within) {
        let mut imports = imports.iter();
        for r in rules {
            match r {
                // CSS Nesting §3.4: what is in a rule comes after it.
                Rule::Style(sr) => {
                    self.style(&sr.declarations, &sr.selectors, at);
                    self.add(&sr.rules, &[], Within { selectors: &sr.selectors, ..at });
                }
                Rule::Declarations(d) => self.style(d, at.selectors, at),
                Rule::Keyframes(k) => self.keyframes.push((at.layer, k.clone())),
                Rule::StartingStyle(rules) => self.add(rules, &[], Within { starting: true, ..at }),
                // CSS Cascade 5 §6.4.3: layers in what doesn't apply don't count.
                Rule::Media { query, rules } => {
                    if query.evaluate(self.media) {
                        self.add(rules, &[], at);
                    }
                }
                Rule::Supports { supported, rules } => {
                    if *supported {
                        self.add(rules, &[], at);
                    }
                }
                Rule::Layer { name, rules } => {
                    let layer = self.layers.declare(at.layer, name);
                    self.add(rules, &[], Within { layer, ..at });
                }
                Rule::Layers(names) => names.iter().for_each(|n| {
                    self.layers.declare(at.layer, n);
                }),
                Rule::FontFace(decls) => {
                    let declarations = Rc::new(decls.clone());
                    self.faces.push((at.layer, FontFaceRule { declarations, hidden: at.hidden }));
                }
                // §2: as if the rules were in its place. The layer is there even if they aren't.
                Rule::Import { media, layer, supported, .. } => {
                    let import = imports.next();
                    if !supported || !media.evaluate(self.media) {
                        continue;
                    }
                    let layer = layer.as_ref().map_or(at.layer, |name| self.layers.declare(at.layer, name));
                    if let Some(Some(i)) = import {
                        let hidden = i.stylesheet.hidden;
                        self.add(&i.stylesheet.rules, &i.imports, Within { layer, hidden, ..at });
                    }
                }
            }
        }
    }
}

/// What rules are looked up by.
#[derive(Clone, Copy, PartialEq)]
enum Bucket {
    Id,
    Class,
    Tag,
}

/// The keys to look a selector up by, from its rightmost compound: an element that it matches has one of
/// them. None if there are no such, or too many.
fn bucket_keys(sel: &Selector) -> Option<Vec<(Bucket, String)>> {
    const MOST: usize = 64;
    let subject = &sel.compounds[0];
    let id = |s: &Simple| if let Simple::Id(id) = s { Some((Bucket::Id, id.clone())) } else { None };
    let class = |s: &Simple| if let Simple::Class(c) = s { Some((Bucket::Class, c.clone())) } else { None };
    let tag = |s: &Simple| if let Simple::Type(t) = s { Some((Bucket::Tag, t.clone())) } else { None };
    let own = subject.iter().find_map(id).or_else(|| subject.iter().find_map(class));
    if let Some(key) = own.or_else(|| subject.iter().find_map(tag)) {
        return Some(vec![key]);
    }
    // One in the first list that it has to match one of.
    let list = subject.iter().find_map(|s| match s {
        Simple::Nesting(Some(p)) => Some(p.selectors()),
        Simple::Pseudo(PseudoClass::Is(l) | PseudoClass::Where(l)) => Some(&l[..]),
        _ => None,
    })?;
    let mut all = Vec::new();
    for sel in list {
        all.append(&mut bucket_keys(sel)?);
        if all.len() > MOST {
            return None;
        }
    }
    Some(all)
}

impl Stylist {
    pub fn new(sheets: &[Sheet], media: MediaContext) -> Stylist {
        let mut st = Stylist {
            rules: Vec::new(),
            by_id: FxHashMap::default(),
            by_class: FxHashMap::default(),
            by_tag: FxHashMap::default(),
            other: Vec::new(),
            font_faces: Vec::new(),
            media,
            pseudo_rules: Vec::new(),
            shadow_rules: false,
            host_rules: Vec::new(),
            slotted_rules: Vec::new(),
            keyframes: Vec::new(),
            pointed: Vec::new(),
        };
        let mut order = 1u32;
        // CSS Cascade 5 §6.4.3: layers are of an origin and a tree.
        let mut layers: FxHashMap<(Origin, Option<NodeId>), Layers> = FxHashMap::default();
        let mut faces = Vec::new();
        let mut keyframes = Vec::new();
        for sheet in sheets {
            if !sheet.media.evaluate(&media) {
                continue;
            }
            let mut flat = Flat {
                media: &media,
                layers: layers.entry((sheet.origin, sheet.scope)).or_default(),
                styles: Vec::new(),
                faces: Vec::new(),
                keyframes: Vec::new(),
            };
            let hidden = sheet.stylesheet.hidden;
            let at = Within { selectors: &[], starting: false, layer: 0, hidden };
            flat.add(&sheet.stylesheet.rules, &sheet.imports, at);
            if sheet.scope.is_none() {
                faces.extend(flat.faces.into_iter().map(|(layer, f)| (sheet.origin, layer, f)));
            }
            keyframes
                .extend(flat.keyframes.into_iter().map(|(layer, k)| (sheet.origin, layer, sheet.scope, k)));
            for FlatRule { declarations: decls, selectors, starting, layer } in flat.styles {
                let goes_back = decls.iter().any(|d| may_go_back(&d.value));
                for sel in selectors {
                    let idx = st.rules.len();
                    if let Some(pe) = sel.pseudo_element {
                        if !st.pseudo_rules.contains(&pe) {
                            st.pseudo_rules.push(pe);
                        }
                    }
                    sel.pointed(&mut st.pointed);
                    let keys = bucket_keys(&sel);
                    let host = host_part(&sel.compounds[0]);
                    let slotted = sel.is_slotted();
                    if host != HostPart::None || slotted {
                        st.shadow_rules = true;
                    }
                    if host != HostPart::None {
                        st.host_rules.push(idx);
                    }
                    if slotted {
                        st.slotted_rules.push(idx);
                    }
                    st.rules.push(IndexedRule {
                        above: NameSet::needed_by(&sel),
                        selector: sel,
                        decls: decls.clone(),
                        origin: sheet.origin,
                        order,
                        scope: sheet.scope,
                        layer,
                        goes_back,
                        starting,
                    });
                    if host == HostPart::Only || slotted {
                        continue;
                    }
                    let Some(keys) = keys else {
                        st.other.push(idx);
                        continue;
                    };
                    for (kind, key) in keys {
                        let map = match kind {
                            Bucket::Id => &mut st.by_id,
                            Bucket::Class => &mut st.by_class,
                            Bucket::Tag => &mut st.by_tag,
                        };
                        // Case-insensitive buckets would be needed for quirks mode classes;
                        // we store as-is and also check `other` there (see candidates()).
                        let of = map.entry(key).or_default();
                        if of.last() != Some(&idx) {
                            of.push(idx);
                        }
                    }
                }
                order += 1;
            }
        }
        // Now that all layers are known, their order is.
        let orders: FxHashMap<_, Vec<u32>> = layers.iter().map(|(of, l)| (*of, l.order())).collect();
        let place = |origin, scope, layer: u32| orders[&(origin, scope)][layer as usize];
        for r in &mut st.rules {
            r.layer = place(r.origin, r.scope, r.layer);
        }
        // Of `@font-face` and `@keyframes` rules that are for the same, too, the last layer's counts.
        faces.sort_by_key(|(origin, layer, _)| (*origin, place(*origin, None, *layer)));
        st.font_faces = faces.into_iter().map(|f| f.2).collect();
        keyframes.sort_by_key(|(origin, layer, scope, _)| (*origin, place(*origin, *scope, *layer)));
        st.keyframes = keyframes.into_iter().map(|(_, _, scope, k)| (scope, k)).collect();
        st
    }

    /// Whether styles can depend on `n` matching `:active` (or else `:hover`).
    pub fn minds_pointer(&self, doc: &Document, n: NodeId, active: bool) -> bool {
        let el = DomElement::new(doc, n);
        self.pointed
            .iter()
            .any(|p| p.active == active && (!p.host || doc.shadow_root(n).is_some()) && p.matches(el))
    }

    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// The `@keyframes` rule that `name` means in a rule of tree `scope`: the last one there, or
    /// else in the trees around it (CSS Scoping §3.5).
    pub fn keyframes(&self, doc: &Document, mut scope: Option<NodeId>, name: &str) -> Option<&Rc<Keyframes>> {
        loop {
            let found = self.keyframes.iter().rev().find(|(s, k)| *s == scope && k.name == name);
            if let Some((_, k)) = found {
                return Some(k);
            }
            scope = doc.shadow_host(scope?).and_then(|h| doc.containing_shadow_root(h));
        }
    }

    /// The rules that can match `el`, which has `above` above it.
    fn candidates(&self, el: &DomElement, above: &NameSet, out: &mut Vec<usize>) {
        out.clear();
        let mut add =
            |rules: &[usize]| out.extend(rules.iter().filter(|&&i| above.has_all(&self.rules[i].above)));
        let e = el.data();
        if let Some(id) = e.id() {
            if let Some(v) = self.by_id.get(id) {
                add(v);
            }
        }
        for c in e.classes() {
            if let Some(v) = self.by_class.get(c) {
                add(v);
            }
        }
        if let Some(v) = self.by_tag.get(e.name.as_str()) {
            add(v);
        }
        add(&self.other);
        if el.doc.quirks_mode == QuirksMode::Quirks {
            // Class/id selectors match case-insensitively in quirks mode: scan all buckets.
            for (k, v) in self.by_class.iter() {
                if e.classes().any(|c| c.eq_ignore_ascii_case(k) && c != k) {
                    add(v);
                }
            }
            if let Some(id) = e.id() {
                for (k, v) in self.by_id.iter() {
                    if id.eq_ignore_ascii_case(k) && id != k {
                        add(v);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }
}

/// Selector-matching view of a DOM element, in the context of the rules of tree `scope`
/// (None: the document's).
#[derive(Clone, Copy)]
pub struct DomElement<'a> {
    pub doc: &'a Document,
    pub id: NodeId,
    pub scope: Option<NodeId>,
    /// A shadow host as its own shadow tree's rules see it (CSS Scoping §3.1).
    pub featureless: bool,
    /// What `:scope` matches (Selectors 4 §8.4 "scoping root"), if not the root of the document.
    pub root: Option<NodeId>,
}

impl<'a> DomElement<'a> {
    fn data(&self) -> &'a bb_dom::ElementData {
        match &self.doc.node(self.id).data {
            NodeData::Element(e) => e,
            _ => unreachable!("DomElement wraps elements only"),
        }
    }

    /// A plain element of the document tree.
    pub fn new(doc: &'a Document, id: NodeId) -> Self {
        DomElement { doc, id, scope: None, featureless: false, root: None }
    }

    /// An element that a script matches a selector against at `root` (DOM §4.2.6 "scope-match a
    /// selectors string").
    pub fn scoped(doc: &'a Document, id: NodeId, root: NodeId) -> Self {
        let root = Some(root).filter(|&r| doc.node(r).is_element());
        DomElement { root, ..DomElement::new(doc, id) }
    }

    fn wrap(&self, id: Option<NodeId>) -> Option<Self> {
        id.map(|id| DomElement { id, featureless: false, ..*self })
    }

    fn is_link(&self) -> bool {
        let e = self.data();
        // HTML §16.3.3 :any-link: a and area elements with an href attribute.
        e.ns == Namespace::Html && matches!(e.name.as_str(), "a" | "area") && e.has_attr("href")
    }
}

impl<'a> Element for DomElement<'a> {
    fn parent_element(&self) -> Option<Self> {
        if self.featureless {
            return None;
        }
        let p = self.doc.parent(self.id)?;
        if self.doc.node(p).is_element() {
            self.wrap(Some(p))
        } else if self.scope == Some(p) {
            // The top of the shadow tree: its host, featureless (CSS Scoping §3.1).
            let host = self.doc.shadow_host(p)?;
            Some(DomElement { id: host, featureless: true, ..*self })
        } else {
            None
        }
    }
    fn is_featureless(&self) -> bool {
        self.featureless
    }
    fn as_featured(&self) -> Self {
        DomElement { featureless: false, ..*self }
    }
    fn shadow_including_parent(&self) -> Option<Self> {
        let mut p = self.doc.parent_or_host(self.id)?;
        while !self.doc.node(p).is_element() {
            p = self.doc.parent_or_host(p)?;
        }
        Some(DomElement { id: p, scope: None, featureless: false, ..*self })
    }
    fn assigned_slot(&self) -> Option<Self> {
        // The slot in the scope's tree this element is (after flattening) assigned to.
        let scope = self.scope?;
        let mut s = self.doc.find_slot(self.id, false)?;
        loop {
            if self.doc.tree_root(s) == scope {
                return Some(DomElement { id: s, featureless: false, ..*self });
            }
            s = self.doc.find_slot(s, false)?;
        }
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        let mut c = self.doc.prev_sibling(self.id);
        while let Some(n) = c {
            if self.doc.node(n).is_element() {
                return self.wrap(Some(n));
            }
            c = self.doc.prev_sibling(n);
        }
        None
    }
    fn next_sibling_element(&self) -> Option<Self> {
        let mut c = self.doc.next_sibling(self.id);
        while let Some(n) = c {
            if self.doc.node(n).is_element() {
                return self.wrap(Some(n));
            }
            c = self.doc.next_sibling(n);
        }
        None
    }
    fn first_child_element(&self) -> Option<Self> {
        self.wrap(self.doc.element_children(self.id).next())
    }
    fn local_name(&self) -> &str {
        &self.data().name
    }
    fn is_html(&self) -> bool {
        self.data().ns == Namespace::Html
    }
    fn in_html_document(&self) -> bool {
        self.doc.is_html
    }
    fn in_no_namespace(&self) -> bool {
        self.data().ns == Namespace::None
    }
    fn namespace_url(&self) -> &str {
        self.data().ns.url()
    }
    fn id(&self) -> Option<&str> {
        self.data().id()
    }
    fn has_class(&self, name: &str) -> bool {
        self.data().has_class(name)
    }
    fn attr(&self, name: &str) -> Option<&str> {
        self.data().attr(name)
    }
    fn is_root(&self) -> bool {
        self.doc.parent(self.id) == Some(Document::ROOT)
    }
    fn is_empty(&self) -> bool {
        self.doc.children(self.id).all(|c| match &self.doc.node(c).data {
            NodeData::Element(_) => false,
            NodeData::Text(t) => t.is_empty(),
            _ => true,
        })
    }
    fn quirks(&self) -> bool {
        self.doc.quirks_mode == QuirksMode::Quirks
    }
    fn same(&self, other: &Self) -> bool {
        self.id == other.id && self.featureless == other.featureless
    }
    fn match_state(&self, pc: &PseudoClass) -> bool {
        let flags = self.doc.node(self.id).flags;
        let e = self.data();
        let form_control = (e.ns == Namespace::Html
            && matches!(
                e.name.as_str(),
                "input" | "button" | "select" | "textarea" | "option" | "optgroup" | "fieldset"
            ))
            || self.doc.is_form_associated_custom(self.id);
        match pc {
            PseudoClass::Link => self.is_link() && !flags.contains(NodeFlags::VISITED),
            PseudoClass::Visited => self.is_link() && flags.contains(NodeFlags::VISITED),
            PseudoClass::AnyLink => self.is_link(),
            PseudoClass::Hover => self.doc.is_hovered(self.id),
            PseudoClass::Active => self.doc.is_active(self.id),
            PseudoClass::Focus => flags.contains(NodeFlags::FOCUS),
            PseudoClass::FocusVisible => flags.contains(NodeFlags::FOCUS_VISIBLE),
            PseudoClass::Fullscreen => flags.contains(NodeFlags::FULLSCREEN),
            PseudoClass::Modal => flags.intersects(NodeFlags::MODAL | NodeFlags::FULLSCREEN),
            PseudoClass::PopoverOpen => flags.contains(NodeFlags::POPOVER_OPEN) && e.has_attr("popover"),
            // HTML §3.2.6.4 the element's directionality.
            // HTML §4.3.11.1 the element's computed heading level.
            PseudoClass::Heading(levels) => {
                self.doc.heading_level(self.id).is_some_and(|l| levels.is_empty() || levels.contains(&l))
            }
            PseudoClass::Dir(d) => d.is_some_and(|rtl| self.doc.is_rtl(self.id) == rtl),
            // The focused element is a shadow-including descendant (Selectors 4 §11.5).
            PseudoClass::FocusWithin => self
                .doc
                .focused()
                .is_some_and(|f| self.doc.is_shadow_including_inclusive_ancestor(self.id, f)),
            PseudoClass::Checked => {
                (e.is_html("input") && e.has_attr("checked"))
                    || (e.is_html("option") && e.has_attr("selected"))
            }
            // §4.16.3: "actually disabled" (a disabled fieldset's descendants too).
            PseudoClass::Disabled => form_control && self.doc.is_disabled(self.id),
            PseudoClass::Enabled => form_control && !self.doc.is_disabled(self.id),
            PseudoClass::Required => form_control && e.has_attr("required"),
            PseudoClass::Optional => form_control && !e.has_attr("required"),
            PseudoClass::ReadOnly => !self.doc.is_read_write(self.id),
            PseudoClass::ReadWrite => self.doc.is_read_write(self.id),
            PseudoClass::PlaceholderShown => {
                (e.is_html("input") || e.is_html("textarea"))
                    && e.has_attr("placeholder")
                    && e.attr("value").is_none_or(|v| v.is_empty())
            }
            PseudoClass::Defined => self.doc.is_defined(self.id),
            PseudoClass::State(s) => self.doc.has_custom_state(self.id, s),
            // HTML §4.16.3: candidates by their validity; a form or fieldset by its controls'.
            PseudoClass::Valid | PseudoClass::Invalid => {
                let d = self.doc;
                let invalid = |x: bb_dom::NodeId| d.is_validation_candidate(x) && !d.is_valid_control(x);
                let state = if e.is_html("form") {
                    Some(d.form_controls(self.id).into_iter().any(invalid))
                } else if e.is_html("fieldset") {
                    Some(d.descendants(self.id).skip(1).any(invalid))
                } else if d.is_validation_candidate(self.id) {
                    Some(!d.is_valid_control(self.id))
                } else {
                    None
                };
                match state {
                    Some(bad) => bad == matches!(pc, PseudoClass::Invalid),
                    None => false,
                }
            }
            PseudoClass::InRange => self.doc.out_of_range(self.id) == Some(false),
            PseudoClass::OutOfRange => self.doc.out_of_range(self.id) == Some(true),
            PseudoClass::Scope => self.root.map_or_else(|| self.is_root(), |r| r == self.id),
            PseudoClass::Default => e.has_attr("checked") || e.has_attr("selected"),
            // HTML §4.16.3: a checkbox whose indeterminate IDL attribute is true, or a progress
            // element without a value.
            PseudoClass::Indeterminate => {
                (e.is_html("input")
                    && self.doc.input_type(self.id) == bb_dom::InputType::Checkbox
                    && self.doc.indeterminate(self.id))
                    || (e.is_html("progress") && !e.has_attr("value"))
            }
            PseudoClass::Target => self.doc.target() == Some(self.id),
            _ => false,
        }
    }
}

/// Computed styles for every element of a document.
pub struct StyleMap {
    styles: Vec<Option<Rc<ComputedStyle>>>,
    pseudo: FxHashMap<(NodeId, PseudoKind), Rc<ComputedStyle>>,
    /// The style for the root element's canvas background (CSS 2 §14.2).
    pub canvas_background: bb_css::Rgba,
    pub root_dark: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PseudoKind {
    Before,
    After,
    Marker,
}

impl StyleMap {
    pub fn get(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.styles.get(id.index()).and_then(|s| s.as_ref())
    }

    pub fn pseudo(&self, id: NodeId, kind: PseudoKind) -> Option<&Rc<ComputedStyle>> {
        self.pseudo.get(&(id, kind))
    }

    /// All of them, of elements and pseudo-elements.
    pub fn all(&self) -> impl Iterator<Item = ((NodeId, Option<PseudoKind>), &Rc<ComputedStyle>)> {
        let elements = self.styles.iter().enumerate();
        elements
            .filter_map(|(i, s)| Some(((NodeId(i as u32), None), s.as_ref()?)))
            .chain(self.pseudo.iter().map(|((id, k), s)| ((*id, Some(*k)), s)))
    }

    /// The styles here with those of the same elements and pseudo-elements in `o`, if it has just
    /// these.
    pub fn pairs<'a>(
        &'a self,
        o: &'a StyleMap,
    ) -> Option<Vec<(&'a Rc<ComputedStyle>, &'a Rc<ComputedStyle>)>> {
        if self.styles.len() != o.styles.len() || self.pseudo.len() != o.pseudo.len() {
            return None;
        }
        let mut out = Vec::with_capacity(self.styles.len());
        for (a, b) in self.styles.iter().zip(&o.styles) {
            match (a, b) {
                (Some(a), Some(b)) => out.push((a, b)),
                (None, None) => {}
                _ => return None,
            }
        }
        for (k, a) in &self.pseudo {
            out.push((a, o.pseudo.get(k)?));
        }
        Some(out)
    }

    pub fn len(&self) -> usize {
        self.styles.iter().filter(|s| s.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Inputs to style computation beyond the stylesheets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StyleEnv {
    pub viewport: (f32, f32),
    pub prefers_dark: bool,
    /// Ignore author styles ("View › Page Style › No Style").
    pub no_author_styles: bool,
    /// Minimum font size in px (0 = none).
    pub min_font_size: f32,
    /// `marginwidth`/`marginheight` of the `<frame>`/`<iframe>` holding this
    /// document (HTML §15.3.3), in CSS px.
    pub container_margins: (Option<f32>, Option<f32>),
}

impl Default for StyleEnv {
    fn default() -> Self {
        StyleEnv {
            viewport: (1024.0, 768.0),
            prefers_dark: false,
            no_author_styles: false,
            min_font_size: 0.0,
            container_margins: (None, None),
        }
    }
}

/// The place of a declaration in the cascade (CSS Cascade 5 §6.1), the weakest first: origin and
/// importance, encapsulation context, layer, specificity, order.
pub(crate) type Key = (u8, u8, u32, u32, u32);

pub(crate) struct Matched<'a> {
    pub key: Key,
    pub decl: &'a Declaration,
    /// The tree of its rule.
    pub scope: Option<NodeId>,
    /// The place of its layer, for normal declarations.
    pub layer: u32,
    /// It may have a keyword that rolls back the cascade.
    pub goes_back: bool,
}

impl<'a> Matched<'a> {
    fn new(
        decl: &'a Declaration,
        (origin, depth, scope): (Origin, u8, Option<NodeId>),
        layer: u32,
        (specificity, order): (u32, u32),
        goes_back: bool,
    ) -> Matched<'a> {
        let important = decl.important;
        // Of important declarations, those of the first layer win; those attached to the element are
        // over the other ones anyway.
        let place = if important && layer != ATTACHED { UNLAYERED - layer } else { layer };
        let key = (rank(origin, important), context_key(depth, important), place, specificity, order);
        Matched { key, decl, scope, layer, goes_back: goes_back && may_go_back(&decl.value) }
    }

    /// Have the names in an `animation` declaration that was applied to `style` mean the `@keyframes` rules
    /// of the tree that it is in.
    pub fn name_animations(&self, style: &mut ComputedStyle) {
        if self.scope.is_some() && self.decl.name.contains("animation") {
            if let Some(a) = &mut style.animation {
                Rc::make_mut(a).scope = self.scope.map(|s| s.0);
            }
        }
    }

    /// Which rule it is in; all that are in the style attribute are in one.
    pub fn rule(&self) -> u32 {
        self.key.4
    }

    /// Where the normal declarations of its origin start in the cascade; presentational hints are of
    /// the author's (§7.3.4).
    pub fn origin_start(&self) -> Key {
        (
            if self.decl.important { rank(Origin::UserAgent, true) - self.key.0 } else { self.key.0 },
            0,
            0,
            0,
            0,
        )
    }

    /// Where the normal declarations of its layer start.
    pub fn layer_start(&self) -> Key {
        let context = if self.decl.important { context_key(self.key.1, false) } else { self.key.1 };
        // (After the presentational hints, which are at the start of the origin.)
        (self.origin_start().0, context, self.layer, 0, 1)
    }
}

/// What animations count.
#[derive(Clone, Copy, PartialEq)]
enum Effects {
    All,
    /// Only what they do to `display`.
    Display,
    None,
}

/// What a style is computed for.
#[derive(Clone, Copy)]
struct Pass<'a> {
    env: &'a StyleEnv,
    effects: Effects,
    /// With the rules in `@starting-style`.
    starting: bool,
}

fn push_rule<'r>(matched: &mut Vec<Matched<'r>>, r: &'r IndexedRule, depth: u8) {
    for d in r.decls.iter() {
        let of = (r.origin, depth, r.scope);
        matched.push(Matched::new(d, of, r.layer, (r.selector.specificity, r.order), r.goes_back));
    }
}

/// How deep shadow tree `scope` is (0: the document tree).
fn tree_depth(doc: &Document, mut scope: Option<NodeId>) -> u8 {
    let mut depth = 0u8;
    while let Some(r) = scope {
        depth = depth.saturating_add(1);
        scope = doc.shadow_host(r).and_then(|h| doc.containing_shadow_root(h));
    }
    depth
}

/// CSS Cascade 5 §6.1 "Context": for normal declarations the outer (shallower) tree's win,
/// for important ones the inner tree's.
fn context_key(depth: u8, important: bool) -> u8 {
    if important {
        depth
    } else {
        u8::MAX - depth
    }
}

fn rank(origin: Origin, important: bool) -> u8 {
    match (origin, important) {
        (Origin::UserAgent, false) => 0,
        (Origin::User, false) => 1,
        (Origin::Author, false) => 2,
        (Origin::Author, true) => 3,
        (Origin::User, true) => 4,
        (Origin::UserAgent, true) => 5,
    }
}

impl Stylist {
    /// Compute styles for all elements in `doc`.
    pub fn compute(&self, doc: &Document, env: &StyleEnv) -> StyleMap {
        self.compute_all(doc, Pass { env, effects: Effects::All, starting: false }, None)
    }

    /// The same, where [`Stylist::compute_base`] gave `base` for this state of the document: only
    /// what is animated, and what is in that, is computed again.
    pub fn compute_over(&self, doc: &Document, env: &StyleEnv, base: &StyleMap) -> StyleMap {
        self.compute_all(doc, Pass { env, effects: Effects::All, starting: false }, Some(base))
    }

    /// The same without what animations and transitions do, but for whether they show elements:
    /// what they do to `display`.
    pub fn compute_base(&self, doc: &Document, env: &StyleEnv) -> StyleMap {
        self.compute_all(doc, Pass { env, effects: Effects::Display, starting: false }, None)
    }

    /// The style of element `node`, or its pseudo-element `pe`, with the rules in
    /// `@starting-style` (CSS Transitions 2 §3.3); `parent` is what it inherits from. None if no
    /// such rule is for it.
    pub fn starting_style(
        &self,
        doc: &Document,
        node: NodeId,
        pe: Option<PseudoElement>,
        parent: &ComputedStyle,
        root_font_size: f32,
        env: &StyleEnv,
    ) -> Option<ComputedStyle> {
        if !self.rules.iter().any(|r| r.starting) {
            return None;
        }
        let style = |starting| {
            let pass = Pass { env, effects: Effects::None, starting };
            self.compute_element(doc, node, parent, root_font_size, pass, &mut Scratch::default(), pe)
        };
        Some(style(true)).filter(|s| *s != style(false))
    }

    fn compute_all(&self, doc: &Document, pass: Pass, known: Option<&StyleMap>) -> StyleMap {
        let mut map = StyleMap {
            styles: vec![None; doc.len()],
            pseudo: FxHashMap::default(),
            canvas_background: bb_css::Rgba::WHITE,
            root_dark: false,
        };
        let Some(root) = doc.document_element() else { return map };
        let base = Rc::new(ComputedStyle::initial());
        let mut cand = Scratch::default();
        // Iterative pre-order traversal: (node, parent style, root font size, whether the parent's
        // style is a known one).
        let mut stack: Vec<(NodeId, Rc<ComputedStyle>, f32, bool)> = vec![(root, base.clone(), 16.0, true)];
        while let Some((node, parent, root_fs, same)) = stack.pop() {
            if !doc.node(node).is_element() {
                continue;
            }
            let is_root = node == root;
            let still = known.filter(|_| same && doc.effect_stack(node, None).is_empty());
            let still = still.and_then(|k| Some((k, k.get(node)?.clone())));
            let over = known.filter(|_| same && still.is_none()).and_then(|k| k.get(node));
            let over = over.and_then(|base| self.animated(doc, node, base, &parent, root_fs, pass));
            let same = still.is_some();
            let style = match (&still, over) {
                (Some((_, style)), _) => style.clone(),
                (None, Some(style)) => Rc::new(style),
                (None, None) => Rc::new(self.compute_element(
                    doc,
                    node,
                    &parent,
                    if is_root { 16.0 } else { root_fs },
                    pass,
                    &mut cand,
                    None,
                )),
            };
            let root_fs = if is_root { style.font_size } else { root_fs };
            if is_root {
                map.root_dark = style.color_scheme_dark;
            }
            if style.display != Display::None {
                for (pe, kind) in [
                    (PseudoElement::Before, PseudoKind::Before),
                    (PseudoElement::After, PseudoKind::After),
                    (PseudoElement::Marker, PseudoKind::Marker),
                ] {
                    if !self.pseudo_rules.contains(&pe) {
                        continue;
                    }
                    if let Some((known, _)) = &still {
                        if doc.effect_stack(node, Some(pe.name())).is_empty() {
                            if let Some(ps) = known.pseudo(node, kind) {
                                map.pseudo.insert((node, kind), ps.clone());
                            }
                            continue;
                        }
                    }
                    let ps = self.compute_element(doc, node, &style, root_fs, pass, &mut cand, Some(pe));
                    let there = if pe == PseudoElement::Marker {
                        style.display == Display::ListItem
                    } else {
                        // (An animation can hide one, but not end by that.)
                        ps.content.as_ref().is_some_and(|c| !c.is_empty())
                            && (ps.display != Display::None || ps.unanimated_display != Display::None)
                    };
                    if there {
                        map.pseudo.insert((node, kind), Rc::new(ps));
                    }
                }
                // Children (in the flat tree: CSS Scoping §2.2) in reverse so the stack pops
                // them in order.
                let kids: Vec<NodeId> = doc.flat_children(node);
                for &k in kids.iter().rev() {
                    stack.push((k, style.clone(), root_fs, same));
                }
            }
            map.styles[node.index()] = Some(style);
        }
        // CSS 2 §14.2: the canvas uses the root's background, or body's if the root has none.
        if let Some(rs) = map.get(root) {
            let mut bg = rs.background_color;
            if bg.a == 0 && rs.background.is_empty() {
                if let Some(body) = doc.body() {
                    if let Some(bs) = map.get(body) {
                        bg = bs.background_color;
                    }
                }
            }
            let canvas = bb_css::values::system_color("canvas", map.root_dark);
            map.canvas_background = if bg.a == 0 { canvas } else { blend_over(bg, canvas) };
        }
        map
    }

    /// The style of element `node`, whose parent has the style `parent`, from the one it has
    /// without animations: where they only do what doesn't change how other declarations compute,
    /// and none of those are over them.
    fn animated(
        &self,
        doc: &Document,
        node: NodeId,
        base: &ComputedStyle,
        parent: &ComputedStyle,
        root_font_size: f32,
        pass: Pass,
    ) -> Option<ComputedStyle> {
        let stack = doc.effect_stack(node, None);
        if base.has_important || pass.env.no_author_styles || !animate::is_separate(stack) {
            return None;
        }
        let mut style = base.clone();
        let ctx = Ctx {
            parent,
            root_font_size,
            viewport: pass.env.viewport,
            prefers_dark: pass.env.prefers_dark,
            quirks: doc.quirks_mode == QuirksMode::Quirks,
        };
        animate::apply(&mut style, stack, Stage::Rest, &|_, _| true, &|_, _, _| {}, &ctx);
        style.settle_colors();
        Some(style)
    }

    /// The computed style of `node`'s pseudo-element `pe` (CSSOM §9 getComputedStyle),
    /// whether or not it generates a box: its rules over the element's style in `map`.
    /// None when the element has no style.
    pub fn pseudo_style(
        &self,
        doc: &Document,
        map: &StyleMap,
        node: NodeId,
        pe: PseudoElement,
        env: &StyleEnv,
    ) -> Option<ComputedStyle> {
        let parent = map.get(node)?;
        let root_fs = doc.document_element().and_then(|r| map.get(r)).map_or(16.0, |s| s.font_size);
        let pass = Pass { env, effects: Effects::All, starting: false };
        Some(self.compute_element(doc, node, parent, root_fs, pass, &mut Scratch::default(), Some(pe)))
    }

    fn compute_element(
        &self,
        doc: &Document,
        node: NodeId,
        parent: &ComputedStyle,
        root_font_size: f32,
        pass: Pass,
        scratch: &mut Scratch,
        pseudo: Option<PseudoElement>,
    ) -> ComputedStyle {
        let env = pass.env;
        // The element's tree: the document's rules style the document tree, a shadow tree's
        // its own (CSS Scoping §3); UA rules style every tree.
        let scope = doc.containing_shadow_root(node);
        let depth = if scope.is_some() { tree_depth(doc, scope) } else { 0 };
        let el = DomElement { scope, ..DomElement::new(doc, node) };
        let known = scratch.above.filter(|(p, _)| doc.parent(node) == Some(*p));
        let above = known.map_or_else(|| NameSet::above(doc, node), |(_, set)| set);
        scratch.above = doc.parent(node).map(|p| (p, above));
        self.candidates(&el, &above, &mut scratch.candidates);
        let mut matched: Vec<Matched> = Vec::new();
        for &i in &scratch.candidates {
            let r = &self.rules[i];
            if r.selector.pseudo_element != pseudo || (r.starting && !pass.starting) {
                continue;
            }
            if env.no_author_styles && r.origin == Origin::Author {
                continue;
            }
            if r.origin == Origin::Author && r.scope != scope {
                continue;
            }
            if matches(&r.selector, el) {
                push_rule(&mut matched, r, depth);
            }
        }
        if self.shadow_rules && !env.no_author_styles {
            // CSS Scoping §3.2.1: a host's shadow tree's `:host` rules.
            if let Some(sr) = doc.shadow_root(node) {
                let host = DomElement { scope: Some(sr), featureless: true, ..DomElement::new(doc, node) };
                for &i in &self.host_rules {
                    let r = &self.rules[i];
                    if r.scope == Some(sr)
                        && (pass.starting || !r.starting)
                        && r.selector.pseudo_element == pseudo
                        && matches(&r.selector, host)
                    {
                        push_rule(&mut matched, r, depth.saturating_add(1));
                    }
                }
            }
            // §3.2.2: `::slotted()` rules of the trees of the slots it is assigned to.
            let mut slot = doc.find_slot(node, false);
            while let Some(s) = slot {
                let tree = doc.tree_root(s);
                let el = DomElement { scope: Some(tree), ..DomElement::new(doc, node) };
                for &i in &self.slotted_rules {
                    let r = &self.rules[i];
                    if r.scope == Some(tree)
                        && (pass.starting || !r.starting)
                        && pseudo.is_none()
                        && matches(&r.selector, el)
                    {
                        push_rule(&mut matched, r, tree_depth(doc, Some(tree)));
                    }
                }
                slot = doc.find_slot(s, false);
            }
        }
        // Presentational hints and the style attribute (author origin).
        let hints;
        let inline;
        if pseudo.is_none() && !env.no_author_styles {
            hints = crate::hints::presentational_hints_in(doc, node, env.container_margins);
            for d in &hints {
                // (Under all of the author's rules: CSS Cascade 5 §6.5.)
                let key = (rank(Origin::Author, false), 0, 0, 0, 0);
                matched.push(Matched { key, decl: d, scope, layer: 0, goes_back: false });
            }
            inline = doc.style_attribute(node).map(bb_css::parse_declaration_list).unwrap_or_default();
            for d in &inline {
                let of = (Origin::Author, depth, scope);
                matched.push(Matched::new(d, of, ATTACHED, (u32::MAX, u32::MAX), true));
            }
        }
        matched.sort_by_key(|m| m.key);

        let ctx = Ctx {
            parent,
            root_font_size,
            viewport: env.viewport,
            prefers_dark: env.prefers_dark,
            quirks: doc.quirks_mode == QuirksMode::Quirks,
        };
        let mut style = ComputedStyle::inherit_from(parent);
        style.has_important = matched.iter().any(|m| m.decl.important);
        style.in_flex = match parent.display {
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => true,
            Display::Contents => parent.in_flex,
            _ => false,
        };
        if pseudo.is_none() {
            style.native_radius = native_radius(doc, node, &matched);
        }
        if pseudo.is_some() {
            style.content = None;
        }
        // Root element: initial `color` is CanvasText for the used color scheme.
        let is_root = doc.parent(node) == Some(Document::ROOT) && pseudo.is_none();

        let cascade = Cascade { matched: &matched, ctx: &ctx };

        // What animates it, over all but its important declarations.
        let stack: &[bb_dom::ActiveEffect] = match pseudo {
            _ if env.no_author_styles || pass.effects == Effects::None => &[],
            None => doc.effect_stack(node, None),
            Some(p) => doc.effect_stack(node, Some(p.name())),
        };
        // (Transitions are over them, but for those of the browser's own sheets.)
        let mut important: Vec<&str> = Vec::new();
        let mut fixed: Vec<&str> = Vec::new();
        if !stack.is_empty() {
            for m in matched.iter().filter(|m| m.decl.important) {
                let sets = Sets::of(&m.decl.name);
                important.extend(sets.names());
                if m.key.0 == rank(Origin::UserAgent, true) {
                    fixed.extend(sets.names());
                }
            }
            if matched.iter().any(|m| m.goes_back && m.decl.important) {
                important.sort_unstable();
                important.dedup();
                important.retain(|name| cascade.is_over_animations(name, &style));
            }
        }
        // What properties are without any declaration, where that is asked for.
        let special = matched.iter().any(|m| m.goes_back || m.decl.name == "all");
        let mut unset = (special || !stack.is_empty()).then(|| style.clone());
        let animate = |style: &mut ComputedStyle, unset: &Option<ComputedStyle>, stage| {
            if let Some(unset) = unset.as_ref().filter(|_| !stack.is_empty()) {
                let wanted = |e: &bb_dom::ActiveEffect, name: &str| {
                    !(if e.transition { &fixed } else { &important }).contains(&name)
                        && (pass.effects == Effects::All || name == "display")
                };
                // CSS Cascade 5 §7.3.4, §7.3.5: animations are of the author's origin for `revert`, and
                // like a layer of their own for the others.
                let go_back = |style: &mut ComputedStyle, name: &str, by| {
                    let below = rank(Origin::Author, by != Back::Origin);
                    let search = Search::new(name, (below, 0, 0, 0, 0));
                    cascade.settle(style, vec![search], unset);
                };
                animate::apply(style, stack, stage, &wanted, &go_back, &ctx);
            }
        };

        let mut unanimated = None;
        // 1. Custom properties.
        if matched.iter().any(|m| m.decl.name.starts_with("--")) {
            let mut custom: Vec<(String, Rc<Vec<bb_css::Cv>>)> = (*parent.custom).clone();
            for (i, m) in matched.iter().enumerate().filter(|(_, m)| m.decl.name.starts_with("--")) {
                let tmp = ComputedStyle { custom: Rc::new(custom.clone()), ..ComputedStyle::initial() };
                let val = if contains_var(&m.decl.value) {
                    substitute_vars(&m.decl.value, &tmp, 0)
                } else {
                    Some(m.decl.value.clone())
                };
                // (Not where another declaration goes over it.)
                let last = || !matched[i + 1..].iter().any(|o| o.decl.name == m.decl.name);
                let val = match Cascade::back(m, &tmp).filter(|_| last()) {
                    Some(by) => {
                        let left = cascade.custom(i, by, &tmp).map(|v| v.into_owned());
                        left.or_else(|| Some(bb_css::parse_component_values("unset")))
                    }
                    None => val,
                };
                custom.retain(|(k, _)| *k != m.decl.name);
                let (keyword, inherited) = (val.as_deref().and_then(custom_keyword), &parent.custom);
                if let Some(k) = keyword {
                    // Custom properties inherit: `unset` is `inherit`.
                    custom.extend(
                        inherited.iter().filter(|(n, _)| k != "initial" && *n == m.decl.name).cloned(),
                    );
                } else if let Some(v) = val {
                    custom.push((m.decl.name.clone(), Rc::new(v)));
                }
            }
            style.custom = Rc::new(custom);
        }
        if let Some(unset) = &mut unset {
            unset.custom = style.custom.clone();
        }
        animate(&mut style, &unset, Stage::Custom);
        // Apply declaration `i` for the properties that `wanted` picks. Those that it rolls back are in
        // `open` until another declaration sets them.
        let step = |style: &mut ComputedStyle,
                    unset: &Option<ComputedStyle>,
                    open: &mut Vec<_>,
                    i: usize,
                    wanted: &dyn Fn(&str) -> bool| {
            let m: &Matched = &matched[i];
            let all = m.decl.name == "all";
            let rest = wanted("display");
            let sets = Sets::of(&m.decl.name);
            if let Some(by) = Cascade::back(m, style) {
                close(open, sets);
                let names = sets.names().iter().filter(|n| wanted(n));
                open.extend(names.map(|n| Search::from(n, i, m, by)));
                return;
            }
            let valid = match unset {
                Some(unset) if all => {
                    let set = |style: &mut ComputedStyle, v: &[bb_css::Cv]| {
                        apply_all(style, v, &ctx, unset, wanted, rest)
                    };
                    let value = Cascade::value(m, style).map(|v| v.into_owned());
                    value.is_some_and(|v| set(style, &v))
                        || contains_var(&m.decl.value) && set(style, &bb_css::parse_component_values("unset"))
                }
                // (It takes its turn among these properties, too, for those that it sets.)
                _ if rest && m.decl.name == "font" => {
                    let mut with = style.clone();
                    let valid = apply_decl(&mut with, m.decl, &ctx);
                    style.line_height = with.line_height;
                    style.font_weight = with.font_weight;
                    style.font_style = with.font_style;
                    style.small_caps = with.small_caps;
                    valid
                }
                _ => {
                    let valid = apply_decl(style, m.decl, &ctx);
                    m.name_animations(style);
                    valid
                }
            };
            if valid {
                close(open, sets);
            }
        };
        let settle = |style: &mut ComputedStyle, unset: &Option<ComputedStyle>, open| {
            if let Some(unset) = unset {
                cascade.settle(style, open, unset);
            }
        };
        // 2. Early properties (color-scheme, font, color), then the rest.
        for early in [true, false] {
            if early {
                // color-scheme first so light-dark() in `color` resolves correctly, `color` last.
                for turn in 0..3 {
                    let wanted = |name: &str| match name {
                        "color-scheme" => turn == 0,
                        "color" => turn == 2,
                        _ => turn == 1 && properties::is_early(name),
                    };
                    let mut open = Vec::new();
                    for (i, m) in matched.iter().enumerate() {
                        if wanted(&m.decl.name) || m.decl.name == "all" {
                            step(&mut style, &unset, &mut open, i, &wanted);
                        }
                    }
                    settle(&mut style, &unset, open);
                    if turn == 0 && is_root {
                        style.color = bb_css::values::system_color("canvastext", style.color_scheme_dark);
                        if let Some(unset) = &mut unset {
                            unset.color = style.color;
                        }
                    }
                }
                animate(&mut style, &unset, Stage::Early);
                if env.min_font_size > 0.0 && style.font_size < env.min_font_size {
                    style.font_size = env.min_font_size;
                }
            } else {
                // `font` sets some of these properties too: it takes its turn among them for those.
                let font_parts = ["line-height", "font-weight", "font-style", "font-variant"];
                let parts = matched.iter().any(|m| {
                    m.goes_back
                        || m.decl.name == "all"
                        || font_parts.iter().any(|p| m.decl.name.starts_with(p))
                });
                let wanted = |name: &str| !properties::is_early(name);
                let mut open = Vec::new();
                for (i, m) in matched.iter().enumerate() {
                    let name = m.decl.name.as_str();
                    if wanted(name) && !name.starts_with("--") || parts && name == "font" {
                        step(&mut style, &unset, &mut open, i, &wanted);
                    }
                }
                settle(&mut style, &unset, open);
                unanimated = (!stack.is_empty()).then_some(style.display);
                animate(&mut style, &unset, Stage::Rest);
            }
        }
        // CSS Positioned Layout 4 §3.1: what is in the top layer has a box of its own. (Fullscreen
        // §5.2 leaves the root element as it is.)
        let top = NodeFlags::POPOVER_OPEN | NodeFlags::MODAL | NodeFlags::FULLSCREEN;
        if pseudo.is_none() && !is_root && doc.node(node).flags.intersects(top) {
            if style.display == Display::Contents {
                style.display = Display::Block;
            }
            if !matches!(style.position, Position::Absolute | Position::Fixed) {
                style.position = Position::Absolute;
            }
        }
        if style.display == Display::Contents && pseudo.is_none() && !can_unbox(doc, node) {
            style.display = Display::None;
        }
        fixup(&mut style, is_root);
        style.settle_colors();
        let unanimated = unanimated.map(|d| used_display(d, &style, is_root));
        style.unanimated_display = unanimated.unwrap_or(style.display);
        style
    }
}

/// Apply declaration `d`. False if it isn't valid, which is only known here.
pub(crate) fn apply_decl(style: &mut ComputedStyle, d: &Declaration, ctx: &Ctx) -> bool {
    if contains_var(&d.value) {
        let value = substitute_vars(&d.value, style, 0);
        if !value.is_some_and(|v| properties::apply(style, &d.name, &v, ctx)) {
            // Invalid at computed-value time: behaves as `unset`.
            let unset = bb_css::parse_component_values("unset");
            properties::apply(style, &d.name, &unset, ctx);
        }
        return true;
    }
    let valid = properties::apply(style, &d.name, &d.value, ctx);
    if !valid {
        log::trace!("ignored invalid declaration {}: {:?}", d.name, d.value);
    }
    valid
}

/// CSS 2 §9.7 relationships between display, position and float.
fn fixup(style: &mut ComputedStyle, is_root: bool) {
    use crate::computed::Overflow;
    // CSS Overflow 3 §3.1: a box that scrolls one way scrolls the other way too, unless it clips.
    let scrolls = |o| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
    let with = |own, other| match own {
        Overflow::Visible if scrolls(other) => Overflow::Auto,
        _ => own,
    };
    (style.overflow_x, style.overflow_y) =
        (with(style.overflow_x, style.overflow_y), with(style.overflow_y, style.overflow_x));
    if style.display == Display::None {
        return;
    }
    if matches!(style.position, Position::Absolute | Position::Fixed) {
        style.float = Float::None;
    }
    style.display = used_display(style.display, style, is_root);
}

/// The CSS-wide keyword that the value of a custom property is, if it is one (CSS Variables §2).
pub(crate) fn custom_keyword(v: &[bb_css::Cv]) -> Option<&'static str> {
    let mut v = v.iter().filter(|c| !c.is_ws());
    let word = v.next().filter(|_| v.next().is_none())?;
    ["initial", "inherit", "unset", "revert", "revert-layer", "revert-rule"]
        .into_iter()
        .find(|k| word.is_ident(k))
}

/// Whether an element can do without its box and show only what is in it: those that aren't drawn
/// as CSS boxes with contents have no boxes at all with `display: contents` (CSS Display 3 app. B).
fn can_unbox(doc: &Document, node: NodeId) -> bool {
    let element = doc.element(node).filter(|e| e.ns == Namespace::Html);
    !element.is_some_and(|e| {
        matches!(
            e.name.as_str(),
            "br" | "wbr"
                | "meter"
                | "progress"
                | "canvas"
                | "embed"
                | "object"
                | "audio"
                | "iframe"
                | "img"
                | "video"
                | "frame"
                | "frameset"
                | "input"
                | "textarea"
                | "select"
        )
    })
}

/// How round the corners of a button or `<select>` are, unless the page's own style ends its native
/// appearance (HTML §15.5.1 "devolvable widgets").
fn native_radius(doc: &Document, node: NodeId, matched: &[Matched]) -> u8 {
    use bb_dom::InputType as T;
    let radius = match doc.element(node).filter(|e| e.ns == Namespace::Html).map(|e| e.name.as_str()) {
        Some("button") => 4,
        Some("input") if matches!(doc.input_type(node), T::Submit | T::Reset | T::Button) => 4,
        Some("select") => 3,
        _ => return 0,
    };
    let styled = |m: &Matched| {
        let (name, author) = (m.decl.name.as_str(), rank(Origin::Author, m.decl.important));
        let own = name == "all"
            || name.starts_with("background")
            || name.starts_with("border") && !matches!(name, "border-collapse" | "border-spacing")
            || matches!(name, "appearance" | "-webkit-appearance")
                && m.decl.value.iter().any(|v| v.is_ident("none"));
        own && m.key.0 == author && !m.goes_back
    };
    if matched.iter().any(styled) {
        0
    } else {
        radius
    }
}

/// What `display` computes to by an element's place (CSS Display 3 §2.7).
fn used_display(display: Display, s: &ComputedStyle, is_root: bool) -> Display {
    let out = s.in_flex || s.is_out_of_flow();
    match display {
        Display::None => display,
        Display::Contents if is_root => Display::Block,
        _ if out || is_root => display.blockify(),
        _ => display,
    }
}

fn blend_over(top: bb_css::Rgba, bottom: bb_css::Rgba) -> bb_css::Rgba {
    let a = top.a as f32 / 255.0;
    let mix = |t: u8, b: u8| (t as f32 * a + b as f32 * (1.0 - a)).round() as u8;
    bb_css::Rgba::rgb(mix(top.r, bottom.r), mix(top.g, bottom.g), mix(top.b, bottom.b))
}
