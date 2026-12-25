//! Form control state (HTML §4.10): the value and checkedness of `<input>` and `<textarea>`
//! elements, radio button groups, form owners, the disabled state, and form reset.
//!
//! Like option selectedness (`select.rs`), a control's current value and checkedness are DOM
//! state, not attributes: until the user (or, later, script) changes them, the *dirty value
//! flag* / *dirty checkedness flag* is false and they follow the `value` / `checked` content
//! attributes (or a textarea's child text).

use crate::{Document, NodeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Debug, Default)]
pub(crate) struct FormState {
    /// Current values whose dirty value flag is true (inputs: the value; textareas: the raw
    /// value, newlines normalized to LF).
    values: HashMap<NodeId, String>,
    /// Checkedness whose dirty checkedness flag is true.
    checked: HashMap<NodeId, bool>,
    files: HashMap<NodeId, FileSelection>,
    /// Form owners set by the parser's form element pointer (§13.2.6.1).
    parser_owner: HashMap<NodeId, NodeId>,
    /// Form-associated custom elements (§4.13.7) and their submission values.
    face: HashMap<NodeId, FaceSubmission>,
    /// Custom validity error messages (§4.10.21.3 setCustomValidity).
    pub(crate) custom_validity: HashMap<NodeId, String>,
    /// Controls whose value was last changed by a user edit.
    pub(crate) user_edited: std::collections::HashSet<NodeId>,
    /// Inputs whose indeterminate IDL attribute is true (HTML §4.10.5.4).
    indeterminate: std::collections::HashSet<NodeId>,
    /// Text controls' selections (HTML §4.10.18.4): start, end (UTF-16 offsets into the
    /// API value) and direction (0 none, 1 forward, 2 backward). Absent: (0, 0, none).
    selection: HashMap<NodeId, (u32, u32, u8)>,
}

impl Clone for FormState {
    fn clone(&self) -> Self {
        Self {
            values: self.values.clone(),
            checked: self.checked.clone(),
            files: self
                .files
                .iter()
                .map(|(node, files)| (*node, Rc::new(RefCell::new(files.borrow().clone()))))
                .collect(),
            parser_owner: self.parser_owner.clone(),
            face: self.face.clone(),
            custom_validity: self.custom_validity.clone(),
            user_edited: self.user_edited.clone(),
            indeterminate: self.indeterminate.clone(),
            selection: self.selection.clone(),
        }
    }
}

/// An actual selected file's data, shared by script bindings, native controls and
/// form submission. Callers provide a filename and bytes, not an OS path to open.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectedFile {
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub last_modified: f64,
}

/// A live file selection can be shared by a drag data store and input elements.
/// It contains native file data only, never garbage-collected script references.
pub type FileSelection = Rc<RefCell<SelectedFiles>>;

#[derive(Clone, Debug, Default)]
pub struct SelectedFiles {
    files: Vec<SelectedFile>,
    revision: u64,
}

impl SelectedFiles {
    pub fn files(&self) -> &[SelectedFile] {
        &self.files
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn replace(&mut self, files: Vec<SelectedFile>) {
        self.files = files;
        self.revision = self.revision.wrapping_add(1);
    }
}

/// A form-associated custom element's submission value (HTML §4.13.7.4 setFormValue).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FaceSubmission {
    /// null: nothing is submitted.
    #[default]
    None,
    /// A string or a File, submitted under the element's `name`.
    Value(crate::form_data::EntryValue),
    /// A FormData's entries, submitted as they are.
    Entries(Vec<(String, crate::form_data::EntryValue)>),
}

/// An `<input>`'s `type` state (§4.10.5.1), keyword lowercased; unknown and missing values are
/// the Text state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputType {
    Hidden,
    Text,
    Search,
    Tel,
    Url,
    Email,
    Password,
    Date,
    Month,
    Week,
    Time,
    DateTimeLocal,
    Number,
    Range,
    Color,
    Checkbox,
    Radio,
    File,
    Submit,
    Image,
    Reset,
    Button,
}

impl InputType {
    pub fn parse(s: Option<&str>) -> InputType {
        match s.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("hidden") => InputType::Hidden,
            Some("search") => InputType::Search,
            Some("tel") => InputType::Tel,
            Some("url") => InputType::Url,
            Some("email") => InputType::Email,
            Some("password") => InputType::Password,
            Some("date") => InputType::Date,
            Some("month") => InputType::Month,
            Some("week") => InputType::Week,
            Some("time") => InputType::Time,
            Some("datetime-local") => InputType::DateTimeLocal,
            Some("number") => InputType::Number,
            Some("range") => InputType::Range,
            Some("color") => InputType::Color,
            Some("checkbox") => InputType::Checkbox,
            Some("radio") => InputType::Radio,
            Some("file") => InputType::File,
            Some("submit") => InputType::Submit,
            Some("image") => InputType::Image,
            Some("reset") => InputType::Reset,
            Some("button") => InputType::Button,
            _ => InputType::Text,
        }
    }

    /// The type's keyword (the `type` IDL attribute; the form data set's type for `_charset_`).
    pub fn keyword(self) -> &'static str {
        match self {
            InputType::Hidden => "hidden",
            InputType::Text => "text",
            InputType::Search => "search",
            InputType::Tel => "tel",
            InputType::Url => "url",
            InputType::Email => "email",
            InputType::Password => "password",
            InputType::Date => "date",
            InputType::Month => "month",
            InputType::Week => "week",
            InputType::Time => "time",
            InputType::DateTimeLocal => "datetime-local",
            InputType::Number => "number",
            InputType::Range => "range",
            InputType::Color => "color",
            InputType::Checkbox => "checkbox",
            InputType::Radio => "radio",
            InputType::File => "file",
            InputType::Submit => "submit",
            InputType::Image => "image",
            InputType::Reset => "reset",
            InputType::Button => "button",
        }
    }

    /// Types whose value the user edits as text. Date, time, number, range and color pickers
    /// aren't implemented; they are edited as text fields, and their values are sanitized.
    pub fn is_text_entry(self) -> bool {
        matches!(
            self,
            InputType::Text
                | InputType::Search
                | InputType::Tel
                | InputType::Url
                | InputType::Email
                | InputType::Password
                | InputType::Date
                | InputType::Month
                | InputType::Week
                | InputType::Time
                | InputType::DateTimeLocal
                | InputType::Number
                | InputType::Range
                | InputType::Color
        )
    }

    /// The "value" mode (§4.10.5.4): the value is the current value, not the `value` attribute.
    pub fn value_mode_is_value(self) -> bool {
        self.is_text_entry()
    }
}

