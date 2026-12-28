//! Focus, keyboard and mouse interaction with page content (HTML §6.6 focus, §4.10 forms):
//! focusing and editing text controls, checkboxes and radio buttons, `<select>` drop-downs,
//! buttons, form submission and reset, `<label>` activation, links and `<summary>` from the
//! keyboard, and sequential focus navigation (Tab / Shift+Tab), across frames.
//!
//! Focus lives in the innermost document: each `Page` has a focused element or a focused child
//! frame (`FocusState::frame`), so key events walk down that chain.

use crate::forms::{self, FormSubmission};
use crate::{LinkHit, Page};
use bb_dom::{Document, InputType, NodeId};
use bb_paint::Rect;
use bb_text::edit::TextField;
use bb_webapi::activation::UserAct;
use bb_webapi::pointer::Keys;
use std::collections::HashMap;

/// What kind of element has focus; the browser uses it to decide which keys go to the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusKind {
    /// A single-line text control: every editing key goes to the page.
    Text,
    /// A `<textarea>`: editing keys, including Enter and Up/Down.
    TextArea,
    Select,
    Checkbox,
    Radio,
    Button,
    Link,
    Summary,
    Element,
}

impl FocusKind {
    pub fn name(self) -> &'static str {
        match self {
            FocusKind::Text => "text",
            FocusKind::TextArea => "textarea",
            FocusKind::Select => "select",
            FocusKind::Checkbox => "checkbox",
            FocusKind::Radio => "radio",
            FocusKind::Button => "button",
            FocusKind::Link => "link",
            FocusKind::Summary => "summary",
            FocusKind::Element => "element",
        }
    }
}

/// Keys the page handles (the browser maps platform keys and shortcuts to these).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageKey {
    Tab,
    Enter,
    Space,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// Alt+Down: open a drop-down.
    Open,
    SelectAll,
    Undo,
    Redo,
    Copy,
    Cut,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyMods {
    pub shift: bool,
    /// Word-wise caret movement (Ctrl, or Alt/Option on macOS).
    pub word: bool,
    /// Ctrl/Cmd+Home/End: to the start/end of the whole text.
    pub primary: bool,
    /// The key is held down, and this is not the first time it is told of.
    pub repeat: bool,
}

/// One row of a `<select>` drop-down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupItem {
    pub label: String,
    /// An `<optgroup>` label (not selectable).
    pub group: bool,
    pub enabled: bool,
    pub selected: bool,
    /// Index into the select's list of options (`None` for group labels).
    pub option: Option<usize>,
}

/// A drop-down the browser should show for a `<select>`.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectPopup {
    /// Path of child frame indices down to the select's document.
    pub frame_path: Vec<usize>,
    pub select: NodeId,
    /// The select's border box in top-level page coordinates (CSS px).
    pub rect: Rect,
    pub items: Vec<PopupItem>,
    pub multiple: bool,
}

/// The result of an interaction.
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    /// The page changed and needs a new render.
    pub repaint: bool,
    /// The page used the key (otherwise the browser applies its default, e.g. scrolling).
    pub consumed: bool,
    /// A form was submitted: the request and the frame path of the form's document.
    pub submit: Option<(FormSubmission, Vec<usize>)>,
    /// Enter on a focused link.
    pub follow: Option<LinkHit>,
    pub popup: Option<SelectPopup>,
    /// Text to put on the clipboard (Copy / Cut).
    pub copied: Option<String>,
    /// Tab moved past the last (true) or first (false) focusable element: focus leaves the page.
    pub focus_exit: Option<bool>,
}

impl Outcome {
    fn used() -> Self {
        Outcome { consumed: true, ..Default::default() }
    }

    fn changed() -> Self {
        Outcome { consumed: true, repaint: true, ..Default::default() }
    }
}

/// Per-document focus state.
#[derive(Clone, Debug, Default)]
pub struct FocusState {
    pub node: Option<NodeId>,
    /// The child frame holding focus (focus is then inside it).
    pub frame: Option<usize>,
    /// The editing model of a focused text control.
    pub(crate) editor: Option<TextField>,
    /// The browser window gives the page keyboard focus (the caret shows).
    pub(crate) window_focus: bool,
    /// The focused text control's value when it got focus (a change event fires on blur if
    /// it differs, HTML §4.10.5.5).
    pub(crate) edit_start: Option<String>,
}

/// The focus kind of an element if it is focusable (§6.6.2 "focusable area", for the elements
/// we support, plus other elements made focusable by `tabindex`).
pub fn focus_kind(doc: &Document, n: NodeId) -> Option<FocusKind> {
    let e = doc.element(n)?;
    if e.ns != bb_dom::Namespace::Html {
        return None;
    }
    let kind = match e.name.as_str() {
        "input" => match doc.input_type(n) {
            InputType::Hidden => return None,
            InputType::Checkbox => FocusKind::Checkbox,
            InputType::Radio => FocusKind::Radio,
            InputType::Submit | InputType::Reset | InputType::Button | InputType::Image | InputType::File => {
                FocusKind::Button
            }
            _ => FocusKind::Text,
        },
        "textarea" => FocusKind::TextArea,
        "select" => FocusKind::Select,
        "button" => FocusKind::Button,
        "a" | "area" if e.has_attr("href") => return Some(FocusKind::Link),
        "summary" => {
            let parent = doc.parent(n)?;
            let first = doc.children(parent).find(|&c| doc.is_html(c, "summary"));
            if doc.is_html(parent, "details") && first == Some(n) {
                FocusKind::Summary
            } else {
                return None;
            }
        }
        _ if doc.is_focusable(n) => FocusKind::Element,
        _ => return None,
    };
    if doc.is_disabled(n) {
        return None;
    }
    Some(kind)
}

