//! Web fonts: the font files that pages load, and the faces a document has them as
//! (`@font-face` rules, FontFace objects; CSS Fonts 4 §4, §5.2).
//!
//! A file's data lives as long as somebody holds its [`WebFont`]: scopes do for the faces in them,
//! and pages for their scopes. The font system only borrows it.

use crate::{sfnt, woff, woff2};
use rustc_hash::FxHashMap;
use rustybuzz::ttf_parser;
use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Whether a face is slanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Slope {
    #[default]
    Normal,
    Oblique,
    Italic,
}

/// What a face is for and how its font is used (the descriptors of CSS Fonts 4 §4.4 to §4.11 and
/// of CSS Fonts 5 §2).
#[derive(Debug, Clone, PartialEq)]
pub struct FaceDescriptors {
    /// The weights it covers.
    pub weight: (u16, u16),
    pub slope: Slope,
    /// The widths it covers, in percent.
    pub stretch: (f32, f32),
    /// The characters it is for (none: all).
    pub ranges: Vec<(u32, u32)>,
    /// Its metrics, as fractions of the font size.
    pub ascent: Option<f32>,
    pub descent: Option<f32>,
    pub line_gap: Option<f32>,
    pub size_adjust: f32,
}

impl Default for FaceDescriptors {
    fn default() -> Self {
        FaceDescriptors {
            weight: (400, 400),
            slope: Slope::Normal,
            stretch: (100.0, 100.0),
            ranges: Vec::new(),
            ascent: None,
            descent: None,
            line_gap: None,
            size_adjust: 1.0,
        }
    }
}

/// Whether `ranges` have character `c`.
pub(crate) fn in_ranges(ranges: &[(u32, u32)], c: u32) -> bool {
    ranges.is_empty() || ranges.iter().any(|r| (r.0..=r.1).contains(&c))
}

#[derive(Debug, Clone)]
enum Bytes {
    Owned(Arc<[u8]>),
    /// An installed font's.
    Installed(&'static [u8]),
}

/// A font file a page has loaded, unwrapped and looked over.
#[derive(Debug, Clone)]
pub struct WebFont {
    bytes: Bytes,
    index: u32,
    pub(crate) id: u64,
    cmap: Range<usize>,
    /// The variation axes with their limits.
    axes: Vec<(ttf_parser::Tag, f32, f32)>,
}

impl WebFont {
    /// The font in `bytes`: TrueType or OpenType, as it is or in WOFF or WOFF2. None if it can't be
    /// used.
    pub fn parse(bytes: &[u8]) -> Option<Arc<WebFont>> {
        let sfnt = match bytes.get(..4)? {
            b"wOFF" => woff::decode(bytes)?,
            b"wOF2" => woff2::decode(bytes)?,
            _ if bytes.len() <= sfnt::MAX_SFNT => bytes.to_vec(),
            _ => return None,
        };
        Self::new(Bytes::Owned(sfnt.into()), 0)
    }

    /// An installed font, for `local()`.
    pub(crate) fn installed(data: &'static [u8], index: u32) -> Option<Arc<WebFont>> {
        Self::new(Bytes::Installed(data), index)
    }

    fn new(bytes: Bytes, index: u32) -> Option<Arc<WebFont>> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let data: &[u8] = match &bytes {
            Bytes::Owned(b) => b,
            Bytes::Installed(b) => b,
        };
        let face = ttf_parser::Face::parse(data, index).ok()?;
        let records = face.raw_face().table_records;
        let cmap = records.into_iter().find(|t| t.tag == ttf_parser::Tag::from_bytes(b"cmap"))?;
        let start = cmap.offset as usize;
        let cmap = start..start.checked_add(cmap.length as usize)?;
        ttf_parser::cmap::Table::parse(data.get(cmap.clone())?)?;
        // Outlines of some sort (OpenType, "Font Tables": without any it isn't a font to draw).
        let t = face.tables();
        if t.glyf.is_none() && t.cff.is_none() && t.cff2.is_none() && t.cbdt.is_none() && t.sbix.is_none() {
            return None;
        }
        let axes = face.variation_axes().into_iter().map(|a| (a.tag, a.min_value, a.max_value)).collect();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        Some(Arc::new(WebFont { bytes, index, id, cmap, axes }))
    }