/// §4.10.2: elements that can be form-associated ("form-associated elements"), besides
/// form-associated custom elements ([`Document::is_form_associated_custom`]).
pub const FORM_ASSOCIATED: &[&str] =
    &["button", "fieldset", "input", "object", "output", "select", "textarea", "img"];

/// §4.10.2 "listed elements": form-associated elements that have a `form` attribute and are in
/// `form.elements`.
pub const LISTED: &[&str] = &["button", "fieldset", "input", "object", "output", "select", "textarea"];

fn is_ascii_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r')
}

fn strip_newlines(s: &str) -> String {
    s.chars().filter(|&c| c != '\n' && c != '\r').collect()
}

/// §2.3.4.3 "valid floating-point number" (a simplified check: optional "-", digits with an
/// optional fraction, optional exponent; no leading "+", no "." without digits after it).
pub(crate) fn is_valid_float(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i += 1;
    }
    let start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - start;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let f = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == f {
            return false;
        }
    } else if int_digits == 0 {
        return false;
    }
    if int_digits == 0 && b.get(start) != Some(&b'.') {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
            i += 1;
        }
        let e = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == e {
            return false;
        }
    }
    i == b.len()
}

/// §4.10.5.1 value sanitization algorithms for the types we edit as text.
/// The best representation of `x` as a floating-point number (HTML §2.3.4.3; as JavaScript's
/// Number to String for the values ranges hold).
pub fn format_number(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    format!("{x}")
}

pub fn sanitize_value(ty: InputType, v: &str) -> String {
    match ty {
        InputType::Text | InputType::Search | InputType::Tel | InputType::Password => strip_newlines(v),
        InputType::Url => strip_newlines(v).trim_matches(is_ascii_ws).to_string(),
        // A single e-mail address (no `multiple` handling yet).
        InputType::Email => strip_newlines(v).trim_matches(is_ascii_ws).to_string(),
        InputType::Number => {
            if is_valid_float(v) {
                v.to_string()
            } else {
                String::new()
            }
        }
        // §4.10.5.1.7–11: a value that isn't a valid date, month, week, time or local
        // date-time string becomes the empty string.
        // §4.10.5.1.12: a local date and time becomes its normalized form ("T", shortest time).
        InputType::DateTimeLocal => crate::validity::to_number(ty, v)
            .and_then(|n| crate::validity::number_to_value(ty, n))
            .unwrap_or_default(),
        InputType::Date | InputType::Month | InputType::Week | InputType::Time => {
            if crate::validity::to_number(ty, v).is_some() {
                v.to_string()
            } else {
                String::new()
            }
        }
        // The element's attributes decide the form: `Document::sanitize_for`.
        InputType::Color => v.to_string(),
        _ => strip_newlines(v),
    }
}

impl Document {
    /// The `type` state of an `<input>` (Text for anything else).
    pub fn input_type(&self, input: NodeId) -> InputType {
        InputType::parse(self.attr(input, "type"))
    }

    /// Whether `el` is an editable text control: a textarea, or an input in a text-entry state.
    pub fn is_text_control(&self, el: NodeId) -> bool {
        self.is_html(el, "textarea") || (self.is_html(el, "input") && self.input_type(el).is_text_entry())
    }

    /// The value sanitization steps that depend on the element besides its type: ranges
    /// (§4.10.5.1.13) and e-mail inputs with `multiple` (§4.10.5.1.5: each address trimmed,
    /// joined with commas).
    fn sanitize_for(&self, el: NodeId, ty: InputType, v: String) -> String {
        match ty {
            InputType::Range => self.sanitize_range(el, &v),
            InputType::Color => self.sanitize_color(el, &v),
            InputType::Email if self.attr(el, "multiple").is_some() => {
                v.split(',').map(|s| s.trim_matches(is_ascii_ws)).collect::<Vec<_>>().join(",")
            }
            _ => v,
        }
    }

