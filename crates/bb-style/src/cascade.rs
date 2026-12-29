//! CSS Cascade 4: collecting, ordering and applying declarations.

use crate::animate::{self, Stage};
use crate::computed::{ComputedStyle, Display, Float, Position};
use crate::properties::{self, contains_var, substitute_vars, Ctx};
use bb_css::parser::Keyframes;
use bb_css::selectors::{
    host_part, matches, Combinator, Element, HostPart, Pointed, PseudoClass, PseudoElement, Selector, Simple,
};
use bb_css::shorthands::{longhands, physical};
use bb_css::{Declaration, MediaContext, MediaQueryList, Rule, Stylesheet};
use bb_dom::{Document, Namespace, NodeData, NodeFlags, NodeId, QuirksMode};
use rustc_hash::FxHashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
}

struct IndexedRule {
    selector: Selector,
    /// The ids and classes that its selector needs above the element.
    above: NameSet,
    decls: Rc<Vec<Declaration>>,
    origin: Origin,
    order: u32,
    scope: Option<NodeId>,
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

/// The rules of a sheet that apply.
#[derive(Default)]
struct Flat {
    /// Declarations, selectors, and whether they are in `@starting-style`.
    styles: Vec<(Rc<Vec<Declaration>>, Vec<Selector>, bool)>,
    faces: Vec<FontFaceRule>,
    keyframes: Vec<Rc<Keyframes>>,
}

/// Add those of `rules` that apply to `out`; they are in a style rule with selectors `within`, if not in
/// none.
fn flatten_rules(rules: &[Rule], media: &MediaContext, within: &[Selector], starting: bool, out: &mut Flat) {
    let style = |out: &mut Flat, declarations: &[Declaration], selectors: &[Selector]| {
        // (A rule may only be there for those in it.)
        if !declarations.is_empty() {
            out.styles.push((Rc::new(declarations.to_vec()), selectors.to_vec(), starting));
        }
    };
    for r in rules {
        match r {
            // CSS Nesting §3.4: what is in a rule comes after it.
            Rule::Style(sr) => {
                style(out, &sr.declarations, &sr.selectors);
                flatten_rules(&sr.rules, media, &sr.selectors, starting, out);
            }
            Rule::Declarations(d) => style(out, d, within),
            Rule::Keyframes(k) => out.keyframes.push(k.clone()),
            Rule::StartingStyle(rules) => flatten_rules(rules, media, within, true, out),
            Rule::Media { query, rules } => {
                if query.evaluate(media) {
                    flatten_rules(rules, media, within, starting, out);
                }
            }
            Rule::Supports { supported, rules } => {
                if *supported {
                    flatten_rules(rules, media, within, starting, out);
                }
            }
            Rule::Layer(rules) => flatten_rules(rules, media, within, starting, out),
            Rule::FontFace(decls) => {
                out.faces.push(FontFaceRule { declarations: Rc::new(decls.clone()), hidden: false });
            }
            Rule::Import { .. } => {} // resolved by the engine before building the Stylist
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
        for sheet in sheets {
            if !sheet.media.evaluate(&media) {
                continue;
            }
            let mut flat = Flat::default();
            flatten_rules(&sheet.stylesheet.rules, &media, &[], false, &mut flat);
            if sheet.scope.is_none() {
                flat.faces.iter_mut().for_each(|f| f.hidden = sheet.stylesheet.hidden);
                st.font_faces.append(&mut flat.faces);
            }
            st.keyframes.extend(flat.keyframes.into_iter().map(|k| (sheet.scope, k)));
            for (decls, selectors, starting) in flat.styles {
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

struct Matched<'a> {
    /// (origin and importance, encapsulation context, specificity, order).
    key: (u8, u8, u32, u32),
    decl: &'a Declaration,
    /// The tree of its rule.
    scope: Option<NodeId>,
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
        matched.push(Matched {
            key: (
                rank(r.origin, d.important),
                context_key(depth, d.important),
                r.selector.specificity,
                r.order,
            ),
            decl: d,
            scope: r.scope,
        });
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

/// CSS Cascade 4 §6.2 context: for normal declarations the outer (shallower) tree's win,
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
        animate::apply(&mut style, stack, Stage::Rest, &|_, _| true, &ctx);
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
                matched.push(Matched { key: (2, context_key(depth, false), 0, 0), decl: d, scope });
            }
            inline = doc.style_attribute(node).map(bb_css::parse_declaration_list).unwrap_or_default();
            for d in &inline {
                matched.push(Matched {
                    key: (
                        rank(Origin::Author, d.important),
                        context_key(depth, d.important),
                        u32::MAX,
                        u32::MAX,
                    ),
                    decl: d,
                    scope,
                });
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
                let one = [physical(&m.decl.name)];
                let names = if longhands(&m.decl.name).is_empty() { &one } else { longhands(&m.decl.name) };
                important.extend(names);
                if m.key.0 == rank(Origin::UserAgent, true) {
                    fixed.extend(names);
                }
            }
        }
        let animate = |style: &mut ComputedStyle, stage| {
            if !stack.is_empty() {
                let wanted = |e: &bb_dom::ActiveEffect, name: &str| {
                    !(if e.transition { &fixed } else { &important }).contains(&name)
                        && (pass.effects == Effects::All || name == "display")
                };
                animate::apply(style, stack, stage, &wanted, &ctx);
            }
        };

        let mut unanimated = None;
        // 1. Custom properties.
        if matched.iter().any(|m| m.decl.name.starts_with("--")) {
            let mut custom: Vec<(String, Rc<Vec<bb_css::Cv>>)> = (*parent.custom).clone();
            for m in matched.iter().filter(|m| m.decl.name.starts_with("--")) {
                let tmp = ComputedStyle { custom: Rc::new(custom.clone()), ..ComputedStyle::initial() };
                let val = if contains_var(&m.decl.value) {
                    substitute_vars(&m.decl.value, &tmp, 0)
                } else {
                    Some(m.decl.value.clone())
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
        animate(&mut style, Stage::Custom);
        // 2. Early properties (color-scheme, font, color), then the rest.
        for early in [true, false] {
            if early {
                // color-scheme first so light-dark() in `color` resolves correctly.
                for m in matched.iter().filter(|m| m.decl.name == "color-scheme") {
                    apply_decl(&mut style, m.decl, &ctx);
                }
                if is_root {
                    style.color = bb_css::values::system_color("canvastext", style.color_scheme_dark);
                }
                for m in matched.iter().filter(|m| {
                    properties::is_early(&m.decl.name)
                        && m.decl.name != "color-scheme"
                        && m.decl.name != "color"
                }) {
                    apply_decl(&mut style, m.decl, &ctx);
                }
                for m in matched.iter().filter(|m| m.decl.name == "color") {
                    apply_decl(&mut style, m.decl, &ctx);
                }
                animate(&mut style, Stage::Early);
                if env.min_font_size > 0.0 && style.font_size < env.min_font_size {
                    style.font_size = env.min_font_size;
                }
            } else {
                // `font` sets some of these properties too: it takes its turn among them for those.
                let font_parts = ["line-height", "font-weight", "font-style", "font-variant"];
                let parts = matched.iter().any(|m| font_parts.iter().any(|p| m.decl.name.starts_with(p)));
                for m in matched.iter().filter(|m| {
                    (!properties::is_early(&m.decl.name) || parts && m.decl.name == "font")
                        && !m.decl.name.starts_with("--")
                }) {
                    if m.decl.name == "font" {
                        let mut with = style.clone();
                        apply_decl(&mut with, m.decl, &ctx);
                        style.line_height = with.line_height;
                        style.font_weight = with.font_weight;
                        style.font_style = with.font_style;
                        style.small_caps = with.small_caps;
                        continue;
                    }
                    apply_decl(&mut style, m.decl, &ctx);
                    if m.scope.is_some() && m.decl.name.contains("animation") {
                        if let Some(a) = &mut style.animation {
                            Rc::make_mut(a).scope = m.scope.map(|s| s.0);
                        }
                    }
                }
                unanimated = (!stack.is_empty()).then_some(style.display);
                animate(&mut style, Stage::Rest);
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

pub(crate) fn apply_decl(style: &mut ComputedStyle, d: &Declaration, ctx: &Ctx) {
    if contains_var(&d.value) {
        match substitute_vars(&d.value, style, 0) {
            Some(v) => {
                if !properties::apply(style, &d.name, &v, ctx) {
                    // Invalid at computed-value time: behaves as `unset`.
                    let unset = bb_css::parse_component_values("unset");
                    properties::apply(style, &d.name, &unset, ctx);
                }
            }
            None => {
                let unset = bb_css::parse_component_values("unset");
                properties::apply(style, &d.name, &unset, ctx);
            }
        }
    } else if !properties::apply(style, &d.name, &d.value, ctx) {
        log::trace!("ignored invalid declaration {}: {:?}", d.name, d.value);
    }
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
    ["initial", "inherit", "unset", "revert", "revert-layer"].into_iter().find(|k| word.is_ident(k))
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
        let own = name.starts_with("background")
            || name.starts_with("border") && !matches!(name, "border-collapse" | "border-spacing")
            || matches!(name, "appearance" | "-webkit-appearance")
                && m.decl.value.iter().any(|v| v.is_ident("none"));
        own && m.key.0 == author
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
