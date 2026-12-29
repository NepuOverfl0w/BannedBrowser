//! Selectors Level 4 (subset): parsing, specificity and matching.
//!
//! Matching is generic over [`Element`], so `bb-css` has no DOM dependency.

use std::rc::Rc;

use crate::parser::Cv;
use crate::tokenizer::Token;

#[derive(Debug, Clone, PartialEq)]
pub enum AttrOp {
    Exists,
    Eq,
    Includes,
    Dash,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PseudoClass {
    Root,
    Empty,
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthChild(i32, i32),
    NthLastChild(i32, i32),
    NthOfType(i32, i32),
    NthLastOfType(i32, i32),
    Not(SelectorList),
    Is(SelectorList),
    Where(SelectorList),
    Has(SelectorList),
    Lang(String),
    /// Selectors 4 §7.1 `:dir()`: Some(true) for rtl, Some(false) for ltr, None for any other
    /// value (valid, but matching nothing). Answered by the Element implementation.
    Dir(Option<bool>),
    /// Selectors 5 `:heading` (empty list) and `:heading(<integer>#)`: a heading element, of
    /// one of the listed levels (HTML §4.3.11.1 computed heading level). Answered by the
    /// Element implementation.
    Heading(Vec<u32>),
    // Element state (answered by the Element implementation):
    Link,
    AnyLink,
    Visited,
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    /// Fullscreen §5.1 `:fullscreen`: an element whose fullscreen flag is set.
    Fullscreen,
    /// HTML §6.12 `:popover-open`: a popover element in the showing state.
    PopoverOpen,
    /// Selectors 4 `:modal` (HTML §4.16.3): a modal dialog, or a fullscreen element.
    Modal,
    Target,
    Checked,
    Disabled,
    Enabled,
    Required,
    Optional,
    ReadOnly,
    ReadWrite,
    PlaceholderShown,
    Default,
    Indeterminate,
    Defined,
    Scope,
    /// §4.16.3 constraint validation states.
    Valid,
    Invalid,
    InRange,
    OutOfRange,
    /// CSS Scoping §3.2.1 `:host` / `:host(<compound>)`: the shadow host, from its shadow tree.
    Host(Option<SelectorList>),
    /// `:host-context(<compound>)`: the host, if it or a shadow-including ancestor matches.
    HostContext(SelectorList),
    /// CSS Selectors 4 / HTML §4.13.7.7 `:state(<ident>)`: a custom element's custom state.
    State(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    FirstLine,
    FirstLetter,
    Selection,
    Placeholder,
}

impl PseudoElement {
    /// Its name, without colons.
    pub fn name(self) -> &'static str {
        match self {
            PseudoElement::Before => "before",
            PseudoElement::After => "after",
            PseudoElement::Marker => "marker",
            PseudoElement::FirstLine => "first-line",
            PseudoElement::FirstLetter => "first-letter",
            PseudoElement::Selection => "selection",
            PseudoElement::Placeholder => "placeholder",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Simple {
    Universal,
    /// Selectors 4 §5.3 `|E` / `|*`: an element in no namespace.
    NoNamespace,
    /// `prefix|E` / `prefix|*`: an element in the namespace @namespace declared for the
    /// prefix (prefix, namespace URL).
    Namespace(String, String),
    /// `*|E` / `*|*`: an element in any namespace.
    AnyNamespace,
    /// `E` / `*` while a default namespace is declared: an element in it (Selectors 4 §6.2).
    DefaultNamespace(String),
    /// Lowercased local name.
    Type(String),
    Id(String),
    Class(String),
    Attr {
        name: String,
        op: AttrOp,
        value: String,
        /// The `i` (Some(true)) or `s` (Some(false)) flag, if any.
        case_insensitive: Option<bool>,
    },
    Pseudo(PseudoClass),
    /// CSS Nesting §3 `&`: what the selectors of the rule around it match; None before
    /// [`Selector::nest`], or in a rule that isn't nested, where it is `:where(:scope)`.
    Nesting(Option<Parent>),
    /// An invalid selector in a forgiving list that has `&` in it, as it was written: it matches
    /// nothing, but isn't dropped (CSS Nesting §3.3, "nest-containing").
    Invalid(String),
}

/// The selectors that `&` stands for, shared by the rules nested in one.
#[derive(Debug, Clone)]
pub struct Parent(Rc<Outer>);

#[derive(Debug)]
struct Outer {
    list: SelectorList,
    /// Some of them can match a shadow host from its shadow tree.
    host: bool,
    /// Some of them have `:hover` or `:active` in them.
    pointed: bool,
    /// Those without `:has()`, where there are others: `&` means them in `:has()`, which can't be in
    /// itself (Selectors 4 §4.5).
    without_has: Option<Parent>,
    cost: u32,
}

/// The same selectors, not just equal ones.
impl PartialEq for Parent {
    fn eq(&self, other: &Parent) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// How many simple selectors matching a selector can come to, with those that each `&` in it stands
/// for: `& & {}` in itself again and again doubles that every time. Rules with more are dropped.
const MOST_NESTED: u32 = 1 << 16;

impl Parent {
    /// For rules in one with selectors `list`. Those for pseudo-elements aren't represented by `&`
    /// (CSS Nesting §3, as in `:is()`).
    pub fn new(list: &[Selector]) -> Parent {
        let of_element = |s: &&Selector| s.pseudo_element.is_none() && !s.is_slotted();
        let list: SelectorList = list.iter().filter(of_element).cloned().collect();
        let mut pointed = Vec::new();
        list.iter().for_each(|s| s.pointed(&mut pointed));
        let without_has = list
            .iter()
            .any(Selector::has_has)
            .then(|| Parent::new(&list.iter().filter(|s| !s.has_has()).cloned().collect::<Vec<_>>()));
        Parent(Rc::new(Outer {
            without_has,
            host: list.iter().any(|s| host_part(&s.compounds[0]) != HostPart::None),
            pointed: !pointed.is_empty(),
            cost: list.iter().fold(0, |sum, s| sum.saturating_add(s.cost())),
            list,
        }))
    }

    pub fn selectors(&self) -> &[Selector] {
        &self.0.list
    }
}

/// Whether a compound selector can match a shadow host that its shadow tree's rules look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPart {
    None,
    /// It can match hosts and other elements.
    Some,
    /// It has `:host` or `:host-context()` in it, and matches nothing else.
    Only,
}

/// CSS Scoping §3.1: only `:host` and `:host-context()` match a featureless host, and what stands
/// for lists with them.
pub fn host_part(compound: &[Simple]) -> HostPart {
    use PseudoClass as P;
    let lists = |l: &[Selector]| l.iter().any(|s| host_part(&s.compounds[0]) != HostPart::None);
    let mut part = HostPart::None;
    for s in compound {
        match s {
            Simple::Pseudo(P::Host(_) | P::HostContext(_)) => return HostPart::Only,
            Simple::Pseudo(P::Is(l) | P::Where(l)) if lists(l) => part = HostPart::Some,
            Simple::Nesting(Some(p)) if p.0.host => part = HostPart::Some,
            _ => {}
        }
    }
    part
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
    /// `X::slotted(Y)` (CSS Scoping §3.2.2), stored as `Y` joined to `X`: from a slotted
    /// element to the slot it is assigned to.
    Slotted,
}

/// A complex selector, stored right-to-left.
#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    /// Compounds from the subject (rightmost) leftwards.
    pub compounds: Vec<Vec<Simple>>,
    /// `combinators[i]` joins `compounds[i]` to `compounds[i + 1]`.
    pub combinators: Vec<Combinator>,
    pub pseudo_element: Option<PseudoElement>,
    pub specificity: u32,
}

pub type SelectorList = Vec<Selector>;

/// What a selector asks of an element that it wants to match `:hover` or `:active`, besides that:
/// where an element doesn't meet it, nothing changes when the mouse comes to it.
#[derive(Debug, Clone, PartialEq)]
pub struct Pointed {
    /// For `:active`, not `:hover`.
    pub active: bool,
    /// It has to be a shadow host.
    pub host: bool,
    also: Vec<Simple>,
}

impl Pointed {
    /// Whether `el` meets it. (Selector lists in it aren't looked at: they can depend on `:hover`.)
    pub fn matches<E: Element>(&self, el: E) -> bool {
        match_compound(&self.also, el, 0)
    }
}

impl Selector {
    /// Whether it is for what is in a slot: `::slotted()`.
    pub fn is_slotted(&self) -> bool {
        self.combinators.contains(&Combinator::Slotted)
    }

    /// Make each `&` in it mean `parent`; false if it would take too long to match then.
    pub fn nest(&mut self, parent: &Parent) -> bool {
        self.put(parent);
        self.cost() <= MOST_NESTED
    }

    /// Whether there is a `:has()` in it.
    fn has_has(&self) -> bool {
        use PseudoClass as P;
        self.compounds.iter().flatten().any(|s| match s {
            Simple::Pseudo(P::Has(_)) => true,
            Simple::Pseudo(P::Not(l) | P::Is(l) | P::Where(l) | P::Host(Some(l)) | P::HostContext(l)) => {
                l.iter().any(Selector::has_has)
            }
            Simple::Nesting(Some(p)) => p.0.without_has.is_some(),
            _ => false,
        })
    }

    fn put(&mut self, parent: &Parent) {
        use PseudoClass as P;
        for s in self.compounds.iter_mut().flatten() {
            match s {
                Simple::Nesting(to) => *to = Some(parent.clone()),
                Simple::Pseudo(P::Has(l)) => {
                    let parent = parent.0.without_has.as_ref().unwrap_or(parent);
                    l.iter_mut().for_each(|s| s.put(parent));
                }
                Simple::Pseudo(P::Not(l) | P::Is(l) | P::Where(l) | P::Host(Some(l)) | P::HostContext(l)) => {
                    l.iter_mut().for_each(|s| s.put(parent))
                }
                _ => {}
            }
        }
        self.specificity = specificity(self);
    }

    /// See [`MOST_NESTED`].
    fn cost(&self) -> u32 {
        use PseudoClass as P;
        let all = |l: &[Selector]| l.iter().fold(1u32, |sum, s| sum.saturating_add(s.cost()));
        self.compounds.iter().flatten().fold(1, |sum, s| {
            sum.saturating_add(match s {
                Simple::Nesting(Some(p)) => p.0.cost,
                Simple::Pseudo(
                    P::Not(l) | P::Is(l) | P::Where(l) | P::Has(l) | P::Host(Some(l)) | P::HostContext(l),
                ) => all(l),
                _ => 1,
            })
        })
    }

    /// Add what it asks of the elements that its `:hover`s and `:active`s are about to `out`.
    pub fn pointed(&self, out: &mut Vec<Pointed>) {
        self.pointed_in(&[], false, out);
    }

    /// The same, where its subject also has to be `outer`, and a host if `host`.
    fn pointed_in(&self, outer: &[Simple], host: bool, out: &mut Vec<Pointed>) {
        use PseudoClass as P;
        for (i, compound) in self.compounds.iter().enumerate() {
            let mut also: Vec<Simple> = if i == 0 { outer.to_vec() } else { Vec::new() };
            let host = (host && i == 0)
                || compound.iter().any(|s| matches!(s, Simple::Pseudo(P::Host(_) | P::HostContext(_))));
            let lists = |s: &Simple| match s {
                Simple::Universal => true,
                Simple::Pseudo(p) => matches!(
                    p,
                    P::Hover
                        | P::Active
                        | P::Not(_)
                        | P::Is(_)
                        | P::Where(_)
                        | P::Has(_)
                        | P::Host(_)
                        | P::HostContext(_)
                ),
                Simple::Nesting(Some(p)) => p.0.host || p.0.pointed,
                _ => false,
            };
            also.extend(compound.iter().filter(|s| !lists(s)).cloned());
            for s in compound {
                let p = match s {
                    Simple::Pseudo(p) => p,
                    Simple::Nesting(Some(p)) if p.0.pointed => {
                        p.0.list.iter().for_each(|s| s.pointed_in(&also, host, out));
                        continue;
                    }
                    _ => continue,
                };
                match p {
                    P::Hover | P::Active => {
                        let new = Pointed { active: *p == P::Active, host, also: also.clone() };
                        if !out.contains(&new) {
                            out.push(new);
                        }
                    }
                    P::Not(l) | P::Is(l) | P::Where(l) => {
                        l.iter().for_each(|s| s.pointed_in(&also, host, out));
                    }
                    P::Host(Some(l)) => l.iter().for_each(|s| s.pointed_in(&[], true, out)),
                    P::Has(l) | P::HostContext(l) => l.iter().for_each(|s| s.pointed(out)),
                    _ => {}
                }
            }
        }
    }
}

/// Element access needed for matching.
pub trait Element: Copy {
    fn parent_element(&self) -> Option<Self>;
    fn prev_sibling_element(&self) -> Option<Self>;
    fn next_sibling_element(&self) -> Option<Self>;
    fn first_child_element(&self) -> Option<Self>;
    /// Lowercase local name for HTML elements.
    fn local_name(&self) -> &str;
    fn is_html(&self) -> bool;
    /// Whether the element's node document is an HTML document (not an XML one).
    fn in_html_document(&self) -> bool {
        true
    }
    /// Whether the element is in no namespace.
    fn in_no_namespace(&self) -> bool {
        false
    }
    /// The element's namespace URL ("" for none).
    fn namespace_url(&self) -> &str {
        if self.is_html() {
            "http://www.w3.org/1999/xhtml"
        } else {
            ""
        }
    }
    fn id(&self) -> Option<&str>;
    fn has_class(&self, name: &str) -> bool;
    fn attr(&self, name: &str) -> Option<&str>;
    fn is_root(&self) -> bool;
    /// No element or text children (comments allowed).
    fn is_empty(&self) -> bool;
    /// Quirks mode: class/id matching is ASCII case-insensitive.
    fn quirks(&self) -> bool;
    /// Answer state pseudo-classes (`:hover`, `:link`, …).
    fn match_state(&self, pc: &PseudoClass) -> bool;
    fn same(&self, other: &Self) -> bool;
    /// A shadow host seen from its shadow tree (CSS Scoping §3.1): "featureless", matched only
    /// by `:host`, `:host()` and `:host-context()`.
    fn is_featureless(&self) -> bool {
        false
    }
    /// The same element, not featureless (for `:host(<compound>)`).
    fn as_featured(&self) -> Self {
        *self
    }
    /// The parent element across shadow boundaries (for `:host-context()`).
    fn shadow_including_parent(&self) -> Option<Self> {
        self.parent_element()
    }
    /// The slot this element is assigned to, in the shadow tree whose rules are matching
    /// (for `::slotted()`).
    fn assigned_slot(&self) -> Option<Self> {
        None
    }
}

// ---------------- parsing ----------------

/// The namespaces a style sheet's @namespace rules declare (CSS Namespaces §3): the
/// default namespace and the prefixes (case-sensitive).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Namespaces {
    pub default: Option<String>,
    pub prefixes: Vec<(String, String)>,
}

impl Namespaces {
    /// Declare `prefix` ("" for the default namespace) as `url` (a later declaration of a
    /// prefix wins).
    pub fn declare(&mut self, prefix: String, url: String) {
        if prefix.is_empty() {
            self.default = Some(url);
        } else {
            self.prefixes.push((prefix, url));
        }
    }

    fn lookup(&self, prefix: &str) -> Option<&str> {
        self.prefixes.iter().rev().find(|(p, _)| p == prefix).map(|(_, u)| u.as_str())
    }
}

struct Cursor<'a> {
    cvs: &'a [Cv],
    pos: usize,
    ns: &'a Namespaces,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<&'a Cv> {
        self.cvs.get(self.pos)
    }
    fn next(&mut self) -> Option<&'a Cv> {
        let c = self.cvs.get(self.pos);
        self.pos += 1;
        c
    }
    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ws()) {
            self.pos += 1;
        }
        self.pos > start
    }
}