    /// §4.10.5.1.15 the color state's value sanitization, "update a color well control color"
    /// and "serialize a color well control color": any CSS color (black when it isn't one,
    /// `currentcolor` too), in the control's color space, opaque without `alpha`. Without
    /// either attribute it is `#rrggbb`, as it was before they existed.
    fn sanitize_color(&self, el: NodeId, v: &str) -> String {
        use bb_css::color::{Color, Space};
        use bb_css::values::Rgba;
        let color = bb_css::values::parse_color(&bb_css::parser::parse_component_values(v))
            .map_or(Color::of_rgba(Rgba::BLACK), |c| c.color(Rgba::BLACK, false));
        let alpha = self.attr(el, "alpha").is_some();
        if self.attr(el, "colorspace").is_some_and(|s| s.eq_ignore_ascii_case("display-p3")) {
            let mut c = color.convert(Space::DisplayP3);
            if !alpha {
                c.alpha = Some(1.0);
            }
            return c.serialize();
        }
        // Limited sRGB has 8-bit components.
        let c = color.to_rgba();
        if alpha {
            Color::of_rgba(c).serialize()
        } else {
            format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
        }
    }

    /// An attribute that value sanitization depends on changed (`multiple`, `min`, `max`,
    /// `step`, `alpha`, `colorspace`): a dirty value is sanitized again.
    pub fn resanitize(&mut self, el: NodeId) {
        if !self.is_html(el, "input") {
            return;
        }
        let ty = self.input_type(el);
        if let Some(v) = self.form_state.values.get(&el).cloned() {
            let s = self.sanitize_for(el, ty, sanitize_value(ty, &v));
            if s != v {
                self.form_state.values.insert(el, s);
                self.generation += 1;
            }
        }
    }

    /// §4.10.5.1.13 the range state's value sanitization: not a valid number becomes the
    /// default (the middle of the range, or the minimum when the maximum is below it); then
    /// the value is clamped to the range and moved to the nearest allowed step (the higher
    /// one on a tie).
    fn sanitize_range(&self, el: NodeId, v: &str) -> String {
        let (min, max) = self.input_range(el);
        let (lo, hi) = (min.unwrap_or(0.0), max.unwrap_or(100.0));
        let mut x = if is_valid_float(v) {
            v.parse::<f64>().unwrap_or(f64::NAN)
        } else if hi < lo {
            lo
        } else {
            lo + (hi - lo) / 2.0
        };
        if !x.is_finite() {
            x = lo + (hi - lo) / 2.0;
        }
        x = x.max(lo);
        if hi >= lo {
            x = x.min(hi);
        }
        if let Some(step) = self.allowed_step(el) {
            let base = self.step_base(el);
            if crate::step::mismatch(x, base, step) {
                let k = ((x - base) / step).round();
                let mut c = base + k * step;
                // Ties go up; stay inside the range.
                if ((x - base) / step).fract().abs() == 0.5 {
                    c = base + ((x - base) / step).ceil() * step;
                }
                if c > hi && hi >= lo {
                    c -= step;
                }
                if c < lo {
                    c += step;
                }
                x = crate::validity::round_to_step(c, base, step);
            }
        }
        format_number(x)
    }

    /// The control's current value (§4.10.5.4 for inputs, §4.10.11 "raw value" for textareas;
    /// LF line breaks). For inputs in the "default" mode it is the `value` attribute (or ""),
    /// in "default/on" (checkbox, radio) the attribute or "on".
    pub fn control_value(&self, el: NodeId) -> String {
        if self.is_html(el, "textarea") {
            return match self.form_state.values.get(&el) {
                Some(v) => v.clone(),
                None => crate::normalize_newlines(&self.child_text(el)),
            };
        }
        // A button's value is its value attribute (HTML §4.10.6).
        if self.is_html(el, "button") {
            return self.attr(el, "value").unwrap_or("").to_string();
        }
        if !self.is_html(el, "input") {
            return String::new();
        }
        let ty = self.input_type(el);
        if ty.value_mode_is_value() {
            if let Some(v) = self.form_state.values.get(&el) {
                return v.clone();
            }
            let v = sanitize_value(ty, self.attr(el, "value").unwrap_or(""));
            return self.sanitize_for(el, ty, v);
        }
        match ty {
            InputType::Checkbox | InputType::Radio => self.attr(el, "value").unwrap_or("on").to_string(),
            InputType::File => self
                .form_state
                .files
                .get(&el)
                .and_then(|files| {
                    files.borrow().files.first().map(|file| format!("C:\\fakepath\\{}", file.name))
                })
                .unwrap_or_default(),
            _ => self.attr(el, "value").unwrap_or("").to_string(),
        }
    }

    /// Set the current value as the user would (sets the dirty value flag). Inputs sanitize it.
    pub fn set_control_value(&mut self, el: NodeId, value: &str) {
        if self.is_html(el, "input") && self.input_type(el) == InputType::File {
            if value.is_empty() {
                self.form_state.files.remove(&el);
                self.generation += 1;
            }
            return;
        }
        // HTML §4.10.5.4: default/default-on value modes reflect the content
        // attribute rather than creating an unused dirty current-value entry.
        if self.is_html(el, "input") && !self.input_type(el).value_mode_is_value() {
            self.set_attr(el, "value", value);
            return;
        }
        let v = if self.is_html(el, "input") {
            let ty = self.input_type(el);
            let v = sanitize_value(ty, value);
            self.sanitize_for(el, ty, v)
        } else {
            crate::normalize_newlines(value)
        };
        // HTML §4.10.5.4 / §4.10.11: a value that changes moves the text entry cursor to the
        // end, unselecting any selection.
        let changed = self.control_value(el) != v;
        let len = v.encode_utf16().count() as u32;
        if self.form_state.values.get(&el) != Some(&v) {
            self.form_state.values.insert(el, v);
            self.generation += 1;
        }
        if changed {
            self.form_state.selection.insert(el, (len, len, 0));
        }
    }