/// §4.10.4 the labeled control of a `<label>`: the element its `for` names (if labelable),
/// else its first labelable descendant.
fn labeled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    doc.labeled_control(label)
}

impl Page {
    /// Input modality belongs to the whole top-level traversable, including other frames
    /// which a listener may focus. A modality change can restyle an already focused button.
    pub(crate) fn input_modality(&mut self, keyboard: bool) {
        let before = self.doc.focus_visible();
        self.doc.set_focus_modality(keyboard);
        if before != self.doc.focus_visible() {
            self.restyle();
            self.script_repaint = true;
        }
        for frame in &mut self.frames {
            frame.page.input_modality(keyboard);
        }
    }

    /// The focused element of the innermost focused document, its kind, and its rect in this
    /// page's coordinates.
    pub fn focused(&self) -> Option<(FocusKind, Rect)> {
        if let Some(i) = self.focus.frame {
            let f = self.frames.get(i)?;
            let (k, r) = f.page.focused()?;
            return Some((k, f.outward(r)));
        }
        let n = self.focus.node?;
        let kind = focus_kind(&self.doc, n)?;
        let rects = bb_layout::node_rects(&self.layout, &self.doc, n);
        let r = rects.iter().copied().reduce(|a, b| a.union(&b)).unwrap_or_default();
        Some((kind, r))
    }

    /// Whether the browser window gives the page keyboard focus (hides or shows the caret).
    /// Returns whether a repaint is needed.
    pub fn set_window_focus(&mut self, on: bool) -> bool {
        let mut changed = self.focus.window_focus != on;
        self.focus.window_focus = on;
        if !on {
            self.let_go_of_key();
        }
        for f in &mut self.frames {
            changed |= f.page.set_window_focus(on);
        }
        if changed {
            self.rebuild_display();
        }
        changed
    }

    /// Remove focus from everything (e.g. a click on nothing focusable).
    pub fn blur(&mut self) -> bool {
        let had = self.focus.node.is_some() || self.focus.frame.is_some();
        if let Some(i) = self.focus.frame.take() {
            self.in_frame(i, |p| p.blur());
        }
        let left = self.focus.node.take();
        self.focus.editor = None;
        self.let_go_of_key();
        if had {
            self.rebuild_display();
        }
        self.committed(left);
        if self.doc.focused().is_some() {
            if self.script.is_some() {
                self.with_window(|w| w.focus_changed(None));
            } else {
                self.doc.set_focused(None);
                self.restyle();
            }
        }
        had
    }

    /// A text control lost focus: `change` if its value changed since it got focus.
    fn committed(&mut self, left: Option<NodeId>) {
        let start = self.focus.edit_start.take();
        if let (Some(n), Some(start)) = (left, start) {
            if self.doc.control_value(n) != start {
                self.script_event("change", n, false);
            }
        }
    }

    /// Focus `n` in this document (no frame).
    pub fn focus_node(&mut self, n: Option<NodeId>) {
        let before = self.doc.focused();
        self.set_focus_state(n);
        // HTML §6.6.4: the DOM's focused element, with the focus events for scripts.
        if before != n {
            if self.script.is_some() {
                self.with_window(|w| w.focus_changed(n));
            } else {
                self.doc.set_focused(n);
                // `:focus` and `:focus-within` styles change.
                self.restyle();
            }
        }
        self.request_focus_scroll();
    }

    /// Focus `n` (or nothing) in the browser's own state (editor, caret) and the DOM, without
    /// focus events: for changes scripts made.
    pub(crate) fn focus_from_script(&mut self, n: Option<NodeId>) {
        self.set_focus_state(n);
        self.doc.set_focused(n);
        self.restyle();
    }

    pub(crate) fn apply_script_focus(&mut self, request: bb_webapi::focus::FocusRequest) {
        if let Some(index) = request.node.and_then(|n| self.frames.iter().position(|f| f.node == n)) {
            self.focus.node = request.node;
            self.focus.frame = Some(index);
            self.focus.editor = None;
        } else if self.focus.node != request.node || (request.node.is_none() && self.focus.frame.is_some()) {
            self.focus_from_script(request.node);
        }
        if !request.prevent_scroll {
            self.request_focus_scroll();
        }
    }

    fn request_focus_scroll(&mut self) {
        if let Some(n) = self.focus.node {
            self.reveal_node_in_elements(n, false);
        }
        self.focus_scroll = self.focus.node.and_then(|n| {
            bb_layout::node_rects(&self.layout, &self.doc, n).into_iter().reduce(|a, b| a.union(&b))
        });
    }