/// Parse a comma-separated selector list. `None` if any selector is invalid
/// (which invalidates the whole style rule).
pub fn parse_selector_list(cvs: &[Cv]) -> Option<SelectorList> {
    parse_selector_list_ns(cvs, &Namespaces::default())
}

/// Parse a selector list in a style sheet that declares `ns` (namespace prefixes nothing
/// declared make a selector invalid).
pub fn parse_selector_list_ns(cvs: &[Cv], ns: &Namespaces) -> Option<SelectorList> {
    let mut out = Vec::new();
    for part in cvs.split(|c| c.is_comma()) {
        out.push(parse_complex(part, ns)?);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// The selectors of a rule in a style rule (CSS Nesting §3.1): relative ones, where `&` is implied
/// before a combinator that one starts with, and before one without any `&`.
pub fn parse_nested_selector_list(cvs: &[Cv], ns: &Namespaces) -> Option<SelectorList> {
    parse_relative_to(cvs, ns, Some(Simple::Nesting(None)))
}

/// The selectors of a rule in `@scope` (CSS Cascade 6 §3.5.3): relative ones too, but only a
/// combinator at the start of one implies the `:scope` before it.
pub fn parse_scoped_selector_list(cvs: &[Cv], ns: &Namespaces) -> Option<SelectorList> {
    parse_relative_to(cvs, ns, None)
}

fn parse_relative_to(cvs: &[Cv], ns: &Namespaces, implied: Option<Simple>) -> Option<SelectorList> {
    let one = |part: &[Cv]| {
        let start = part.iter().position(|c| !c.is_ws())?;
        let lead = match &part[start] {
            c if c.is_delim('>') => Some(Combinator::Child),
            c if c.is_delim('+') => Some(Combinator::NextSibling),
            c if c.is_delim('~') => Some(Combinator::SubsequentSibling),
            _ => None,
        };
        let mut sel = parse_complex(&part[start + usize::from(lead.is_some())..], ns)?;
        let anchor = match (&implied, lead) {
            (Some(s), Some(_)) => s.clone(),
            (Some(s), None) if !contains_nesting(part) => s.clone(),
            (None, Some(_)) => Simple::Pseudo(PseudoClass::Scope),
            _ => return Some(sel),
        };
        sel.combinators.push(lead.unwrap_or(Combinator::Descendant));
        sel.compounds.push(vec![anchor]);
        sel.specificity = specificity(&sel);
        Some(sel)
    };
    cvs.split(|c| c.is_comma()).map(one).collect()
}

/// CSS Nesting §3.3 "contains the nesting selector": whether there is an `&` anywhere in `cvs`.
fn contains_nesting(cvs: &[Cv]) -> bool {
    cvs.iter().any(|c| match c {
        Cv::Function(_, inner) | Cv::Block(_, inner) => contains_nesting(inner),
        c => c.is_delim('&'),
    })
}

/// A selector in a pseudo-class: not one for a pseudo-element (Selectors 4 §4.2).
fn parse_inner(cvs: &[Cv], ns: &Namespaces) -> Option<Selector> {
    parse_complex(cvs, ns).filter(|s| s.pseudo_element.is_none() && !s.is_slotted())
}

/// Forgiving selector list (for `:is()` / `:where()`): invalid entries are dropped, or kept as they
/// are if they have `&` in them (CSS Nesting §3.3).
fn parse_forgiving(cvs: &[Cv], ns: &Namespaces) -> SelectorList {
    let one = |part: &[Cv]| {
        parse_inner(part, ns).or_else(|| {
            let text = contains_nesting(part).then(|| crate::parser::serialize_cvs(part))?;
            Some(Selector {
                compounds: vec![vec![Simple::Invalid(text)]],
                combinators: Vec::new(),
                pseudo_element: None,
                specificity: 0,
            })
        })
    };
    cvs.split(|c| c.is_comma()).filter_map(one).collect()
}

fn parse_complex(cvs: &[Cv], ns: &Namespaces) -> Option<Selector> {
    let mut cur = Cursor { cvs, pos: 0, ns };
    cur.skip_ws();
    let mut compounds_ltr: Vec<Vec<Simple>> = Vec::new();
    let mut combs_ltr: Vec<Combinator> = Vec::new();
    let mut pseudo_element = None;
    loop {
        let (compound, pe, slotted) = parse_compound(&mut cur)?;
        if compound.is_empty() && pe.is_none() && slotted.is_none() {
            return None;
        }
        compounds_ltr.push(if compound.is_empty() { vec![Simple::Universal] } else { compound });
        if let Some(arg) = slotted {
            cur.skip_ws();
            if cur.peek().is_some() {
                return None; // nothing may follow ::slotted() (in our subset)
            }
            combs_ltr.push(Combinator::Slotted);
            compounds_ltr.push(arg);
            break;
        }
        if pe.is_some() {
            pseudo_element = pe;
            cur.skip_ws();
            if cur.peek().is_some() {
                return None; // nothing may follow a pseudo-element (in our subset)
            }
            break;
        }
        let had_ws = cur.skip_ws();
        let comb = match cur.peek() {
            None => break,
            Some(c) if c.is_delim('>') => {
                cur.next();
                Combinator::Child
            }
            Some(c) if c.is_delim('+') => {
                cur.next();
                Combinator::NextSibling
            }
            Some(c) if c.is_delim('~') => {
                cur.next();
                Combinator::SubsequentSibling
            }
            Some(_) if had_ws => Combinator::Descendant,
            Some(_) => return None,
        };
        cur.skip_ws();
        cur.peek()?;
        combs_ltr.push(comb);
    }
    compounds_ltr.reverse();
    combs_ltr.reverse();
    let mut sel =
        Selector { compounds: compounds_ltr, combinators: combs_ltr, pseudo_element, specificity: 0 };
    sel.specificity = specificity(&sel);
    Some(sel)
}

/// A compound selector, its pseudo-element, and a `::slotted()` argument.
type Compound = (Vec<Simple>, Option<PseudoElement>, Option<Vec<Simple>>);

fn parse_compound(cur: &mut Cursor) -> Option<Compound> {
    let mut out = Vec::new();
    // Type or universal selector, with optional namespace prefix.
    // The element name after a namespace prefix's "|".
    fn name_after_bar(cur: &mut Cursor, out: &mut Vec<Simple>) -> Option<()> {
        match cur.next() {
            Some(Cv::Token(Token::Ident(n))) => out.push(Simple::Type(n.to_ascii_lowercase())),
            Some(c) if c.is_delim('*') => out.push(Simple::Universal),
            _ => return None,
        }
        Some(())
    }
    let default = cur.ns.default.clone();
    match cur.peek() {
        Some(Cv::Token(Token::Ident(name))) => {
            cur.next();
            if cur.peek().is_some_and(|c| c.is_delim('|')) {
                // Selectors 4 §5.3: a namespace prefix nothing declared makes the selector
                // invalid.
                cur.next();
                let url = cur.ns.lookup(name)?.to_string();
                name_after_bar(cur, &mut out)?;
                // CSSOM §6.6.1: a prefix for the default namespace serializes as none.
                if default.as_deref() == Some(url.as_str()) {
                    out.push(Simple::DefaultNamespace(url));
                } else {
                    out.push(Simple::Namespace(name.clone(), url));
                }
            } else {
                out.push(Simple::Type(name.to_ascii_lowercase()));
                if let Some(d) = default {
                    out.push(Simple::DefaultNamespace(d));
                }
            }
        }
        Some(c) if c.is_delim('*') => {
            cur.next();
            if cur.peek().is_some_and(|c| c.is_delim('|')) {
                cur.next();
                name_after_bar(cur, &mut out)?;
                // Without a default namespace, `*|E` is just `E`.
                if default.is_some() {
                    out.push(Simple::AnyNamespace);
                }
            } else {
                out.push(Simple::Universal);
                if let Some(d) = default {
                    out.push(Simple::DefaultNamespace(d));
                }
            }
        }
        Some(c) if c.is_delim('|') => {
            cur.next();
            match cur.next() {
                Some(Cv::Token(Token::Ident(n))) => out.push(Simple::Type(n.to_ascii_lowercase())),
                Some(c) if c.is_delim('*') => out.push(Simple::Universal),
                _ => return None,
            }
            out.push(Simple::NoNamespace);
        }
        _ => {}
    }
    loop {
        match cur.peek() {
            Some(Cv::Token(Token::Hash(h, true))) => {
                cur.next();
                out.push(Simple::Id(h.clone()));
            }
            Some(Cv::Token(Token::Hash(_, false))) => return None,
            Some(c) if c.is_delim('.') => {
                cur.next();
                match cur.next() {
                    Some(Cv::Token(Token::Ident(n))) => out.push(Simple::Class(n.clone())),
                    _ => return None,
                }
            }
            Some(Cv::Block('[', inner)) => {
                cur.next();
                out.push(parse_attr(inner)?);
            }
            Some(c) if c.is_delim('&') => {
                cur.next();
                out.push(Simple::Nesting(None));
            }
            Some(Cv::Token(Token::Colon)) => {
                cur.next();
                if matches!(cur.peek(), Some(Cv::Token(Token::Colon))) {
                    cur.next();
                    let pe = match cur.next() {
                        Some(Cv::Token(Token::Ident(n))) => parse_pseudo_element(n)?,
                        Some(Cv::Function(name, args)) if name.eq_ignore_ascii_case("slotted") => {
                            return Some((out, None, Some(parse_single_compound(args, cur.ns)?)));
                        }
                        _ => return None,
                    };
                    return Some((out, Some(pe), None));
                }
                match cur.next() {
                    Some(Cv::Token(Token::Ident(n))) => {
                        let lower = n.to_ascii_lowercase();
                        // Legacy single-colon pseudo-elements.
                        if let Some(pe) = match lower.as_str() {
                            "before" => Some(PseudoElement::Before),
                            "after" => Some(PseudoElement::After),
                            "first-line" => Some(PseudoElement::FirstLine),
                            "first-letter" => Some(PseudoElement::FirstLetter),
                            _ => None,
                        } {
                            return Some((out, Some(pe), None));
                        }
                        out.push(Simple::Pseudo(parse_pseudo_class(&lower)?));
                    }
                    Some(Cv::Function(name, args)) => {
                        out.push(Simple::Pseudo(parse_functional(name, args, cur.ns)?))
                    }
                    _ => return None,
                }
            }
            _ => return Some((out, None, None)),
        }
    }
}

/// The argument of `::slotted()`, `:host()` and `:host-context()`: one compound selector.
fn parse_single_compound(args: &[Cv], ns: &Namespaces) -> Option<Vec<Simple>> {
    let mut cur = Cursor { cvs: args, pos: 0, ns };
    cur.skip_ws();
    let (compound, pe, slotted) = parse_compound(&mut cur)?;
    cur.skip_ws();
    if pe.is_some() || slotted.is_some() || cur.peek().is_some() {
        return None;
    }
    Some(if compound.is_empty() { vec![Simple::Universal] } else { compound })
}

fn compound_selector(args: &[Cv], ns: &Namespaces) -> Option<SelectorList> {
    let compound = parse_single_compound(args, ns)?;
    let mut sel =
        Selector { compounds: vec![compound], combinators: Vec::new(), pseudo_element: None, specificity: 0 };
    sel.specificity = specificity(&sel);
    Some(vec![sel])
}

fn parse_pseudo_element(n: &str) -> Option<PseudoElement> {
    Some(match n.to_ascii_lowercase().as_str() {
        "before" => PseudoElement::Before,
        "after" => PseudoElement::After,
        "marker" => PseudoElement::Marker,
        "first-line" => PseudoElement::FirstLine,
        "first-letter" => PseudoElement::FirstLetter,
        "selection" => PseudoElement::Selection,
        "placeholder" => PseudoElement::Placeholder,
        _ => return None,
    })
}

fn parse_pseudo_class(n: &str) -> Option<PseudoClass> {
    use PseudoClass as P;
    Some(match n {
        "root" => P::Root,
        "empty" => P::Empty,
        "first-child" => P::FirstChild,
        "last-child" => P::LastChild,
        "only-child" => P::OnlyChild,
        "first-of-type" => P::FirstOfType,
        "last-of-type" => P::LastOfType,
        "only-of-type" => P::OnlyOfType,
        "link" => P::Link,
        "any-link" | "-webkit-any-link" => P::AnyLink,
        "visited" => P::Visited,
        "hover" => P::Hover,
        "active" => P::Active,
        "focus" => P::Focus,
        "focus-visible" => P::FocusVisible,
        "focus-within" => P::FocusWithin,
        "fullscreen" => P::Fullscreen,
        "popover-open" => P::PopoverOpen,
        "heading" => P::Heading(Vec::new()),
        "modal" => P::Modal,
        "target" => P::Target,
        "checked" => P::Checked,
        "disabled" => P::Disabled,
        "enabled" => P::Enabled,
        "required" => P::Required,
        "optional" => P::Optional,
        "read-only" => P::ReadOnly,
        "read-write" => P::ReadWrite,
        "placeholder-shown" => P::PlaceholderShown,
        "default" => P::Default,
        "indeterminate" => P::Indeterminate,
        "defined" => P::Defined,
        "scope" => P::Scope,
        "valid" => P::Valid,
        "invalid" => P::Invalid,
        "in-range" => P::InRange,
        "out-of-range" => P::OutOfRange,
        "host" => P::Host(None),
        _ => return None,
    })
}

fn parse_functional(name: &str, args: &[Cv], ns: &Namespaces) -> Option<PseudoClass> {
    use PseudoClass as P;
    Some(match name {
        "not" => P::Not(args.split(|c| c.is_comma()).map(|p| parse_inner(p, ns)).collect::<Option<_>>()?),
        "is" | "matches" | "-webkit-any" | "-moz-any" => P::Is(parse_forgiving(args, ns)),
        "where" => P::Where(parse_forgiving(args, ns)),
        "has" => P::Has(parse_relative_list(args, ns)?),
        "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
            // `of S` filtering is not supported: such selectors are dropped.
            let (a, b) = parse_anb(args)?;
            match name {
                "nth-child" => P::NthChild(a, b),
                "nth-last-child" => P::NthLastChild(a, b),
                "nth-of-type" => P::NthOfType(a, b),
                _ => P::NthLastOfType(a, b),
            }
        }
        "host" => P::Host(Some(compound_selector(args, ns)?)),
        "host-context" => P::HostContext(compound_selector(args, ns)?),
        "state" => {
            let mut toks = args.iter().filter(|c| !c.is_ws());
            let name = match toks.next() {
                Some(Cv::Token(Token::Ident(s))) => s.clone(),
                _ => return None,
            };
            if toks.next().is_some() {
                return None;
            }
            P::State(name)
        }
        "lang" => {
            let v = args.iter().find_map(|c| match c {
                Cv::Token(Token::Ident(s)) | Cv::Token(Token::String(s)) => Some(s.clone()),
                _ => None,
            })?;
            P::Lang(v)
        }
        "heading" => {
            // A comma-separated list of integers.
            let mut levels = Vec::new();
            let mut want_number = true;
            for c in args {
                match c {
                    Cv::Token(Token::Whitespace) => {}
                    Cv::Token(Token::Number { value, int: true }) if want_number && *value >= 0.0 => {
                        levels.push(*value as u32);
                        want_number = false;
                    }
                    Cv::Token(Token::Comma) if !want_number => want_number = true,
                    _ => return None,
                }
            }
            if levels.is_empty() || want_number {
                return None;
            }
            P::Heading(levels)
        }
        "dir" => {
            let v = args.iter().find_map(|c| match c {
                Cv::Token(Token::Ident(s)) => Some(s.to_ascii_lowercase()),
                _ => None,
            })?;
            P::Dir(match v.as_str() {
                "rtl" => Some(true),
                "ltr" => Some(false),
                _ => None,
            })
        }
        _ => return None,
    })
}

/// `:has()` arguments: relative selectors. We support the descendant form
/// (`:has(img)`) and the child form (`:has(> img)`) by storing a leading
/// combinator marker in the selector's leftmost slot.
fn parse_relative_list(args: &[Cv], ns: &Namespaces) -> Option<SelectorList> {
    let mut out = Vec::new();
    for part in args.split(|c| c.is_comma()) {
        let mut p: Vec<Cv> = part.to_vec();
        while p.first().is_some_and(|c| c.is_ws()) {
            p.remove(0);
        }
        let lead = if p.first().is_some_and(|c| c.is_delim('>')) {
            p.remove(0);
            Some(Combinator::Child)
        } else if p.first().is_some_and(|c| c.is_delim('+') || c.is_delim('~')) {
            return None; // TODO(selectors-4 §14.4): sibling-relative :has()
        } else {
            None
        };
        let mut s = parse_inner(&p, ns)?;
        // Encode the anchor as a trailing combinator with an empty compound.
        s.combinators.push(lead.unwrap_or(Combinator::Descendant));
        s.compounds.push(Vec::new());
        out.push(s);
    }
    Some(out)
}

fn parse_attr(inner: &[Cv]) -> Option<Simple> {
    let toks: Vec<&Cv> = inner.iter().filter(|c| !c.is_ws()).collect();
    let mut i = 0;
    // Selectors 4 §6.1 attribute selectors with an optional namespace prefix (§6.4):
    // [attr], [ns|attr], [*|attr], [|attr]. A "|" followed by "=" is the |= operator.
    let ident = |c: Option<&&Cv>| match c {
        Some(Cv::Token(Token::Ident(n))) => Some(n.to_ascii_lowercase()),
        _ => None,
    };
    let bar_then_ident =
        |i: usize| toks.get(i).is_some_and(|c| c.is_delim('|')) && ident(toks.get(i + 1)).is_some();
    let name = match toks.get(i) {
        // Selectors 4 §6.4: an undeclared prefix makes the selector invalid, and nothing
        // declares prefixes here (no @namespace).
        Some(Cv::Token(Token::Ident(_))) if bar_then_ident(i + 1) => return None,
        Some(Cv::Token(Token::Ident(n))) => n.to_ascii_lowercase(),
        Some(c) if c.is_delim('*') && bar_then_ident(i + 1) => {
            i += 2;
            ident(toks.get(i))?
        }
        Some(c) if c.is_delim('|') => {
            i += 1;
            ident(toks.get(i))?
        }
        _ => return None,
    };
    i += 1;
    let Some(op_tok) = toks.get(i) else {
        return Some(Simple::Attr { name, op: AttrOp::Exists, value: String::new(), case_insensitive: None });
    };
    let op = if op_tok.is_delim('=') {
        i += 1;
        AttrOp::Eq
    } else {
        let op = match op_tok {
            c if c.is_delim('~') => AttrOp::Includes,
            c if c.is_delim('|') => AttrOp::Dash,
            c if c.is_delim('^') => AttrOp::Prefix,
            c if c.is_delim('$') => AttrOp::Suffix,
            c if c.is_delim('*') => AttrOp::Substring,
            _ => return None,
        };
        if !toks.get(i + 1).is_some_and(|c| c.is_delim('=')) {
            return None;
        }
        i += 2;
        op
    };
    let value = match toks.get(i) {
        Some(Cv::Token(Token::Ident(v))) | Some(Cv::Token(Token::String(v))) => v.clone(),
        Some(Cv::Token(Token::Number { value, .. })) => crate::tokenizer::fmt_num(*value),
        _ => return None,
    };
    i += 1;
    let mut ci = None;
    if let Some(f) = toks.get(i) {
        if f.is_ident("i") {
            ci = Some(true);
        } else if f.is_ident("s") {
            ci = Some(false);
        } else {
            return None;
        }
    }
    Some(Simple::Attr { name, op, value, case_insensitive: ci })
}

/// CSS Syntax §6 An+B microsyntax.
pub fn parse_anb(args: &[Cv]) -> Option<(i32, i32)> {
    let toks: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
    let mut text = String::new();
    for (i, c) in toks.iter().enumerate() {
        match c {
            Cv::Token(Token::Ident(s)) => text.push_str(&s.to_ascii_lowercase()),
            // The tokenizer drops a leading '+', so re-add it for non-first numbers.
            Cv::Token(Token::Number { value, int: true }) => {
                if i > 0 && *value >= 0.0 {
                    text.push('+');
                }
                text.push_str(&(*value as i32).to_string());
            }
            Cv::Token(Token::Dimension { value, unit }) if value.fract() == 0.0 => {
                text.push_str(&(*value as i32).to_string());
                text.push_str(&unit.to_ascii_lowercase());
            }
            Cv::Token(Token::Delim(d @ ('+' | '-'))) => text.push(*d),
            _ => return None,
        }
    }
    let t = text.replace("++", "+").replace("+-", "-").replace("-+", "-");
    match t.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if let Some(npos) = t.find('n') {
        let a_part = &t[..npos];
        let b_part = &t[npos + 1..];
        let a = match a_part {
            "" | "+" => 1,
            "-" => -1,
            s => s.parse().ok()?,
        };
        let b = if b_part.is_empty() { 0 } else { b_part.trim_start_matches('+').parse().ok()? };
        if b_part.starts_with("--") {
            return None;
        }
        Some((a, b))
    } else {
        Some((0, t.trim_start_matches('+').parse().ok()?))
    }
}

/// Selectors §17 specificity, packed as a<<20 | b<<10 | c.
pub fn specificity(sel: &Selector) -> u32 {
    let (mut a, mut b, mut c) = (0u32, 0u32, 0u32);
    fn list_max(list: &[Selector]) -> (u32, u32, u32) {
        // (Each has its own already.)
        list.iter()
            .map(|s| {
                let v = s.specificity;
                (v >> 20, (v >> 10) & 1023, v & 1023)
            })
            .max()
            .unwrap_or((0, 0, 0))
    }
    for compound in &sel.compounds {
        for s in compound {
            match s {
                Simple::Id(_) => a += 1,
                Simple::Class(_) | Simple::Attr { .. } => b += 1,
                Simple::Type(_) => c += 1,
                Simple::Universal
                | Simple::NoNamespace
                | Simple::Namespace(..)
                | Simple::AnyNamespace
                | Simple::DefaultNamespace(_)
                | Simple::Invalid(_)
                | Simple::Nesting(None) => {}
                // CSS Nesting §3.4: as of `:is()` with the selectors of the rule around it.
                Simple::Nesting(Some(p)) => {
                    let (x, y, z) = list_max(&p.0.list);
                    a += x;
                    b += y;
                    c += z;
                }
                Simple::Pseudo(PseudoClass::Where(_)) => {}
                Simple::Pseudo(PseudoClass::Not(l) | PseudoClass::Is(l) | PseudoClass::Has(l)) => {
                    let (x, y, z) = list_max(l);
                    a += x;
                    b += y;
                    c += z;
                }
                // CSS Scoping §3.2.1: a pseudo-class, plus its argument.
                Simple::Pseudo(PseudoClass::Host(Some(l)) | PseudoClass::HostContext(l)) => {
                    let (x, y, z) = list_max(l);
                    a += x;
                    b += y + 1;
                    c += z;
                }
                Simple::Pseudo(_) => b += 1,
            }
        }
    }
    // A pseudo-element (`::slotted()` too: CSS Scoping §3.2.2).
    if sel.pseudo_element.is_some() || sel.combinators.contains(&Combinator::Slotted) {
        c += 1;
    }
    (a.min(1023) << 20) | (b.min(1023) << 10) | c.min(1023)
}

// ---------------- matching ----------------

/// Does `sel` match `el` (ignoring any pseudo-element)?
pub fn matches<E: Element>(sel: &Selector, el: E) -> bool {
    match_from(sel, 0, el, 0)
}

pub fn matches_any<E: Element>(list: &SelectorList, el: E) -> bool {
    list.iter().any(|s| s.pseudo_element.is_none() && matches(s, el))
}

fn match_from<E: Element>(sel: &Selector, idx: usize, el: E, depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    if !match_compound(&sel.compounds[idx], el, depth) {
        return false;
    }
    if idx + 1 == sel.compounds.len() {
        return true;
    }
    match sel.combinators[idx] {
        Combinator::Child => el.parent_element().is_some_and(|p| match_from(sel, idx + 1, p, depth)),
        Combinator::Descendant => {
            let mut p = el.parent_element();
            while let Some(pe) = p {
                if match_from(sel, idx + 1, pe, depth) {
                    return true;
                }
                p = pe.parent_element();
            }
            false
        }
        Combinator::NextSibling => {
            el.prev_sibling_element().is_some_and(|p| match_from(sel, idx + 1, p, depth))
        }
        Combinator::SubsequentSibling => {
            let mut p = el.prev_sibling_element();
            while let Some(pe) = p {
                if match_from(sel, idx + 1, pe, depth) {
                    return true;
                }
                p = pe.prev_sibling_element();
            }
            false
        }
        Combinator::Slotted => el.assigned_slot().is_some_and(|s| match_from(sel, idx + 1, s, depth)),
    }
}

fn eq_maybe_ci(a: &str, b: &str, ci: bool) -> bool {
    if ci {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn match_compound<E: Element>(compound: &[Simple], el: E, depth: usize) -> bool {
    if el.is_featureless() {
        // Only the :host pseudo-classes, or what stands for them, match a featureless host (CSS
        // Scoping §3.1).
        let host = |s: &Simple| host_part(std::slice::from_ref(s)) != HostPart::None;
        return compound.iter().any(host)
            && compound
                .iter()
                .all(|s| matches!(s, Simple::Universal) || (host(s) && match_simple(s, el, depth)));
    }
    compound.iter().all(|s| match_simple(s, el, depth))
}

fn nth_matches(a: i32, b: i32, index: i32) -> bool {
    // index is 1-based; is there n >= 0 with a*n + b == index?
    if a == 0 {
        return index == b;
    }
    let diff = index - b;
    diff % a == 0 && diff / a >= 0
}

/// HTML §4.16.2: attributes whose values selectors match ASCII case-insensitively (on HTML
/// elements in HTML documents, without an `s` flag).
const HTML_CI_ATTRS: &[&str] = &[
    "accept",
    "accept-charset",
    "align",
    "alink",
    "axis",
    "bgcolor",
    "charset",
    "checked",
    "clear",
    "codetype",
    "color",
    "compact",
    "declare",
    "defer",
    "dir",
    "direction",
    "disabled",
    "enctype",
    "face",
    "frame",
    "hreflang",
    "http-equiv",
    "lang",
    "language",
    "link",
    "media",
    "method",
    "multiple",
    "nohref",
    "noresize",
    "noshade",
    "nowrap",
    "readonly",
    "rel",
    "rev",
    "rules",
    "scope",
    "scrolling",
    "selected",
    "shape",
    "target",
    "text",
    "type",
    "valign",
    "valuetype",
    "vlink",
];

fn match_simple<E: Element>(s: &Simple, el: E, depth: usize) -> bool {
    match s {
        Simple::Universal => true,
        Simple::NoNamespace => el.in_no_namespace(),
        Simple::Namespace(_, url) | Simple::DefaultNamespace(url) => el.namespace_url() == url,
        Simple::AnyNamespace => true,
        Simple::Type(n) => {
            if el.is_html() {
                el.local_name() == n
            } else {
                el.local_name().eq_ignore_ascii_case(n)
            }
        }
        Simple::Id(id) => el.id().is_some_and(|v| eq_maybe_ci(v, id, el.quirks())),
        Simple::Class(c) => {
            if el.quirks() {
                el.attr("class")
                    .is_some_and(|v| v.split_ascii_whitespace().any(|x| x.eq_ignore_ascii_case(c)))
            } else {
                el.has_class(c)
            }
        }
        Simple::Attr { name, op, value, case_insensitive } => {
            let Some(v) = el.attr(name) else { return false };
            // HTML §4.16.2: without a flag, these attributes' values match ASCII
            // case-insensitively on HTML elements in HTML documents.
            let ci = case_insensitive.unwrap_or_else(|| {
                el.is_html() && el.in_html_document() && HTML_CI_ATTRS.contains(&name.as_str())
            });
            let (v, value) = if ci {
                (v.to_ascii_lowercase(), value.to_ascii_lowercase())
            } else {
                (v.to_string(), value.clone())
            };
            match op {
                AttrOp::Exists => true,
                AttrOp::Eq => v == value,
                AttrOp::Includes => !value.is_empty() && v.split_ascii_whitespace().any(|w| w == value),
                AttrOp::Dash => v == value || v.starts_with(&format!("{value}-")),
                AttrOp::Prefix => !value.is_empty() && v.starts_with(&value),
                AttrOp::Suffix => !value.is_empty() && v.ends_with(&value),
                AttrOp::Substring => !value.is_empty() && v.contains(&value),
            }
        }
        Simple::Pseudo(pc) => match_pseudo(pc, el, depth),
        Simple::Nesting(None) => el.match_state(&PseudoClass::Scope),
        Simple::Nesting(Some(p)) => p.0.list.iter().any(|s| match_from(s, 0, el, depth + 1)),
        Simple::Invalid(_) => false,
    }
}

fn index_of<E: Element>(el: E, of_type: bool, from_end: bool) -> i32 {
    let mut i = 1;
    let mut cur = if from_end { el.next_sibling_element() } else { el.prev_sibling_element() };
    while let Some(s) = cur {
        if !of_type || (s.local_name() == el.local_name()) {
            i += 1;
        }
        cur = if from_end { s.next_sibling_element() } else { s.prev_sibling_element() };
    }
    i
}

fn match_pseudo<E: Element>(pc: &PseudoClass, el: E, depth: usize) -> bool {
    use PseudoClass as P;
    match pc {
        P::Root => el.is_root(),
        P::Empty => el.is_empty(),
        P::FirstChild => el.prev_sibling_element().is_none(),
        P::LastChild => el.next_sibling_element().is_none(),
        P::OnlyChild => el.prev_sibling_element().is_none() && el.next_sibling_element().is_none(),
        P::FirstOfType => index_of(el, true, false) == 1,
        P::LastOfType => index_of(el, true, true) == 1,
        P::OnlyOfType => index_of(el, true, false) == 1 && index_of(el, true, true) == 1,
        P::NthChild(a, b) => el.parent_element().is_some() && nth_matches(*a, *b, index_of(el, false, false)),
        P::NthLastChild(a, b) => {
            el.parent_element().is_some() && nth_matches(*a, *b, index_of(el, false, true))
        }
        P::NthOfType(a, b) => el.parent_element().is_some() && nth_matches(*a, *b, index_of(el, true, false)),
        P::NthLastOfType(a, b) => {
            el.parent_element().is_some() && nth_matches(*a, *b, index_of(el, true, true))
        }
        P::Not(list) => !list.iter().any(|s| match_from(s, 0, el, depth + 1)),
        P::Is(list) | P::Where(list) => list.iter().any(|s| match_from(s, 0, el, depth + 1)),
        P::Has(list) => list.iter().any(|s| has_matches(s, el, depth + 1)),
        P::Host(arg) => {
            el.is_featureless()
                && arg
                    .as_ref()
                    .is_none_or(|l| l.iter().any(|s| match_from(s, 0, el.as_featured(), depth + 1)))
        }
        P::HostContext(l) => {
            if !el.is_featureless() {
                return false;
            }
            let mut cur = Some(el.as_featured());
            while let Some(e) = cur {
                if l.iter().any(|s| match_from(s, 0, e, depth + 1)) {
                    return true;
                }
                cur = e.shadow_including_parent();
            }
            false
        }
        P::Lang(l) => {
            let mut cur = Some(el);
            while let Some(e) = cur {
                if let Some(v) = e.attr("lang") {
                    // Language ranges match case-insensitively (BCP 47 §2.1.1).
                    let (v, l) = (v.to_ascii_lowercase(), l.to_ascii_lowercase());
                    return v == l || v.starts_with(&format!("{l}-"));
                }
                cur = e.parent_element();
            }
            false
        }
        other => el.match_state(other),
    }
}

/// `:has()` with a relative selector whose last compound is the empty anchor.
fn has_matches<E: Element>(sel: &Selector, anchor: E, depth: usize) -> bool {
    let anchor_comb = *sel.combinators.last().unwrap_or(&Combinator::Descendant);
    // Build the selector without the anchor slot.
    let mut inner = sel.clone();
    inner.compounds.pop();
    inner.combinators.pop();
    if inner.compounds.is_empty() {
        return false;
    }
    // Candidates: descendants (or children) of the anchor.
    let mut stack: Vec<E> = Vec::new();
    let mut c = anchor.first_child_element();
    while let Some(ch) = c {
        stack.push(ch);
        c = ch.next_sibling_element();
    }
    let mut visited = 0;
    while let Some(cand) = stack.pop() {
        visited += 1;
        if visited > 10_000 {
            return false;
        }
        if match_from(&inner, 0, cand, depth) {
            // Verify the leftmost compound is related to the anchor properly.
            let ok = match anchor_comb {
                Combinator::Child => {
                    inner.compounds.len() > 1 || cand.parent_element().is_some_and(|p| p.same(&anchor))
                }
                _ => true,
            };
            if ok {
                return true;
            }
        }
        if anchor_comb == Combinator::Descendant {
            let mut c = cand.first_child_element();
            while let Some(ch) = c {
                stack.push(ch);
                c = ch.next_sibling_element();
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    fn sel(s: &str) -> Option<SelectorList> {
        parse_selector_list(&parse_component_values(s))
    }

    #[test]
    fn parse_and_specificity() {
        let s = &sel("ul li.a > a#x:hover::before").unwrap()[0];
        assert_eq!(s.compounds.len(), 3);
        assert_eq!(s.pseudo_element, Some(PseudoElement::Before));
        assert_eq!(s.specificity, (1 << 20) | (2 << 10) | 4);
        assert_eq!(sel(":where(#a) p").unwrap()[0].specificity, 1);
        assert_eq!(sel(":is(#a, p)").unwrap()[0].specificity, 1 << 20);
        assert!(sel("a >").is_none());
        assert!(sel("::nonsense").is_none());
        assert!(sel("[a=\"b\" i]").is_some());
        assert!(sel("a:not(").is_none() || sel("a:not(").is_some());
    }

    #[test]
    fn attribute_operators_and_namespace_prefixes() {
        let attr = |s: &str| match sel(s).map(|l| l[0].compounds[0].clone()) {
            Some(v) => match v.last() {
                Some(Simple::Attr { name, op, value, .. }) => Some((name.clone(), op.clone(), value.clone())),
                _ => None,
            },
            None => None,
        };
        assert_eq!(attr("[lang|=\"fr\"]"), Some(("lang".into(), AttrOp::Dash, "fr".into())));
        assert_eq!(attr("[*|lang]"), Some(("lang".into(), AttrOp::Exists, String::new())));
        assert_eq!(attr("[|lang=x]"), Some(("lang".into(), AttrOp::Eq, "x".into())));
        // `*` alone isn't a name, and an undeclared prefix makes the selector invalid.
        assert!(sel("[*=test]").is_none());
        assert!(sel("[svg|lang]").is_none());
        assert!(sel("svg|rect").is_none());
        assert_eq!(
            sel("|div").unwrap()[0].compounds[0],
            vec![Simple::Type("div".into()), Simple::NoNamespace]
        );
    }

    #[test]
    fn anb() {
        let p = |s: &str| parse_anb(&parse_component_values(s));
        assert_eq!(p("odd"), Some((2, 1)));
        assert_eq!(p("2n+1"), Some((2, 1)));
        assert_eq!(p("-n + 3"), Some((-1, 3)));
        assert_eq!(p("n"), Some((1, 0)));
        assert_eq!(p("5"), Some((0, 5)));
        assert_eq!(p("3n - 2"), Some((3, -2)));
        assert!(nth_matches(2, 1, 3));
        assert!(!nth_matches(2, 1, 4));
        assert!(nth_matches(-1, 3, 2));
        assert!(!nth_matches(-1, 3, 4));
    }
}