    /// HTML §4.10.5.1.17: the selected files, in selection order.
    pub fn selected_files(&self, input: NodeId) -> Vec<SelectedFile> {
        self.form_state.files.get(&input).map_or_else(Vec::new, |files| files.borrow().files.clone())
    }

    pub fn selected_file_count(&self, input: NodeId) -> usize {
        self.form_state.files.get(&input).map_or(0, |files| files.borrow().files.len())
    }

    pub fn selected_file_store(&self, input: NodeId) -> Option<FileSelection> {
        self.form_state.files.get(&input).cloned()
    }

    pub fn selected_files_revision(&self, input: NodeId) -> u64 {
        self.form_state.files.get(&input).map_or(0, |files| files.borrow().revision)
    }

    /// A native file selection or the files IDL setter replaces the list.
    /// This never opens author-supplied paths; callers provide actual bytes.
    pub fn set_selected_files(&mut self, input: NodeId, files: Vec<SelectedFile>) -> bool {
        let selection =
            Rc::new(RefCell::new(SelectedFiles { files, revision: self.generation.wrapping_add(1) }));
        self.share_selected_files(input, selection)
    }

    /// HTML's files setter associates the supplied live list with the input.
    pub fn share_selected_files(&mut self, input: NodeId, files: FileSelection) -> bool {
        if !self.is_html(input, "input") || self.input_type(input) != InputType::File {
            return false;
        }
        self.generation += 1;
        self.form_state.files.insert(input, files);
        true
    }

    /// Live drag-store changes affect every input bound to that selection.
    pub fn touch_file_selection(&mut self, selection: &FileSelection) -> bool {
        let inputs: Vec<NodeId> = self
            .form_state
            .files
            .iter()
            .filter(|(_, files)| Rc::ptr_eq(files, selection))
            .map(|(input, _)| *input)
            .collect();
        for input in &inputs {
            self.mark_style_dirty(*input);
        }
        !inputs.is_empty()
    }

    // HTML §4.10.5: changing into or out of File Upload state clears selection.
    pub(crate) fn file_type_changed(
        &mut self,
        input: NodeId,
        name: &str,
        old: Option<&str>,
        new: Option<&str>,
    ) {
        if name == "type"
            && self.is_html(input, "input")
            && InputType::parse(old) != InputType::parse(new)
            && (InputType::parse(old) == InputType::File || InputType::parse(new) == InputType::File)
        {
            self.form_state.files.remove(&input);
        }
    }