    pub(crate) fn data(&self) -> &[u8] {
        match &self.bytes {
            Bytes::Owned(b) => b,
            Bytes::Installed(b) => b,
        }
    }

    /// Whether it has a glyph for `c`.
    pub(crate) fn covers(&self, c: u32) -> bool {
        let table = self.data().get(self.cmap.clone()).and_then(ttf_parser::cmap::Table::parse);
        let glyph = table.and_then(|t| {
            let glyph = t.subtables.into_iter().filter(|s| s.is_unicode()).find_map(|s| s.glyph_index(c));
            glyph.or_else(|| {
                // OpenType, "cmap": symbol fonts have their characters from U+F000 on; text asks
                // for them from U+0000 on, too.
                let c = if c <= 0xff { 0xf000 + c } else { c };
                let symbols = |s: &ttf_parser::cmap::Subtable<'_>| {
                    s.platform_id == ttf_parser::PlatformId::Windows && s.encoding_id == 0
                };
                t.subtables.into_iter().filter(symbols).find_map(|s| s.glyph_index(c))
            })
        });
        glyph.is_some_and(|g| g.0 != 0)
    }

    /// Where on its axes the face with descriptors `d` is for text of `weight` (CSS Fonts 4 §7.1
    /// "font-weight … applied to the wght axis").
    fn coordinates(&self, d: &FaceDescriptors, weight: u16, italic: bool) -> Vec<rustybuzz::Variation> {
        let mut out = Vec::new();
        for &(tag, min, max) in &self.axes {
            let value = match &tag.to_bytes() {
                b"wght" => f32::from(weight.clamp(d.weight.0, d.weight.1)),
                b"wdth" => 100f32.max(d.stretch.0).min(d.stretch.1),
                b"ital" => f32::from(u8::from(italic && d.slope == Slope::Italic)),
                _ => continue,
            };
            out.push(rustybuzz::Variation { tag, value: value.max(min).min(max) });
        }
        // TODO(css-fonts-4 §6.12, §7.1): `font-variation-settings`, and `opsz` by the font size.
        out
    }
}

/// How a font is used for some text: where on its axes it is, and what its face says of it.
#[derive(Debug, Clone)]
pub(crate) struct Instance {
    pub font: std::sync::Weak<WebFont>,
    pub coordinates: Vec<rustybuzz::Variation>,
}

impl Instance {
    pub fn new(font: &Arc<WebFont>, d: &FaceDescriptors, weight: u16, italic: bool) -> Instance {
        Instance { font: Arc::downgrade(font), coordinates: font.coordinates(d, weight, italic) }
    }

    /// Run `f` with the font, if a page still has it.
    pub fn with<R>(&self, f: impl FnOnce(&rustybuzz::Face<'_>) -> R) -> Option<R> {
        let font = self.font.upgrade()?;
        let mut face = rustybuzz::Face::from_slice(font.data(), font.index)?;
        face.set_variations(&self.coordinates);
        Some(f(&face))
    }
}

/// How far a face's font has come (CSS Font Loading §2.2's status).
#[derive(Debug, Clone)]
pub enum FaceState {
    Unloaded,
    Loading,
    Loaded(Arc<WebFont>),
    /// It can't be used, or came too late to be (`font-display`).
    Failed,
}

/// A face of a document.
#[derive(Debug, Clone)]
pub struct ScopeFace {
    /// What the document calls it.
    pub key: u64,
    pub family: String,
    pub descriptors: Arc<FaceDescriptors>,
    pub state: FaceState,
}

/// The web fonts of one document or worker: the faces in its FontFaceSet, in order. Families here
/// hide installed ones of the same name for the text that resolves in this scope. It doesn't
/// change: when a face does, there is a new scope (with a new id).
#[derive(Debug, Clone, Default)]
pub struct FontScope {
    faces: Vec<ScopeFace>,
    /// The faces of each family (by lowercased name) that haven't failed, the last one first.
    families: FxHashMap<String, Vec<usize>>,
    pub(crate) id: u64,
}

impl FontScope {
    pub fn new(faces: Vec<ScopeFace>) -> FontScope {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut families: FxHashMap<String, Vec<usize>> = FxHashMap::default();
        for (i, f) in faces.iter().enumerate().rev() {
            // §4.3: a face whose font can't be had isn't in its family.
            if !matches!(f.state, FaceState::Failed) {
                families.entry(f.family.to_lowercase()).or_default().push(i);
            }
        }
        FontScope { faces, families, id: NEXT.fetch_add(1, Ordering::Relaxed) }
    }