    fn set_focus_state(&mut self, n: Option<NodeId>) {
        if let Some(i) = self.focus.frame.take() {
            self.in_frame(i, |p| p.blur());
        }
        if self.focus.node != n || n.is_none() {
            self.focus.editor = n.filter(|&n| self.doc.is_text_control(n)).map(|n| {
                let value = self.doc.control_value(n);
                let mut ed = if self.doc.is_html(n, "textarea") {
                    TextField::new_multiline(&value)
                } else {
                    TextField::new(&value)
                };
                ed.max_chars = self.doc.attr(n, "maxlength").and_then(|m| m.trim().parse().ok());
                ed
            });
        }
        if self.held != n {
            self.let_go_of_key();
        }
        let left = self.focus.node.filter(|&o| Some(o) != n);
        let start = if left.is_some() { self.focus.edit_start.take() } else { None };
        if self.focus.node != n {
            self.focus.edit_start =
                n.filter(|&n| self.doc.is_text_control(n)).map(|n| self.doc.control_value(n));
        }
        self.focus.node = n;
        self.rebuild_display();
        if let (Some(o), Some(start)) = (left, start) {
            if self.doc.control_value(o) != start {
                self.script_event("change", o, false);
            }
        }
    }

    /// The edit view (caret, selection) of the focused text control, for layout to paint.
    pub(crate) fn edit_view(&self) -> Option<(NodeId, bb_layout::tree::EditView)> {
        let n = self.focus.node?;
        let ed = self.focus.editor.as_ref()?;
        Some((
            n,
            bb_layout::tree::EditView {
                text: ed.text.clone(),
                caret: ed.caret,
                selection: ed.selection(),
                caret_visible: self.focus.window_focus,
            },
        ))
    }

    /// What the focus ring goes around: rects as they were laid out, and where those are.
    pub(crate) fn focus_ring(&self) -> Vec<(bb_layout::Place, Rect)> {
        if !self.focus.window_focus || !self.doc.focus_visible() {
            return Vec::new();
        }
        match self.focus.node {
            Some(n) if focus_kind(&self.doc, n).is_some() => {
                bb_layout::node_areas(&self.layout, &self.doc, n)
            }
            _ => Vec::new(),
        }
    }

    /// Store the editor's text as the control's value and repaint the control.
    fn commit_editor(&mut self) {
        let (Some(n), Some(ed)) = (self.focus.node, self.focus.editor.as_ref()) else { return };
        let text = ed.text.clone();
        // The control keeps its size, so only its box is refreshed (in `rebuild_display`).
        self.doc.set_control_value(n, &text);
        // A user edit: maxlength/minlength apply now (§4.10.5.3.3).
        self.doc.mark_user_edited(n, true);
        self.rebuild_display();
    }

    // ----- mouse -----

    /// The user clicks at a page point: the mouse goes there, the primary button is pressed and let
    /// go of, and what the page leaves to the browser is done.
    pub fn click(&mut self, x: f32, y: f32) -> Outcome {
        let mut out = if self.script_click(x, y) { self.activate_at(x, y) } else { Outcome::default() };
        out.repaint |= self.script_repaint;
        out
    }

