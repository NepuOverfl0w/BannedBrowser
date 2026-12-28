//! `@font-face` descriptors (`bb_css::font_face`) as the text system has them.

use bb_css::font_face::{percentage, slope, stretch, weight, Values};
use bb_text::{FaceDescriptors, Slope};

/// What `values` say.
pub fn descriptors(values: &Values) -> FaceDescriptors {
    let [style, weights, widths, ranges, _, _, _, ascent, descent, line_gap, size] = values;
    let initial = FaceDescriptors::default();
    let ranges = bb_css::tokenizer::unicode_ranges(ranges).unwrap_or_default();
    FaceDescriptors {
        slope: match slope(style) {
            Some(bb_css::font_face::Slope::Italic) => Slope::Italic,
            Some(bb_css::font_face::Slope::Oblique) => Slope::Oblique,
            _ => Slope::Normal,
        },
        weight: weight(weights).unwrap_or(initial.weight),
        stretch: stretch(widths).unwrap_or(initial.stretch),
        ranges: if ranges.contains(&(0, 0x10ffff)) { Vec::new() } else { ranges },
        ascent: percentage(ascent),
        descent: percentage(descent),
        line_gap: percentage(line_gap),
        size_adjust: percentage(size).unwrap_or(1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_become_descriptors() {
        let mut values = bb_css::font_face::initial_values();
        assert_eq!(descriptors(&values), FaceDescriptors::default());
        for (i, v) in
            [(0, "oblique 5deg"), (1, "900 100"), (2, "condensed"), (3, "U+4??"), (7, "90%"), (10, "50%")]
        {
            values[i] = v.into();
        }
        let wanted = FaceDescriptors {
            slope: Slope::Oblique,
            weight: (100, 900),
            stretch: (75.0, 75.0),
            ranges: vec![(0x400, 0x4ff)],
            ascent: Some(0.9),
            size_adjust: 0.5,
            ..Default::default()
        };
        assert_eq!(descriptors(&values), wanted);
    }
}