    /// Tells this scope from all others.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_empty(&self) -> bool {
        self.families.is_empty()
    }

    /// Whether some text could still need a font that isn't there.
    pub fn has_unloaded(&self) -> bool {
        self.faces.iter().any(|f| matches!(f.state, FaceState::Unloaded))
    }

    /// The keys of the faces that `text` in this style uses, by what they are for: "find the
    /// matching font faces" (CSS Font Loading §3.4).
    pub fn faces_for(&self, s: &TextStyle, text: &str) -> Vec<u64> {
        let faces = s.families.iter().flat_map(|f| self.matching(f, s.weight, s.italic));
        let used = |f: &&ScopeFace| text.chars().any(|c| in_ranges(&f.descriptors.ranges, c.into()));
        faces.filter(used).map(|f| f.key).collect()
    }

    pub(crate) fn has_any(&self, families: &[String]) -> bool {
        families.iter().any(|f| self.has(f))
    }

    pub(crate) fn has(&self, family: &str) -> bool {
        self.families.contains_key(&family.to_lowercase())
    }

    /// The faces of `family` for text of this weight and slant (§5.2 step 4): one, or those that
    /// make up a composite face, which only differ in the characters they are for.
    pub(crate) fn matching(&self, family: &str, weight: u16, italic: bool) -> Vec<&ScopeFace> {
        let Some(faces) = self.families.get(&family.to_lowercase()) else { return Vec::new() };
        let faces: Vec<&ScopeFace> = faces.iter().map(|&i| &self.faces[i]).collect();
        let key = |f: &ScopeFace| {
            let d = &*f.descriptors;
            (width_distance(d.stretch), slope_distance(d.slope, italic), weight_distance(d.weight, weight))
        };
        let Some(best) = faces.iter().copied().min_by(|a, b| {
            let (a, b) = (key(a), key(b));
            a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2))
        }) else {
            return Vec::new();
        };
        let same = |f: &&ScopeFace| {
            let (a, b) = (&f.descriptors, &best.descriptors);
            a.weight == b.weight && a.slope == b.slope && a.stretch == b.stretch
        };
        faces.into_iter().filter(same).collect()
    }
}

/// How far the wanted width, 100%, is from a face's (`font-stretch` isn't supported): narrower
/// faces come first.
fn width_distance((min, max): (f32, f32)) -> f32 {
    match () {
        () if max < 100.0 => 100.0 - max,
        () if min > 100.0 => 1000.0 + min,
        () => 0.0,
    }
}

fn slope_distance(slope: Slope, italic: bool) -> u8 {
    match (slope, italic) {
        (Slope::Normal, false) | (Slope::Italic, true) => 0,
        (Slope::Oblique, _) => 1,
        (Slope::Italic, false) | (Slope::Normal, true) => 2,
    }
}