    /// A `<button>`'s type state (HTML §4.10.6): "submit", "reset" or "button". A missing
    /// or invalid `type` is the Auto state: the Button state when the button has a `command`
    /// or `commandfor` attribute, else the Submit Button state.
    pub fn button_type(&self, el: NodeId) -> &'static str {
        match self.attr(el, "type").map(str::to_ascii_lowercase).as_deref() {
            Some("submit") => "submit",
            Some("reset") => "reset",
            Some("button") => "button",
            _ if self.attr(el, "command").is_some() || self.attr(el, "commandfor").is_some() => "button",
            _ => "submit",
        }
    }

    /// DOM §4.4 "child text content" (for a textarea, its default value).
    pub fn child_text(&self, el: NodeId) -> String {
        let mut s = String::new();
        for c in self.children(el) {
            if let Some(t) = self.node(c).as_text() {
                s.push_str(t);
            }
        }
        s
    }

    /// HTML §4.10.5 / §4.10.11 cloning steps: a cloned input or textarea gets its source's
    /// value and checkedness with their dirty flags.
    pub fn copy_control_state(&mut self, from: NodeId, to: NodeId) {
        if !(self.is_html(from, "input") || self.is_html(from, "textarea")) {
            return;
        }
        if let Some(v) = self.form_state.values.get(&from).cloned() {
            self.form_state.values.insert(to, v);
        }
        if let Some(c) = self.form_state.checked.get(&from).copied() {
            self.form_state.checked.insert(to, c);
        }
        if self.form_state.user_edited.contains(&from) {
            self.form_state.user_edited.insert(to);
        }
        if self.form_state.indeterminate.contains(&from) {
            self.form_state.indeterminate.insert(to);
        }
    }

    /// Whether the selection API (selectionStart, setSelectionRange, …) applies to `el`
    /// (HTML §4.10.5.4 table): textareas and text, search, url, tel and password inputs.
    pub fn selection_applies(&self, el: NodeId) -> bool {
        self.is_html(el, "textarea")
            || (self.is_html(el, "input")
                && matches!(
                    self.input_type(el),
                    InputType::Text
                        | InputType::Search
                        | InputType::Url
                        | InputType::Tel
                        | InputType::Password
                ))
    }

    /// The selection of text control `el`: (start, end, direction), clamped to its value.
    pub fn selection(&self, el: NodeId) -> (u32, u32, u8) {
        let len = self.control_value(el).encode_utf16().count() as u32;
        let (s, e, d) = self.form_state.selection.get(&el).copied().unwrap_or((0, 0, 0));
        (s.min(len), e.min(len), d)
    }

    /// HTML §4.10.18.4 "set the selection range" (offsets clamped to the value, start not
    /// after end). Returns whether the selection changed.
    pub fn set_selection(&mut self, el: NodeId, start: u32, end: u32, direction: u8) -> bool {
        let len = self.control_value(el).encode_utf16().count() as u32;
        let end = end.min(len);
        let start = start.min(end);
        let old = self.selection(el);
        self.form_state.selection.insert(el, (start, end, direction));
        old != (start, end, direction)
    }

    /// The input's type changed from `old` (HTML §4.10.5 type change steps): a control that
    /// the selection API newly applies to starts with its cursor at the beginning.
    ///
    /// Also the value mode change steps: leaving the value mode for default or default/on
    /// returns the value the `value` content attribute should get (the host sets it, with
    /// its mutation steps); entering the value mode starts from the content attribute; the
    /// value is then sanitized for the new type.
    pub fn input_type_changed(&mut self, el: NodeId, old: InputType) -> Option<String> {
        let applied = matches!(
            old,
            InputType::Text | InputType::Search | InputType::Url | InputType::Tel | InputType::Password
        );
        if !applied && self.selection_applies(el) {
            self.form_state.selection.insert(el, (0, 0, 0));
        }
        let new = self.input_type(el);
        let (old_value_mode, new_value_mode) = (old.value_mode_is_value(), new.value_mode_is_value());
        let mut set_attr = None;
        if old_value_mode && !new_value_mode && new != InputType::File {
            // The value under the old type (dirty, or the sanitized content attribute).
            let v = match self.form_state.values.get(&el) {
                Some(v) => v.clone(),
                None => {
                    let v = sanitize_value(old, self.attr(el, "value").unwrap_or(""));
                    self.sanitize_for(el, old, v)
                }
            };
            self.form_state.values.remove(&el);
            if !v.is_empty() {
                set_attr = Some(v);
            }
        } else if !old_value_mode && new_value_mode {
            self.form_state.values.remove(&el);
            self.form_state.user_edited.remove(&el);
        } else if new == InputType::File {
            self.form_state.values.remove(&el);
        }
        if new_value_mode {
            if let Some(v) = self.form_state.values.get(&el).cloned() {
                let s = sanitize_value(new, &v);
                let s = self.sanitize_for(el, new, s);
                self.form_state.values.insert(el, s);
            }
        }
        self.generation += 1;
        set_attr
    }

    /// An input's indeterminate IDL state (it only changes how a checkbox looks).
    pub fn indeterminate(&self, el: NodeId) -> bool {
        self.form_state.indeterminate.contains(&el)
    }

    pub fn set_indeterminate(&mut self, el: NodeId, on: bool) {
        let changed = if on {
            self.form_state.indeterminate.insert(el)
        } else {
            self.form_state.indeterminate.remove(&el)
        };
        if changed {
            self.mark_style_dirty(el);
            self.generation += 1;
        }
    }

    /// An `<output>`'s default value override (HTML §4.10.12; None when null).
    pub fn output_default_override(&self, el: NodeId) -> Option<&str> {
        self.form_state.values.get(&el).map(String::as_str).filter(|_| self.is_html(el, "output"))
    }

    /// Set or clear an `<output>`'s default value override (cleared by its form's reset).
    pub fn set_output_default_override(&mut self, el: NodeId, v: Option<String>) {
        if !self.is_html(el, "output") {
            return;
        }
        match v {
            Some(v) => self.form_state.values.insert(el, v),
            None => self.form_state.values.remove(&el),
        };
    }

    /// A checkbox's or radio button's checkedness.
    pub fn checkedness(&self, input: NodeId) -> bool {
        match self.form_state.checked.get(&input) {
            Some(&c) => c,
            None => self.attr(input, "checked").is_some(),
        }
    }

    /// Set checkedness as the user would (dirty checkedness flag). Checking a radio button
    /// unchecks the others in its group (§4.10.5.1.15).
    pub fn set_checkedness(&mut self, input: NodeId, checked: bool) {
        self.form_state.checked.insert(input, checked);
        self.generation += 1;
        if checked && self.input_type(input) == InputType::Radio {
            for other in self.radio_group(input) {
                if other != input && self.checkedness(other) {
                    self.form_state.checked.insert(other, false);
                }
            }
        }
    }

    /// §4.10.5.1.15 the radio button group of `input`: radio buttons with the same non-empty
    /// `name` (compared exactly) and the same form owner, in the same tree; in tree order.
    pub fn radio_group(&self, input: NodeId) -> Vec<NodeId> {
        let Some(name) = self.attr(input, "name").filter(|n| !n.is_empty()) else { return vec![input] };
        let owner = self.form_owner(input);
        let root = self.tree_root(input);
        self.descendants(root)
            .filter(|&n| {
                self.is_html(n, "input")
                    && self.input_type(n) == InputType::Radio
                    && self.attr(n, "name") == Some(name)
                    && self.form_owner(n) == owner
            })
            .collect()
    }

    /// Called by the parser for a form-associated element it inserted while its form element
    /// pointer was set (HTML §13.2.6.1 "create an element for a token").
    pub fn set_parser_form_owner(&mut self, el: NodeId, form: NodeId) {
        self.form_state.parser_owner.insert(el, form);
    }

    /// HTML §4.10.18.3 moving steps reset the parser-inserted association.
    /// Normal ancestor/ID lookup then sees the final tree, not the old form.
    pub(crate) fn forms_after_move(&mut self, root: NodeId) {
        if self.form_state.parser_owner.is_empty() {
            return;
        }
        for node in self.shadow_including_descendants(root) {
            self.form_state.parser_owner.remove(&node);
        }
    }

    /// HTML §4.16.3 `:read-write` (and `:read-only` is the rest): mutable inputs that the
    /// readonly attribute applies to, textareas without readonly that aren't disabled, and
    /// editing hosts and editable elements that are neither.
    pub fn is_read_write(&self, el: NodeId) -> bool {
        if self.is_html(el, "input") {
            let applies = matches!(
                self.input_type(el),
                InputType::Text
                    | InputType::Search
                    | InputType::Url
                    | InputType::Tel
                    | InputType::Email
                    | InputType::Password
                    | InputType::Date
                    | InputType::Month
                    | InputType::Week
                    | InputType::Time
                    | InputType::DateTimeLocal
                    | InputType::Number
            );
            return applies && self.attr(el, "readonly").is_none() && !self.is_disabled(el);
        }
        if self.is_html(el, "textarea") {
            return self.attr(el, "readonly").is_none() && !self.is_disabled(el);
        }
        // HTML §6.8.1: the nearest contenteditable attribute in a known state decides.
        let mut cur = Some(el);
        while let Some(x) = cur {
            if self.element(x).is_some_and(|e| e.ns == crate::Namespace::Html) {
                match self.attr(x, "contenteditable").map(str::to_ascii_lowercase).as_deref() {
                    Some("" | "true" | "plaintext-only") => return true,
                    Some("false") => return false,
                    _ => {}
                }
            }
            cur = self.parent(x).filter(|&p| self.element(p).is_some());
        }
        false
    }

    /// HTML §4.10.18.3 removal steps: a removed control whose form owner is no longer in its
    /// tree resets its form owner, which drops the parser's association.
    pub(crate) fn forms_after_remove(&mut self, root: NodeId) {
        if self.form_state.parser_owner.is_empty() {
            return;
        }
        for node in self.shadow_including_descendants(root) {
            if self
                .form_state
                .parser_owner
                .get(&node)
                .is_some_and(|&f| self.tree_root(f) != self.tree_root(node))
            {
                self.form_state.parser_owner.remove(&node);
            }
        }
    }

    /// Make `el` a form-associated custom element (or not): the host does when such a
    /// custom element is defined (HTML §4.13.7).
    pub fn set_form_associated_custom(&mut self, el: NodeId, on: bool) {
        if on {
            self.form_state.face.entry(el).or_default();
        } else {
            self.form_state.face.remove(&el);
        }
        self.generation += 1;
    }

    pub fn is_form_associated_custom(&self, el: NodeId) -> bool {
        self.form_state.face.contains_key(&el)
    }

    /// The form-associated custom elements.
    pub fn form_associated_customs(&self) -> Vec<NodeId> {
        let mut v: Vec<NodeId> = self.form_state.face.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// Set a form-associated custom element's submission value.
    pub fn set_face_submission(&mut self, el: NodeId, value: FaceSubmission) {
        if let Some(s) = self.form_state.face.get_mut(&el) {
            *s = value;
        }
    }

    pub fn face_submission(&self, el: NodeId) -> Option<&FaceSubmission> {
        self.form_state.face.get(&el)
    }

    /// §4.10.17.3 the element's form owner: the element its `form` attribute names (listed
    /// elements), else the form the parser associated it with while both are in the same tree,
    /// else the nearest ancestor `form`.
    pub fn form_owner(&self, el: NodeId) -> Option<NodeId> {
        let face = self.is_form_associated_custom(el);
        let name = self.element(el)?.name.as_str();
        if !face && !FORM_ASSOCIATED.contains(&name) {
            return None;
        }
        if (face || LISTED.contains(&name)) && self.is_connected(el) {
            if let Some(id) = self.attr(el, "form") {
                // HTML §4.10.18.3: the first ID match in the element's tree,
                // not the shadow-including document, must itself be a form (an empty
                // value matches no ID).
                if id.is_empty() {
                    return None;
                }
                return self
                    .descendants(self.tree_root(el))
                    .find(|&node| self.attr(node, "id") == Some(id))
                    .filter(|&node| self.is_html(node, "form"));
            }
        }
        if let Some(&f) = self.form_state.parser_owner.get(&el) {
            if self.is_html(f, "form") && self.tree_root(f) == self.tree_root(el) {
                return Some(f);
            }
        }
        self.ancestors(el).find(|&a| self.is_html(a, "form"))
    }

    /// The form's listed elements in tree order (the elements of `form.elements`, plus
    /// fieldsets and objects).
    pub fn form_controls(&self, form: NodeId) -> Vec<NodeId> {
        let root = self.tree_root(form);
        self.descendants(root)
            .filter(|&n| {
                self.element(n)
                    .is_some_and(|e| LISTED.contains(&e.name.as_str()) || self.is_form_associated_custom(n))
                    && self.form_owner(n) == Some(form)
            })
            .collect()
    }

    /// §4.10.18.5 "actually disabled": a `disabled` attribute on a button, input, select,
    /// textarea or fieldset, or a descendant of a disabled fieldset that isn't in its first
    /// legend; an option or optgroup with `disabled`.
    pub fn is_disabled(&self, el: NodeId) -> bool {
        let Some(name) = self.element(el).map(|e| e.name.clone()) else { return false };
        if matches!(name.as_str(), "option") {
            return self.option_disabled(el);
        }
        if matches!(name.as_str(), "optgroup") {
            return self.attr(el, "disabled").is_some();
        }
        if !matches!(name.as_str(), "button" | "input" | "select" | "textarea" | "fieldset")
            && !self.is_form_associated_custom(el)
        {
            return false;
        }
        if self.attr(el, "disabled").is_some() {
            return true;
        }
        let mut child = el;
        for a in self.ancestors(el) {
            if self.is_html(a, "fieldset") && self.attr(a, "disabled").is_some() {
                let first_legend = self.element_children(a).find(|&c| self.is_html(c, "legend"));
                if first_legend != Some(child) {
                    return true;
                }
            }
            child = a;
        }
        false
    }

    /// §4.10.21.5 reset a form: every listed element's reset algorithm.
    /// HTML §4.10.4 a label's labeled control: the labelable element its `for` names, else
    /// its first labelable descendant.
    pub fn labeled_control(&self, label: NodeId) -> Option<NodeId> {
        let labelable = |n: NodeId| {
            self.element(n).is_some_and(|e| {
                e.ns == crate::Namespace::Html
                    && (matches!(
                        e.name.as_str(),
                        "button" | "meter" | "output" | "progress" | "select" | "textarea"
                    ) || (e.name == "input" && self.input_type(n) != InputType::Hidden))
                    || self.is_form_associated_custom(n)
            })
        };
        // HTML §4.10.4: with a for attribute, the first element in tree order in the label's
        // tree whose ID is its value, if that is labelable (IDs are never empty).
        if let Some(id) = self.attr(label, "for") {
            if id.is_empty() {
                return None;
            }
            let root = self.tree_root(label);
            return self
                .descendants(root)
                .find(|&n| self.element(n).and_then(|e| e.id()) == Some(id))
                .filter(|&n| labelable(n));
        }
        self.descendants(label).skip(1).find(|&n| labelable(n))
    }

    pub fn reset_form(&mut self, form: NodeId) {
        for el in self.form_controls(form) {
            self.form_state.user_edited.remove(&el);
            self.form_state.values.remove(&el);
            self.form_state.checked.remove(&el);
            self.form_state.files.remove(&el);
            if self.is_html(el, "select") {
                self.reset_select(el);
            }
        }
        self.generation += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attribute, Namespace};

    fn el(doc: &mut Document, parent: NodeId, name: &str, attrs: &[(&str, &str)]) -> NodeId {
        let a = attrs.iter().map(|(k, v)| Attribute::new(k, v)).collect();
        let e = doc.create_element(Namespace::Html, name, a);
        doc.append_child(parent, e);
        e
    }

    #[test]
    fn selected_files_feed_value_validity_entry_provenance_and_native_reset() {
        let mut doc = Document::new();
        let root = doc.root();
        let form = el(&mut doc, root, "form", &[]);
        el(&mut doc, form, "input", &[("name", "prefix"), ("value", "first")]);
        let input = el(&mut doc, form, "input", &[("type", "file"), ("name", "upload"), ("required", "")]);
        assert!(doc.validity(input).value_missing);
        let file = SelectedFile {
            name: "actual.bin".into(),
            content_type: "application/octet-stream".into(),
            bytes: vec![0, 128, 255],
            last_modified: 42.0,
        };
        assert!(doc.set_selected_files(input, vec![file.clone()]));
        assert!(!doc.validity(input).value_missing);
        assert_eq!(doc.control_value(input), "C:\\fakepath\\actual.bin");
        let revision = doc.selected_files_revision(input);
        assert_ne!(revision, 0);
        let (entries, sources) =
            crate::form_data::entry_list_with_file_sources(&doc, form, None, None, encoding_rs::UTF_8);
        assert_eq!(sources, [(1, input, 0)]);
        assert_eq!(
            entries[1].1,
            crate::form_data::EntryValue::File {
                name: file.name,
                content_type: file.content_type,
                bytes: file.bytes,
            }
        );
        doc.reset_form(form);
        assert!(doc.selected_files(input).is_empty());
        assert!(doc.validity(input).value_missing);
        assert_eq!(doc.control_value(input), "");
    }

    #[test]
    fn selected_file_state_is_cleared_by_type_attribute_changes_and_value_clear_only() {
        let mut doc = Document::new();
        let root = doc.root();
        let input = el(&mut doc, root, "input", &[("type", "file")]);
        let file = SelectedFile {
            name: "name".into(),
            content_type: String::new(),
            bytes: vec![1],
            last_modified: 0.0,
        };
        doc.set_selected_files(input, vec![file.clone()]);
        doc.set_control_value(input, "forged path");
        assert_eq!(doc.selected_files(input), std::slice::from_ref(&file));
        doc.set_control_value(input, "");
        assert!(doc.selected_files(input).is_empty());
        doc.set_selected_files(input, vec![file.clone()]);
        doc.remove_attr(input, "type");
        doc.set_attr(input, "type", "file");
        assert!(doc.selected_files(input).is_empty());
        doc.set_attr(input, "type", "text");
        assert!(!doc.set_selected_files(input, vec![file]));
    }

    #[test]
    fn live_selections_share_with_bound_inputs_but_document_clones_are_independent() {
        let mut doc = Document::new();
        let root = doc.root();
        let a = el(&mut doc, root, "input", &[("type", "file")]);
        let b = el(&mut doc, root, "input", &[("type", "file")]);
        let file = SelectedFile {
            name: "file".into(),
            content_type: String::new(),
            bytes: vec![1],
            last_modified: 0.0,
        };
        doc.set_selected_files(a, vec![file.clone()]);
        let selection = doc.selected_file_store(a).unwrap();
        doc.share_selected_files(b, selection.clone());
        let snapshot = doc.clone();
        selection.borrow_mut().replace(vec![file.clone(), file]);
        assert!(doc.touch_file_selection(&selection));
        assert_eq!(doc.selected_file_count(a), 2);
        assert_eq!(doc.selected_file_count(b), 2);
        assert_eq!(snapshot.selected_file_count(a), 1);
        assert_eq!(snapshot.selected_file_count(b), 1);
        doc.set_control_value(a, "");
        assert_eq!(doc.selected_file_count(a), 0);
        assert_eq!(doc.selected_file_count(b), 2);
    }

    #[test]
    fn values_follow_attributes_until_dirty() {
        let mut d = Document::new();
        let form = el(&mut d, Document::ROOT, "form", &[]);
        let t = el(&mut d, form, "input", &[("value", "a\nb")]);
        assert_eq!(d.control_value(t), "ab");
        d.set_attr(t, "value", "x");
        assert_eq!(d.control_value(t), "x");
        d.set_control_value(t, "typed\r\n");
        d.set_attr(t, "value", "ignored");
        assert_eq!(d.control_value(t), "typed");
        let n = el(&mut d, form, "input", &[("type", "NUMBER"), ("value", "1e3")]);
        assert_eq!(d.control_value(n), "1e3");
        d.set_control_value(n, "12abc");
        assert_eq!(d.control_value(n), "");
        let e = el(&mut d, form, "input", &[("type", "email"), ("value", "  a@b.c ")]);
        assert_eq!(d.control_value(e), "a@b.c");
        let c = el(&mut d, form, "input", &[("type", "checkbox")]);
        assert_eq!(d.control_value(c), "on");
        let ta = el(&mut d, form, "textarea", &[]);
        d.append_text(ta, "l1\r\nl2");
        assert_eq!(d.control_value(ta), "l1\nl2");
        d.reset_form(form);
        assert_eq!(d.control_value(t), "ignored");
    }

    #[test]
    fn radio_groups_and_checkedness() {
        let mut d = Document::new();
        let f1 = el(&mut d, Document::ROOT, "form", &[("id", "f1")]);
        let a = el(&mut d, f1, "input", &[("type", "radio"), ("name", "r"), ("checked", "")]);
        let b = el(&mut d, f1, "input", &[("type", "radio"), ("name", "r")]);
        let other_name = el(&mut d, f1, "input", &[("type", "radio"), ("name", "R"), ("checked", "")]);
        let f2 = el(&mut d, Document::ROOT, "form", &[]);
        let elsewhere = el(&mut d, f2, "input", &[("type", "radio"), ("name", "r"), ("checked", "")]);
        // A `form` attribute moves it into f1's group.
        let by_attr = el(&mut d, f2, "input", &[("type", "radio"), ("name", "r"), ("form", "f1")]);
        assert_eq!(d.radio_group(a), vec![a, b, by_attr]);
        d.set_checkedness(b, true);
        assert!(!d.checkedness(a) && d.checkedness(b));
        assert!(d.checkedness(other_name) && d.checkedness(elsewhere));
        d.set_checkedness(by_attr, true);
        assert!(!d.checkedness(b));
        d.reset_form(f1);
        assert!(d.checkedness(a) && !d.checkedness(b) && !d.checkedness(by_attr));
    }

    #[test]
    fn disabled_fieldsets_and_legends() {
        let mut d = Document::new();
        let fs = el(&mut d, Document::ROOT, "fieldset", &[("disabled", "")]);
        let legend = el(&mut d, fs, "legend", &[]);
        let in_legend = el(&mut d, legend, "input", &[]);
        let second = el(&mut d, fs, "legend", &[]);
        let in_second = el(&mut d, second, "input", &[]);
        let plain = el(&mut d, fs, "button", &[]);
        assert!(!d.is_disabled(in_legend));
        assert!(d.is_disabled(in_second));
        assert!(d.is_disabled(plain));
        assert!(d.is_disabled(fs));
    }

    #[test]
    fn parser_owner_needs_the_same_tree() {
        let mut d = Document::new();
        let table = el(&mut d, Document::ROOT, "table", &[]);
        let form = el(&mut d, table, "form", &[]);
        let td = el(&mut d, table, "td", &[]);
        let input = el(&mut d, td, "input", &[]);
        assert_eq!(d.form_owner(input), None);
        d.set_parser_form_owner(input, form);
        assert_eq!(d.form_owner(input), Some(form));
        d.detach(form);
        assert_eq!(d.form_owner(input), None);
    }

    #[test]
    fn floats() {
        for ok in ["0", "-1", "1.5", ".5", "1e3", "1E-3", "-0.25e+2"] {
            assert!(is_valid_float(ok), "{ok}");
        }
        for bad in ["", "+1", "1.", "e3", "1e", "--1", "1x", "."] {
            assert!(!is_valid_float(bad), "{bad}");
        }
    }
}
