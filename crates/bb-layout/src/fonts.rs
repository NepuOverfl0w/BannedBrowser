//! The fonts of a document's own (`@font-face`, `document.fonts`), as its text uses them.

use crate::tree::{BoxKind, Control, LayoutTree, Replaced};
use bb_style::ComputedStyle;
use bb_text::{FontSystem, TextStyle};
use std::collections::{BTreeMap, BTreeSet};

/// The keys of the faces in the tree's `fonts` that have yet to be loaded for the text it shows
/// (CSS Fonts 4 §4.8.1).
pub fn wanted(tree: &LayoutTree) -> Vec<u64> {
    let Some(scope) = tree.fonts.as_deref().filter(|f| f.has_unloaded()) else { return Vec::new() };
    let mut text: BTreeMap<TextStyle, BTreeSet<char>> = BTreeMap::new();
    let mut add = |style: &ComputedStyle, s: &str| {
        let style = TextStyle {
            families: style.font_family.to_vec(),
            weight: style.font_weight,
            italic: style.font_style != bb_style::FontStyle::Normal,
        };
        // The "first available font", which is one for U+0020, says how high lines are (§5.3).
        text.entry(style).or_default().extend(s.chars().filter(|c| !c.is_control()).chain([' ']));
    };
    for b in &tree.boxes {
        if !b.lines.is_empty() {
            add(&b.style, "");
        }
        if let Some(m) = &b.marker {
            add(&m.style, &m.text);
        }
        match &b.kind {
            BoxKind::Inline => add(&b.style, ""),
            BoxKind::Text(t) => add(&b.style, t),
            BoxKind::Replaced(Replaced::Image { image: None, alt: Some(alt), .. }) => add(&b.style, alt),
            BoxKind::Replaced(Replaced::Control(c)) => match c {
                Control::TextField { password: true, .. } => add(&b.style, "•"),
                Control::TextField { value, .. } | Control::TextArea { value, .. } => add(&b.style, value),
                Control::Select { label, options } => {
                    add(&b.style, label);
                    options.iter().for_each(|o| add(&b.style, o));
                }
                Control::Checkbox { .. } => {}
            },
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    let mut fs = FontSystem::lock();
    for (style, chars) in &text {
        fs.wanted_faces(scope, style, chars, &mut out);
    }
    out.into_iter().collect()
}