fn weight_distance((min, max): (u16, u16), wanted: u16) -> (u8, u16) {
    let above = min.saturating_sub(wanted);
    let below = wanted.saturating_sub(max);
    match wanted {
        _ if above == 0 && below == 0 => (0, 0),
        400..=500 if above > 0 => (if min <= 500 { 1 } else { 3 }, above),
        400..=500 => (2, below),
        0..=399 if below > 0 => (1, below),
        0..=399 => (2, above),
        _ if above > 0 => (1, above),
        _ => (2, below),
    }
}

/// The text a document has in one style.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextStyle {
    pub families: Vec<String>,
    pub weight: u16,
    pub italic: bool,
}

impl crate::FontSystem {
    /// The keys of the faces of `scope` that have yet to be loaded for the characters `chars` in
    /// style `s` (CSS Fonts 4 §4.8.1, §5.2: a face loads when it could have a character's glyph,
    /// and no font before it does).
    pub fn wanted_faces(
        &mut self,
        scope: &FontScope,
        s: &TextStyle,
        chars: &BTreeSet<char>,
        out: &mut BTreeSet<u64>,
    ) {
        if !scope.has_any(&s.families) {
            return;
        }
        // For each family: its faces, or an installed font.
        let families: Vec<(Vec<&ScopeFace>, Option<crate::FontId>)> = s
            .families
            .iter()
            .map(|f| match scope.has(f) {
                true => (scope.matching(f, s.weight, s.italic), None),
                false => (Vec::new(), self.installed(f, s.weight, s.italic)),
            })
            .collect();
        'chars: for &c in chars {
            for (faces, installed) in &families {
                for f in faces.iter().filter(|f| in_ranges(&f.descriptors.ranges, c.into())) {
                    match &f.state {
                        FaceState::Loaded(font) if !font.covers(c.into()) => continue,
                        FaceState::Unloaded => {
                            out.insert(f.key);
                        }
                        _ => {}
                    }
                    continue 'chars;
                }
                if installed.is_some_and(|f| self.has_glyph(f, c)) {
                    continue 'chars;
                }
            }
        }
    }
}