    /// The nearest thing around a page point (of this page itself) that a click there is for: a
    /// control, a label, a summary, or a disabled control, which swallows it.
    fn control_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let mut cur = bb_layout::hit_test(&self.layout, &self.doc, x, y).node;
        while let Some(n) = cur {
            if let Some(delegate) = self.doc.focus_target(n).filter(|&t| t != n && self.rendered(t)) {
                return Some(delegate);
            }
            if focus_kind(&self.doc, n).is_some_and(|k| k != FocusKind::Link)
                || self.doc.is_html(n, "label")
                || (self.doc.is_disabled(n) && !self.doc.is_html(n, "fieldset"))
            {
                return Some(n);
            }
            cur = self.doc.flat_parent(n);
        }
        None
    }

    /// Give the focus to what a button is pressed over, or take it away (HTML §6.6.2 "click
    /// focusable"), with the caret there. Returns whether the page looks different.
    pub(crate) fn focus_at(&mut self, x: f32, y: f32) -> bool {
        if let Some((i, lx, ly)) = self.frame_at(x, y) {
            let container = self.frames[i].node;
            let mut changed = self.focus.frame != Some(i);
            if changed {
                self.focus_node(Some(container));
                self.focus_scroll = None;
            }
            let Some(i) = self.frames.iter().position(|f| f.node == container) else { return changed };
            self.focus.frame = Some(i);
            changed |= self.in_frame(i, |p| p.focus_at(lx, ly));
            return changed;
        }
        let at = self.control_at(x, y);
        let label = at.filter(|&n| self.doc.is_html(n, "label"));
        if self.focus.node.is_some() && label.and_then(|l| labeled_control(&self.doc, l)) == self.focus.node {
            return false; // (The click will be for what has it.)
        }
        let Some(el) = at.filter(|&n| focus_kind(&self.doc, n).is_some()) else { return self.blur() };
        if self.focus.node != Some(el) {
            self.focus_node(Some(el));
            // What the user clicks shows already (and its scripts may have gone elsewhere).
            self.focus_scroll = None;
        }
        if let Some(off) = bb_layout::paint::text_control_offset_at(&self.layout, el, x, y) {
            if let Some(ed) = self.focus.editor.as_mut().filter(|_| self.focus.node == Some(el)) {
                ed.move_caret(off, false);
            }
        }
        self.rebuild_display();
        true
    }

    /// What a primary click at a page point does, after `release` has told the page of it and the
    /// page left it to the browser. In a page with scripts, the click's activation behavior is
    /// bb-webapi's (`bb_webapi::activation`), and this is only the rest of it, and drop-down lists.
    /// Links to follow and form submissions are reported in the outcome.
    pub fn activate_at(&mut self, x: f32, y: f32) -> Outcome {
        if let Some((window, act)) = self.clicked.take() {
            return self.path_to(&window).map_or_else(Outcome::default, |path| self.act_in(&path, act));
        }
        if let Some((i, lx, ly)) = self.frame_at(x, y) {
            return self.outcome_in_frame(i, |p| p.activate_at(lx, ly));
        }
        if self.script.is_some() {
            let select = self.control_at(x, y).filter(|&n| {
                // (Not if the page kept the press from giving it the focus.)
                focus_kind(&self.doc, n) == Some(FocusKind::Select) && self.focus.node == Some(n)
            });
            let Some(select) = select else { return Outcome::default() };
            return Outcome { popup: self.select_popup(select), ..Outcome::used() };
        }
        if let Some(follow) = self.link_hit_at(x, y) {
            return Outcome { follow: Some(follow), ..Outcome::used() };
        }
        let Some(mut el) = self.control_at(x, y) else { return Outcome::default() };
        if self.doc.is_html(el, "label") {
            el = match labeled_control(&self.doc, el) {
                Some(c) if focus_kind(&self.doc, c).is_some() => c,
                _ => return Outcome::default(),
            };
            if self.focus.node != Some(el) {
                self.focus_node(Some(el));
                self.focus_scroll = None;
            }
        }
        let kind = focus_kind(&self.doc, el);
        if kind.is_none() {
            return Outcome::used(); // (It is disabled.)
        }
        let mut out = Outcome::changed();
        match kind {
            Some(FocusKind::Checkbox) => {
                let c = self.doc.checkedness(el);
                self.doc.set_checkedness(el, !c);
                self.relayout_styles_ready();
            }
            Some(FocusKind::Radio) => {
                if !self.doc.checkedness(el) {
                    self.doc.set_checkedness(el, true);
                    self.relayout_styles_ready();
                }
            }
            Some(FocusKind::Select) if self.focus.node == Some(el) => out.popup = self.select_popup(el),
            Some(FocusKind::Button) => {
                // The click point inside an image button, for its x/y entries.
                let point = if self.doc.input_type(el) == InputType::Image {
                    let at = self.layout.point_in(el, x, y);
                    at.map(|(x, y)| (x.max(0.0) as i32, y.max(0.0) as i32))
                } else {
                    None
                };
                out.submit = self.activate_button(el, point).map(|s| (s, Vec::new()));
            }
            Some(FocusKind::Summary) => {
                self.toggle_details(el);
            }
            _ => {}
        }
        out
    }

    /// What `f` does in frame `i`, as an outcome of this page.
    fn outcome_in_frame(&mut self, i: usize, f: impl FnOnce(&mut Page) -> Outcome) -> Outcome {
        let Some(container) = self.frames.get(i).map(|f| f.node) else { return Outcome::default() };
        let mut out = self.in_frame(i, f);
        // (Its scripts may have taken frames away.)
        let Some(i) = self.frames.iter().position(|f| f.node == container) else {
            return Outcome::default();
        };
        if let Some((_, path)) = out.submit.as_mut() {
            path.insert(0, i);
        }
        if let Some(link) = out.follow.as_mut() {
            link.frame_path.insert(0, i);
        }
        if let Some(p) = out.popup.as_mut() {
            p.frame_path.insert(0, i);
            p.rect = self.frames[i].outward(p.rect);
        }
        out
    }

    /// Do what the user's click in the frame at `path` left to the browser.
    fn act_in(&mut self, path: &[usize], act: UserAct) -> Outcome {
        if let Some((&i, rest)) = path.split_first() {
            return self.outcome_in_frame(i, |p| p.act_in(rest, act));
        }
        match act {
            UserAct::Link(n) if n.index() < self.doc.len() => {
                Outcome { follow: self.link_hit_for(n), ..Outcome::used() }
            }
            UserAct::Link(_) => Outcome::used(),
            UserAct::Submit(s) => Outcome { submit: Some(((*s).into(), Vec::new())), ..Outcome::used() },
            UserAct::Choose(n) => {
                // (Not if a listener gave the focus to something else.)
                let here = self.focus.node == Some(n) && n.index() < self.doc.len();
                Outcome { popup: here.then(|| self.select_popup(n)).flatten(), ..Outcome::used() }
            }
            UserAct::Invalid(n) => {
                self.report_invalid(n);
                Outcome::changed()
            }
        }
    }

    /// The user clicks `n`, which has the focus, with a key.
    fn key_click(&mut self, n: NodeId, m: KeyMods) -> Outcome {
        if self.script.is_some() {
            let keys = Keys { shift: m.shift, ctrl: m.primary || m.word, ..Keys::default() };
            let mut act = None;
            self.with_window(|w| act = w.key_click(n, keys));
            return act.map_or_else(Outcome::used, |act| self.act_in(&[], act));
        }
        match focus_kind(&self.doc, n) {
            Some(FocusKind::Checkbox) => {
                let c = self.doc.checkedness(n);
                self.doc.set_checkedness(n, !c);
                self.relayout_styles_ready();
            }
            Some(FocusKind::Radio) if !self.doc.checkedness(n) => {
                self.doc.set_checkedness(n, true);
                self.relayout_styles_ready();
            }
            Some(FocusKind::Button) => {
                let submit = self.activate_button(n, None).map(|s| (s, Vec::new()));
                return Outcome { submit, ..Outcome::changed() };
            }
            Some(FocusKind::Link) => return Outcome { follow: self.link_hit_for(n), ..Outcome::used() },
            Some(FocusKind::Summary) => self.toggle_details(n),
            _ => {}
        }
        Outcome::changed()
    }

    /// The details element of a summary toggles `open`, in a page without scripts.
    fn toggle_details(&mut self, summary: NodeId) {
        if let Some(details) = self.details_for_summary(summary) {
            let open = self.doc.attr(details, "open").is_some();
            if open {
                self.doc.remove_attr(details, "open");
            } else {
                self.doc.set_attr(details, "open", "");
            }
            // `details[open]` selectors and the hidden contents change.
            self.restyle();
        }
    }

    /// A button's activation behaviour in a page without scripts: submit or reset its form owner.
    fn activate_button(&mut self, el: NodeId, point: Option<(i32, i32)>) -> Option<FormSubmission> {
        let form = self.doc.form_owner(el)?;
        if forms::is_submit_button(&self.doc, el) {
            return self.submit_form(form, Some(el), point);
        }
        if forms::is_reset_button(&self.doc, el) {
            self.doc.reset_form(form);
            if let Some(ed) = self.focus.editor.as_mut() {
                if let Some(n) = self.focus.node {
                    ed.set_text(&self.doc.control_value(n));
                }
            }
            self.relayout_styles_ready();
        }
        None
    }

    /// §4.10.21.3 submit in a page without scripts, after "interactively validate the constraints" (§4.10.21.2; unless
    /// `novalidate` / `formnovalidate`): with an invalid control, the first one gets focus and its
    /// message is reported instead.
    fn submit_form(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
        point: Option<(i32, i32)>,
    ) -> Option<FormSubmission> {
        // §4.10.21.3 step 4: the sandboxed forms browsing context flag.
        if self.sandbox() & bb_webapi::sandbox::FORMS != 0 {
            log::info!("the sandbox of {} blocked a form submission", self.url);
            return None;
        }
        let novalidate = self.doc.attr(form, "novalidate").is_some()
            || submitter.is_some_and(|s| self.doc.attr(s, "formnovalidate").is_some());
        if !novalidate {
            let invalid = self
                .doc
                .form_controls(form)
                .into_iter()
                .find(|&c| self.doc.is_validation_candidate(c) && !self.doc.is_valid_control(c));
            if let Some(bad) = invalid {
                self.report_invalid(bad);
                return None;
            }
        }
        forms::submission(&self.doc, form, submitter, point, &self.url, &self.link_base(), self.encoding)
    }

    /// Control `bad` gets the focus, and its message is to be shown at it.
    fn report_invalid(&mut self, bad: NodeId) {
        if bad.index() >= self.doc.len() {
            return;
        }
        self.focus_node(Some(bad));
        let msg = self.doc.validation_message(bad);
        let rects = bb_layout::node_rects(&self.layout, &self.doc, bad);
        if let Some(r) = rects.into_iter().reduce(|a, b| a.union(&b)) {
            self.validation_report = Some((r, msg));
        }
    }

    /// §4.10.21.2 implicit submission: Enter in `control`.
    fn implicit_submission(&mut self, control: NodeId) -> Outcome {
        if self.script.is_some() {
            // What was typed is committed first, as in other engines.
            if self.focus.edit_start.is_some() {
                self.committed(Some(control));
                self.focus.edit_start = Some(self.doc.control_value(control));
            }
            let mut act = None;
            self.with_window(|w| act = w.implicit_submission(control));
            return act.map_or_else(Outcome::used, |act| self.act_in(&[], act));
        }
        let of = bb_webapi::form_submission::implicit(&self.doc, control);
        let submit = of.and_then(|(form, button)| self.submit_form(form, button, None));
        Outcome { submit: submit.map(|s| (s, Vec::new())), ..Outcome::changed() }
    }

    // ----- selects -----

    fn select_popup(&self, select: NodeId) -> Option<SelectPopup> {
        let doc = &self.doc;
        let options = doc.list_of_options(select);
        let mut items = Vec::new();
        let mut last_group = None;
        for (i, &o) in options.iter().enumerate() {
            let group = doc.parent(o).filter(|&p| doc.is_html(p, "optgroup"));
            if group.is_some() && group != last_group {
                let g = group.unwrap_or(o);
                items.push(PopupItem {
                    label: doc.attr(g, "label").unwrap_or("").to_string(),
                    group: true,
                    enabled: false,
                    selected: false,
                    option: None,
                });
            }
            last_group = group;
            items.push(PopupItem {
                label: forms::option_label(doc, o),
                group: false,
                enabled: !doc.option_disabled(o),
                selected: doc.option_selectedness(o),
                option: Some(i),
            });
        }
        let rect = bb_layout::node_rects(&self.layout, doc, select).first().copied()?;
        Some(SelectPopup {
            frame_path: Vec::new(),
            select,
            rect,
            items,
            multiple: doc.attr(select, "multiple").is_some(),
        })
    }

    /// The user picked option `index` of `select` in the document at `frame_path`.
    pub fn choose_option(&mut self, frame_path: &[usize], select: NodeId, index: usize) -> bool {
        if let Some((&first, rest)) = frame_path.split_first() {
            return if first < self.frames.len() {
                self.in_frame(first, |p| p.choose_option(rest, select, index))
            } else {
                false
            };
        }
        let Some(&option) = self.doc.list_of_options(select).get(index) else { return false };
        if self.doc.is_disabled(select) || !self.doc.user_select_option(select, option) {
            return false;
        }
        self.relayout_styles_ready();
        self.script_changed(select);
        true
    }

    /// Up/Down/Home/End on a focused single select change its selection directly.
    fn step_select(&mut self, select: NodeId, key: PageKey) -> bool {
        if self.doc.attr(select, "multiple").is_some() {
            return false;
        }
        let options = self.doc.list_of_options(select);
        let enabled: Vec<usize> =
            (0..options.len()).filter(|&i| !self.doc.option_disabled(options[i])).collect();
        let cur = options.iter().position(|&o| self.doc.option_selectedness(o));
        let next = match key {
            PageKey::Up | PageKey::Left => cur.and_then(|c| enabled.iter().rev().find(|&&i| i < c).copied()),
            PageKey::Down | PageKey::Right => match cur {
                Some(c) => enabled.iter().find(|&&i| i > c).copied(),
                None => enabled.first().copied(),
            },
            PageKey::Home => enabled.first().copied(),
            PageKey::End => enabled.last().copied(),
            _ => None,
        };
        match next {
            Some(i) if Some(i) != cur => self.choose_option(&[], select, i),
            _ => false,
        }
    }

    // ----- keyboard -----

    /// Typed text (an IME commit or a printable key) goes to the focused text control.
    pub fn insert_text(&mut self, text: &str) -> Outcome {
        if let Some(i) = self.focus.frame {
            return self.in_frame(i, |p| p.insert_text(text));
        }
        let Some(n) = self.focus.node else { return Outcome::default() };
        if self.focus.editor.is_none() {
            // A space on a button, checkbox etc. is a key, not text.
            return if text == " " {
                self.key(PageKey::Space, KeyMods::default())
            } else {
                Outcome::default()
            };
        }
        if self.doc.attr(n, "readonly").is_some() {
            return Outcome::used();
        }
        if let Some(ed) = self.focus.editor.as_mut() {
            ed.insert(text);
        }
        self.commit_editor();
        Outcome::changed()
    }

    /// A key is pressed and let go of while the page has focus.
    pub fn key(&mut self, key: PageKey, m: KeyMods) -> Outcome {
        let down = self.key_down(key, m);
        let up = self.key_up(key, m, true);
        if up.consumed {
            up
        } else {
            down
        }
    }

    /// A key is let go of, which the page has heard of; `go`: it left what that does to the browser.
    /// Space clicks what it was pressed on (HTML leaves the keys to platforms: this is what other
    /// browsers do).
    pub fn key_up(&mut self, key: PageKey, m: KeyMods, go: bool) -> Outcome {
        if let Some(i) = self.focus.frame {
            return self.outcome_in_frame(i, |p| p.key_up(key, m, go));
        }
        let Some(n) = self.held.filter(|_| key == PageKey::Space) else { return Outcome::default() };
        self.let_go_of_key();
        if go && self.focus.node == Some(n) {
            self.key_click(n, m)
        } else {
            Outcome::used()
        }
    }

    /// The Space key is held on `n`, which is `:active` meanwhile.
    fn hold(&mut self, n: NodeId) -> Outcome {
        if self.held != Some(n) {
            self.set_held(Some(n));
        }
        Outcome::used()
    }

    /// Whatever Space is held on won't be clicked.
    fn let_go_of_key(&mut self) {
        if self.held.is_some() {
            self.set_held(None);
        }
    }

    /// A key is pressed while the page has focus (what Space does to buttons and the like comes with
    /// `key_up`).
    pub fn key_down(&mut self, key: PageKey, m: KeyMods) -> Outcome {
        if key == PageKey::Tab {
            self.unpress();
        }
        self.input_modality(true);
        if let Some(i) = self.focus.frame {
            let Some(container) = self.frames.get(i).map(|f| f.node) else {
                self.focus.frame = None;
                return Outcome::default();
            };
            let out = self.outcome_in_frame(i, |p| p.key_down(key, m));
            // Tab past the frame's last element continues in this document.
            if key == PageKey::Tab && out.focus_exit.is_some() {
                let i = self.frames.iter().position(|f| f.node == container);
                return i.map_or_else(Outcome::default, |i| self.tab_from_frame(i, !m.shift));
            }
            return out;
        }
        if key == PageKey::Tab {
            return self.tab(!m.shift);
        }
        let Some(n) = self.focus.node else { return Outcome::default() };
        let Some(kind) = focus_kind(&self.doc, n) else { return Outcome::default() };
        match kind {
            FocusKind::Text | FocusKind::TextArea => self.edit_key(n, kind, key, m),
            FocusKind::Select => match key {
                PageKey::Space | PageKey::Enter | PageKey::Open => {
                    Outcome { popup: self.select_popup(n), ..Outcome::used() }
                }
                PageKey::Up
                | PageKey::Down
                | PageKey::Home
                | PageKey::End
                | PageKey::Left
                | PageKey::Right => Outcome { repaint: self.step_select(n, key), ..Outcome::used() },
                _ => Outcome::default(),
            },
            FocusKind::Checkbox | FocusKind::Radio | FocusKind::Button | FocusKind::Summary
                if key == PageKey::Space =>
            {
                self.hold(n)
            }
            FocusKind::Checkbox | FocusKind::Radio if key == PageKey::Enter => self.implicit_submission(n),
            FocusKind::Radio => match key {
                // Arrows move to and check the next/previous radio in the group.
                PageKey::Up | PageKey::Down | PageKey::Left | PageKey::Right => {
                    let group: Vec<NodeId> = self
                        .doc
                        .radio_group(n)
                        .into_iter()
                        .filter(|&r| focus_kind(&self.doc, r).is_some())
                        .collect();
                    let Some(i) = group.iter().position(|&r| r == n) else { return Outcome::used() };
                    let len = group.len();
                    let j = if matches!(key, PageKey::Up | PageKey::Left) {
                        (i + len - 1) % len
                    } else {
                        (i + 1) % len
                    };
                    let r = group[j];
                    self.focus_node(Some(r));
                    // (A listener may have given the focus to something else.)
                    if r.index() < self.doc.len() {
                        return Outcome { repaint: true, ..self.key_click(r, m) };
                    }
                    Outcome::changed()
                }
                _ => Outcome::default(),
            },
            FocusKind::Button | FocusKind::Link | FocusKind::Summary if key == PageKey::Enter => {
                self.key_click(n, m)
            }
            _ => Outcome::default(),
        }
    }

    fn link_hit_for(&self, link: NodeId) -> Option<LinkHit> {
        if self.download_blocked(link) {
            return None;
        }
        let href = self.doc.attr(link, "href")?;
        let url = self.link_base().join(href.trim()).ok()?;
        let target = self
            .doc
            .attr(link, "target")
            .or_else(|| self.doc.elements_by_tag("base").into_iter().find_map(|b| self.doc.attr(b, "target")))
            .unwrap_or("")
            .trim()
            .to_string();
        let source = crate::forms::NavSource { element: Some(link), entries: None };
        Some(LinkHit { url, target, frame_path: Vec::new(), post: None, source })
    }

    fn edit_key(&mut self, n: NodeId, kind: FocusKind, key: PageKey, m: KeyMods) -> Outcome {
        let readonly = self.doc.attr(n, "readonly").is_some();
        let multiline = kind == FocusKind::TextArea;
        let Some(ed) = self.focus.editor.as_mut() else { return Outcome::default() };
        let before = (ed.text.clone(), ed.caret, ed.selection());
        let mut out = Outcome::used();
        match key {
            PageKey::Left => ed.left(m.word, m.shift),
            PageKey::Right => ed.right(m.word, m.shift),
            PageKey::Home if m.primary => ed.text_start(m.shift),
            PageKey::End if m.primary => ed.text_end(m.shift),
            PageKey::Home => ed.home(m.shift),
            PageKey::End => ed.end(m.shift),
            PageKey::Up if multiline => ed.up(m.shift),
            PageKey::Down if multiline => ed.down(m.shift),
            PageKey::SelectAll => ed.select_all(),
            PageKey::Copy => out.copied = ed.selected_text().map(str::to_string),
            PageKey::Cut => {
                out.copied = ed.selected_text().map(str::to_string);
                if out.copied.is_some() && !readonly {
                    ed.backspace();
                }
            }
            PageKey::Backspace if !readonly => ed.backspace(),
            PageKey::Delete if !readonly => ed.delete(),
            PageKey::Undo if !readonly => ed.undo(),
            PageKey::Redo if !readonly => ed.redo(),
            PageKey::Enter if multiline => {
                if !readonly {
                    ed.insert("\n");
                }
            }
            PageKey::Enter => return self.implicit_submission(n),
            // Space arrives as text; Escape, Up/Down in single-line fields etc. aren't used.
            PageKey::Backspace | PageKey::Delete | PageKey::Undo | PageKey::Redo => {}
            _ => return Outcome::default(),
        }
        let after = (ed.text.clone(), ed.caret, ed.selection());
        if after.0 != before.0 {
            self.commit_editor();
            out.repaint = true;
        } else if after != before {
            self.rebuild_display();
            out.repaint = true;
        }
        out
    }

    // ----- sequential focus navigation (§6.6.3) -----

    /// Whether `n` is rendered (no `display: none` on it or an ancestor, and visible).
    fn rendered(&self, n: NodeId) -> bool {
        let Some(s) = self.styles.get(n) else { return false };
        if s.display == bb_style::Display::None || s.visibility != bb_style::Visibility::Visible {
            return false;
        }
        if self.doc.is_inert(n) {
            return false;
        }
        let mut cur = Some(n);
        while let Some(a) = cur {
            if self.styles.get(a).is_some_and(|s| s.display == bb_style::Display::None) {
                return false;
            }
            cur = self.doc.flat_parent(a);
        }
        !bb_layout::node_rects(&self.layout, &self.doc, n).is_empty()
    }

    /// HTML §6.6.3 "flattened tabindex-ordered focus navigation scope": positive tabindex
    /// values sort within a scope, not across its shadow hosts or slots. Expand each owner's
    /// scope at its own position, using assigned nodes (or fallback) for slots.
    fn focus_order(&self) -> Vec<Result<NodeId, usize>> {
        let d = &self.doc;
        let owner = |n| d.shadow_root(n).is_some() || (d.is_slot(n) && d.containing_shadow_root(n).is_some());
        let scope = |root| {
            let mut entries = Vec::new();
            let mut stack = d.flat_children(root);
            stack.reverse();
            while let Some(n) = stack.pop() {
                if owner(n) || d.is_focusable(n) || self.frames.iter().any(|f| f.node == n) {
                    if !d.tabindex(n).is_some_and(|t| t < 0) {
                        entries.push(n);
                    }
                }
                if !owner(n) {
                    stack.extend(d.flat_children(n).into_iter().rev());
                }
            }
            entries.sort_by_key(|&n| d.tabindex(n).filter(|&t| t > 0).unwrap_or(i64::MAX));
            entries
        };
        let mut out = Vec::new();
        let mut stack: Vec<_> = scope(Document::ROOT).into_iter().rev().collect();
        while let Some(n) = stack.pop() {
            if let Some(i) = self.frames.iter().position(|f| f.node == n) {
                if self.rendered(n) || self.frameset.is_some() {
                    out.push(Err(i));
                }
            } else {
                let delegates =
                    d.shadow_root(n).and_then(|r| d.shadow_info(r)).is_some_and(|i| i.delegates_focus);
                if !delegates && d.is_focusable(n) && self.rendered(n) {
                    out.push(Ok(n));
                }
                if owner(n) {
                    stack.extend(scope(n).into_iter().rev());
                }
            }
        }
        out
    }

    /// Move focus to the next (or previous) element, entering child frames.
    fn tab(&mut self, forward: bool) -> Outcome {
        let order = self.focus_order();
        let cur = self.focus.node.and_then(|n| order.iter().position(|e| *e == Ok(n)));
        let first = match (cur, self.focus.node, self.doc.focus_start()) {
            // HTML §6.6.3: on from what a fragment last named.
            (None, None, Some(start)) => {
                let mut tree = vec![Document::ROOT];
                let mut places = HashMap::new();
                while let Some(n) = tree.pop() {
                    places.insert(n, places.len());
                    tree.extend(self.doc.flat_children(n).into_iter().rev());
                }
                let place = |e: &Result<NodeId, usize>| {
                    let n = e.or_else(|i| self.frames.get(i).map(|f| f.node).ok_or(())).ok()?;
                    places.get(&n).copied()
                };
                let from = places.get(&start).copied();
                match forward {
                    true => order.iter().position(|e| place(e) > from).unwrap_or(order.len()),
                    false => order.iter().rposition(|e| place(e) < from).unwrap_or(usize::MAX),
                }
            }
            _ => next_in(cur, order.len(), forward),
        };
        self.tab_from(order, first, forward)
    }

    fn tab_from_frame(&mut self, frame: usize, forward: bool) -> Outcome {
        let order = self.focus_order();
        let cur = order.iter().position(|e| *e == Err(frame));
        if frame < self.frames.len() {
            self.in_frame(frame, |p| p.blur());
        }
        self.focus.frame = None;
        let first = next_in(cur, order.len(), forward);
        self.tab_from(order, first, forward)
    }

    /// Focus the first area from `order[idx]` on (or back) that takes it.
    fn tab_from(&mut self, order: Vec<Result<NodeId, usize>>, mut idx: usize, forward: bool) -> Outcome {
        let len = order.len();
        while idx < len {
            match order[idx] {
                Ok(n) => {
                    self.focus_node(Some(n));
                    if let Some(ed) = self.focus.editor.as_mut() {
                        ed.select_all();
                    }
                    self.rebuild_display();
                    return Outcome::changed();
                }
                Err(i) => {
                    // Into the frame: its first (or last) element.
                    self.focus_node(Some(self.frames[i].node));
                    self.focus.frame = Some(i);
                    let out = self.in_frame(i, |p| p.tab(forward));
                    if out.focus_exit.is_none() {
                        self.rebuild_display();
                        return out;
                    }
                    self.focus.frame = None;
                }
            }
            idx = if forward { idx + 1 } else { idx.wrapping_sub(1) };
        }
        let had = self.blur();
        Outcome { consumed: true, repaint: had, focus_exit: Some(forward), ..Default::default() }
    }
}

/// The index after (or before) `cur` among `len`; out of range past either end.
fn next_in(cur: Option<usize>, len: usize, forward: bool) -> usize {
    match (cur, forward) {
        (Some(c), true) => c + 1,
        (Some(c), false) => c.wrapping_sub(1),
        (None, true) => 0,
        (None, false) => len.wrapping_sub(1),
    }
}