/// How many components the composite glyph `glyph` of `face` has in the end, counting up to
/// `limit`. (Each level can have the next one many times over.)
pub(crate) fn components(face: &ttf_parser::Face<'_>, glyph: u16, limit: usize) -> usize {
    fn count(loca: &[u8], glyf: &[u8], long: bool, glyph: u16, depth: u8, left: &mut usize) {
        *left = left.saturating_sub(1);
        if *left == 0 || depth > 32 {
            return;
        }
        let offset = |i: usize| match long {
            true => sfnt::Reader::new(loca.get(i * 4..)?).u32().map(|o| o as usize),
            false => sfnt::Reader::new(loca.get(i * 2..)?).u16().map(|o| usize::from(o) * 2),
        };
        let i = usize::from(glyph);
        let data = offset(i).zip(offset(i + 1)).and_then(|(a, b)| glyf.get(a..b));
        let Some(mut r) = data.map(sfnt::Reader::new) else { return };
        if r.u16().is_none_or(|contours| contours < 0x8000) || r.bytes(8).is_none() {
            return;
        }
        while let Some((flags, part)) = r.u16().zip(r.u16()) {
            count(loca, glyf, long, part, depth + 1, left);
            let arguments = if flags & 1 != 0 { 4 } else { 2 };
            let scale = match flags {
                f if f & 0x08 != 0 => 2,
                f if f & 0x40 != 0 => 4,
                f if f & 0x80 != 0 => 8,
                _ => 0,
            };
            if *left == 0 || flags & 0x20 == 0 || r.bytes(arguments + scale).is_none() {
                return;
            }
        }
    }
    let raw = face.raw_face();
    let table = |tag: &[u8; 4]| raw.table(ttf_parser::Tag::from_bytes(tag));
    let (Some(loca), Some(glyf)) = (table(b"loca"), table(b"glyf")) else { return 0 };
    let long = face.tables().head.index_to_location_format == ttf_parser::head::IndexToLocationFormat::Long;
    let mut left = limit;
    count(loca, glyf, long, glyph, 0, &mut left);
    limit - left
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FontSystem, OutlineCmd};

    const BOXES: &[u8] = include_bytes!("../testdata/boxes.ttf");
    const BOXES_WOFF: &[u8] = include_bytes!("../testdata/boxes.woff");
    const BOXES_WOFF2: &[u8] = include_bytes!("../testdata/boxes.woff2");
    const VAR: &[u8] = include_bytes!("../testdata/var.ttf");
    const VAR_WOFF2: &[u8] = include_bytes!("../testdata/var.woff2");

    fn face(key: u64, family: &str, d: FaceDescriptors, font: Option<&Arc<WebFont>>) -> ScopeFace {
        let state = font.map_or(FaceState::Unloaded, |f| FaceState::Loaded(f.clone()));
        ScopeFace { key, family: family.into(), descriptors: Arc::new(d), state }
    }

    fn weights(min: u16, max: u16) -> FaceDescriptors {
        FaceDescriptors { weight: (min, max), ..Default::default() }
    }

    fn style(families: &[&str], weight: u16) -> TextStyle {
        TextStyle { families: families.iter().map(|f| f.to_string()).collect(), weight, italic: false }
    }

    /// The width of `text` in the scope's `family` at 10 px, and how wide its first glyph is drawn.
    fn width(scope: &FontScope, family: &str, weight: u16, text: &str) -> (f32, f32) {
        let mut fs = FontSystem::lock();
        let list = fs.resolve_in(Some(scope), &[family.into()], weight, false);
        let shaped = fs.shape(text, &list, 10.0);
        drop(fs);
        let g = &shaped.glyphs[0];
        let xs = |c: &OutlineCmd| match *c {
            OutlineCmd::MoveTo(x, _) | OutlineCmd::LineTo(x, _) => x,
            _ => 0.0,
        };
        let outline = crate::outline(g.font, g.id, 10.0).unwrap_or_default();
        let drawn = outline.cmds.iter().map(xs).fold(0.0, f32::max);
        (shaped.width, (drawn * 100.0).round() / 100.0)
    }

    #[test]
    fn a_font_is_the_same_in_each_format() {
        let outlines = |bytes: &[u8]| {
            let font = WebFont::parse(bytes).unwrap();
            assert!(font.covers(0x41) && font.covers(0x43) && !font.covers(0x44));
            let scope = FontScope::new(vec![face(1, "Boxes", Default::default(), Some(&font))]);
            let mut fs = FontSystem::lock();
            let list = fs.resolve_in(Some(&scope), &["boxes".into()], 400, false);
            assert_eq!(fs.metrics(list.primary()).ascent, 0.8);
            let shaped = fs.shape("ABC", &list, 100.0);
            drop(fs);
            assert_eq!(shaped.width, 180.0);
            let cmds = |id: u16| format!("{:?}", crate::outline(list.primary(), id, 100.0).unwrap().cmds);
            shaped.glyphs.iter().map(|g| cmds(g.id)).collect::<Vec<_>>()
        };
        let plain = outlines(BOXES);
        // The third is made of the first two.
        assert_eq!(plain[2].matches("MoveTo").count(), 3);
        assert_eq!(outlines(BOXES_WOFF), plain);
        assert_eq!(outlines(BOXES_WOFF2), plain);
    }

    #[test]
    fn variable_fonts_have_the_weight_that_text_has() {
        for bytes in [VAR, VAR_WOFF2] {
            let font = WebFont::parse(bytes).unwrap();
            let all = FontScope::new(vec![face(1, "V", weights(100, 900), Some(&font))]);
            assert_eq!(width(&all, "V", 400, "A"), (6.0, 5.0));
            assert_eq!(width(&all, "V", 900, "A"), (10.0, 9.0));
            // Its face is for no more than this.
            let some = FontScope::new(vec![face(1, "V", weights(400, 650), Some(&font))]);
            assert_eq!(width(&some, "V", 900, "A"), (8.0, 7.0));
        }
    }

    #[test]
    fn metrics_and_sizes_can_be_overridden() {
        let font = WebFont::parse(BOXES).unwrap();
        let d = FaceDescriptors { ascent: Some(0.5), size_adjust: 2.0, ..Default::default() };
        let scope = FontScope::new(vec![face(1, "Boxes", d, Some(&font))]);
        assert_eq!(width(&scope, "Boxes", 400, "A"), (12.0, 10.0));
        let mut fs = FontSystem::lock();
        let list = fs.resolve_in(Some(&scope), &["Boxes".into()], 400, false);
        let m = fs.metrics(list.primary());
        assert_eq!((m.ascent, m.descent), (1.0, 0.4));
    }

    #[test]
    fn faces_match_by_style() {
        // CSS Fonts 4 §5.2.
        let pick = |faces: &[(u16, u16)], weight| {
            let faces = faces.iter().zip(0..).map(|(w, i)| face(i, "F", weights(w.0, w.1), None)).collect();
            FontScope::new(faces).matching("f", weight, false)[0].key
        };
        assert_eq!(pick(&[(400, 400), (500, 500), (700, 700)], 450), 1);
        assert_eq!(pick(&[(300, 300), (600, 600)], 450), 0);
        assert_eq!(pick(&[(100, 100), (300, 300), (400, 400)], 350), 1);
        assert_eq!(pick(&[(400, 400), (600, 600), (900, 900)], 700), 2);
        assert_eq!(pick(&[(400, 400), (600, 650)], 800), 1);
        assert_eq!(pick(&[(100, 900), (700, 700)], 600), 0);
        // The last rule of those that are alike wins; its characters come from it first.
        let with = |ranges: &[(u32, u32)]| FaceDescriptors { ranges: ranges.to_vec(), ..Default::default() };
        let scope = FontScope::new(vec![
            face(1, "F", with(&[]), None),
            face(2, "F", with(&[(0x41, 0x42)]), None),
            face(3, "F", FaceDescriptors { slope: Slope::Italic, ..with(&[]) }, None),
        ]);
        assert_eq!(scope.matching("F", 400, false).iter().map(|f| f.key).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(scope.matching("F", 400, true).iter().map(|f| f.key).collect::<Vec<_>>(), [3]);
        assert_eq!(scope.faces_for(&style(&["F"], 400), "x"), [1]);
    }

    #[test]
    fn only_what_text_needs_is_wanted() {
        let font = WebFont::parse(BOXES).unwrap();
        let latin = FaceDescriptors { ranges: vec![(0, 0xff)], ..Default::default() };
        let greek = FaceDescriptors { ranges: vec![(0x370, 0x3ff)], ..Default::default() };
        let scope = FontScope::new(vec![
            face(1, "F", latin, None),
            face(2, "F", greek, None),
            face(3, "Boxes", Default::default(), Some(&font)),
            face(4, "G", Default::default(), None),
        ]);
        let wanted = |families: &[&str], text: &str| {
            let mut out = BTreeSet::new();
            let chars = text.chars().collect();
            FontSystem::lock().wanted_faces(&scope, &style(families, 400), &chars, &mut out);
            out.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(wanted(&["F", "G"], "ab"), [1]);
        assert_eq!(wanted(&["F"], "αβ"), [2]);
        // Neither of F's is for it.
        assert_eq!(wanted(&["F", "G"], "я"), [4]);
        // A loaded font has what it has.
        assert_eq!(wanted(&["Boxes", "G"], "AB"), []);
        assert_eq!(wanted(&["Boxes", "G"], "AX"), [4]);
        assert_eq!(wanted(&["Nothing"], "a"), []);
    }

    #[test]
    fn a_font_goes_with_its_page() {
        let font = WebFont::parse(BOXES).unwrap();
        let scope = FontScope::new(vec![face(1, "Boxes", Default::default(), Some(&font))]);
        let mut fs = FontSystem::lock();
        let list = fs.resolve_in(Some(&scope), &["Boxes".into()], 400, false);
        let (id, weak) = (list.primary(), Arc::downgrade(&font));
        assert!(fs.shape("A", &list, 10.0).width > 0.0);
        drop((font, scope));
        assert!(weak.upgrade().is_none());
        // What still has its glyphs shows nothing.
        drop(fs);
        assert!(crate::outline(id, 2, 10.0).is_none_or(|o| o.cmds.is_empty()));
        let mut fs = FontSystem::lock();
        assert_eq!(fs.shape("AAA", &list, 10.0).glyphs.len(), 3);
    }

    #[test]
    fn damaged_fonts_are_refused_or_drawn_somehow() {
        // A fixed sequence (xorshift), so that a failure can be had again.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let mut usable = 0;
        for bytes in [BOXES, BOXES_WOFF, BOXES_WOFF2, VAR, VAR_WOFF2] {
            for n in 0..bytes.len() {
                WebFont::parse(&bytes[..n]);
            }
            for _ in 0..1500 {
                let mut bad = bytes.to_vec();
                for _ in 0..1 + random(4) {
                    let i = random(bad.len());
                    bad[i] = match random(3) {
                        0 => 0xff,
                        1 => bad[i] ^ (1 << random(8)),
                        _ => random(256) as u8,
                    };
                }
                let Some(font) = WebFont::parse(&bad) else { continue };
                usable += 1;
                let scope = FontScope::new(vec![face(1, "Bad", weights(1, 1000), Some(&font))]);
                let mut fs = FontSystem::lock();
                let list = fs.resolve_in(Some(&scope), &["Bad".into()], 555, false);
                fs.shape("ABC AB", &list, 16.0);
                drop(fs);
                for glyph in 0..6 {
                    crate::outline(list.primary(), glyph, 16.0);
                    FontSystem::lock().raster_glyph(list.primary(), glyph, 16.0);
                }
            }
        }
        assert!(usable > 100, "{usable}");
    }

    #[test]
    fn a_glyph_of_glyphs_of_glyphs_has_an_end() {
        // Each of 16 glyphs is the next one, eight times.
        let mut glyf = Vec::new();
        let mut loca = vec![0u32];
        for glyph in 1..=16u16 {
            glyf.extend([0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0]);
            for part in 0..8 {
                let more = if part < 7 { 0x20u16 } else { 0 };
                glyf.extend(more.to_be_bytes());
                glyf.extend(glyph.to_be_bytes());
                glyf.extend([0, 0]);
            }
            loca.push(glyf.len() as u32);
        }
        let mut tables = Vec::new();
        for tag in [b"head", b"hhea", b"maxp", b"cmap", b"hmtx"] {
            let face = ttf_parser::RawFace::parse(BOXES, 0).unwrap();
            let mut table = face.table(ttf_parser::Tag::from_bytes(tag)).unwrap().to_vec();
            match tag {
                b"head" => table[51] = 1,
                b"maxp" => table[4..6].copy_from_slice(&[0, 16]),
                _ => {}
            }
            tables.push((*tag, table));
        }
        tables.push((*b"glyf", glyf));
        tables.push((*b"loca", loca.iter().flat_map(|o| o.to_be_bytes()).collect()));
        let font = WebFont::parse(&sfnt::build(0x10000, tables).unwrap()).unwrap();
        let face = ttf_parser::Face::parse(font.data(), 0).unwrap();
        assert_eq!(components(&face, 0, 2000), 2000);
        assert!(components(&face, 14, 2000) < 100);
        let scope = FontScope::new(vec![face_named(&font)]);
        let list = FontSystem::lock().resolve_in(Some(&scope), &["Deep".into()], 400, false);
        crate::outline(list.primary(), 0, 16.0);
    }

    fn face_named(font: &Arc<WebFont>) -> ScopeFace {
        face(1, "Deep", Default::default(), Some(font))
    }
}
