//! WOFF 2.0 (W3C WOFF File Format 2.0): unwrap a WOFF2 file into the TrueType/OpenType (sfnt)
//! font it carries. All tables are one Brotli stream (§5); `glyf`, `loca` and `hmtx` may have
//! been rearranged for it, and are put together again here. Malformed files give None, and so do
//! font collections, which no browser takes from pages.

use crate::sfnt::{self, Reader, MAX_SFNT};
use std::io::Read;

/// §4.1 "Known Table Tags", by the low six bits of a table's flags.
const KNOWN_TAGS: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm", b"glyf",
    b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern", b"LTSH", b"PCLT",
    b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC", b"JSTF", b"MATH", b"CBDT",
    b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar", b"bdat", b"bloc", b"bsln", b"cvar",
    b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty", b"just", b"lcar", b"mort", b"morx", b"opbd",
    b"prop", b"trak", b"Zapf", b"Silf", b"Glat", b"Gloc", b"Feat", b"Sill",
];

/// An entry of the table directory (§4.1).
struct Entry {
    tag: [u8; 4],
    /// Its transform isn't the null one.
    transformed: bool,
    orig_len: usize,
    /// How much of the decompressed stream it is.
    len: usize,
}

/// The sfnt font inside WOFF2 file `woff`.
pub fn decode(woff: &[u8]) -> Option<Vec<u8>> {
    // §3.2 the header.
    let mut r = Reader::new(woff);
    if r.bytes(4)? != b"wOF2" {
        return None;
    }
    let flavor = r.u32()?;
    let length = r.u32()? as usize;
    let num_tables = r.u16()? as usize;
    r.bytes(6)?; // reserved, totalSfntSize (which is for reference only)
    let compressed_len = r.u32()? as usize;
    r.bytes(24)?; // the version, and where metadata and private data are
    if length != woff.len() || num_tables == 0 || flavor == u32::from_be_bytes(*b"ttcf") {
        return None;
    }
    // §4.1 the table directory.
    let mut entries: Vec<Entry> = Vec::new();
    for _ in 0..num_tables {
        let flags = r.u8()?;
        let tag: [u8; 4] = match KNOWN_TAGS.get(usize::from(flags & 0x3f)) {
            Some(t) => **t,
            None => r.bytes(4)?.try_into().ok()?,
        };
        let orig_len = r.base128()? as usize;
        let transformed = match (&tag, flags >> 6) {
            (b"glyf" | b"loca", 3) => false,
            (b"glyf" | b"loca", 0) | (b"hmtx", 1) => true,
            (_, 0) => false,
            _ => return None,
        };
        let len = if transformed { r.base128()? as usize } else { orig_len };
        // §5.3: nothing of a transformed `loca` is stored.
        if (transformed && &tag == b"loca" && len != 0) || entries.iter().any(|e| e.tag == tag) {
            return None;
        }
        entries.push(Entry { tag, transformed, orig_len, len });
    }
    // §5: the decompressed size is exactly the sum of the tables'.
    let total = entries.iter().try_fold(0usize, |sum, e| sum.checked_add(e.len))?;
    if total > MAX_SFNT {
        return None;
    }
    let mut data = Vec::new();
    brotli_decompressor::Decompressor::new(r.bytes(compressed_len)?, 4096)
        .take(total as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() != total {
        return None;
    }
    let mut stored = Reader::new(&data);
    let mut parts: Vec<(&Entry, &[u8])> = Vec::with_capacity(entries.len());
    for e in &entries {
        parts.push((e, stored.bytes(e.len)?));
    }
    let find = |tag: &[u8; 4]| parts.iter().find(|(e, _)| &e.tag == tag).copied();

    // §5.1, §5.3: `glyf` and `loca` are transformed together or not at all.
    let glyphs = match (find(b"glyf"), find(b"loca")) {
        (Some((g, bytes)), Some((l, _))) if g.transformed && l.transformed => {
            let glyphs = glyf(bytes)?;
            if glyphs.loca.len() != l.orig_len {
                return None;
            }
            Some(glyphs)
        }
        (g, l) if g.is_some_and(|g| g.0.transformed) || l.is_some_and(|l| l.0.transformed) => return None,
        _ => None,
    };
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(parts.len());
    for (e, bytes) in &parts {
        let table = match (&e.tag, &glyphs) {
            (b"glyf", Some(g)) => g.glyf.clone(),
            (b"loca", Some(g)) => g.loca.clone(),
            (b"hmtx", g) if e.transformed => hmtx(bytes, find(b"hhea")?.1, g.as_ref()?)?,
            _ => bytes.to_vec(),
        };
        tables.push((e.tag, table));
    }
    sfnt::build(flavor, tables)
}

/// `glyf` and `loca` as they were, and each glyph's left edge.
struct Glyphs {
    glyf: Vec<u8>,
    loca: Vec<u8>,
    x_min: Vec<i16>,
}

/// Whether bit `i` of a bit array is set (the first one is the highest of the first byte).
fn bit(bits: &[u8], i: usize) -> bool {
    bits.get(i / 8).is_some_and(|b| b & (0x80 >> (i % 8)) != 0)
}

/// Reconstruct `glyf` and `loca` from the transformed `glyf` table (§5.1).
fn glyf(table: &[u8]) -> Option<Glyphs> {
    let mut r = Reader::new(table);
    r.u16()?;
    let options = r.u16()?;
    let count = r.u16()? as usize;
    let long_offsets = r.u16()? != 0;
    let mut sizes = [0usize; 7];
    for s in &mut sizes {
        *s = r.u32()? as usize;
    }
    let mut contours = Reader::new(r.bytes(sizes[0])?);
    let mut points = Reader::new(r.bytes(sizes[1])?);
    let mut flags = Reader::new(r.bytes(sizes[2])?);
    let mut coords = Reader::new(r.bytes(sizes[3])?);
    let mut composites = Reader::new(r.bytes(sizes[4])?);
    let mut boxes = Reader::new(r.bytes(sizes[5])?);
    let mut instructions = Reader::new(r.bytes(sizes[6])?);
    let has_box = boxes.bytes(count.div_ceil(32) * 4)?;
    let overlaps = if options & 1 != 0 { r.bytes(count.div_ceil(8))? } else { &[] };

    let mut out: Vec<u8> = Vec::new();
    let mut offsets: Vec<usize> = vec![0];
    let mut x_min = Vec::with_capacity(count);
    let mut outline: Vec<(i16, i16, bool)> = Vec::new();
    for i in 0..count {
        let n = contours.u16()? as i16;
        let mut bounds = if bit(has_box, i) { Some(boxes.bytes(8)?.to_vec()) } else { None };
        match n {
            0 => {
                if bounds.is_some() {
                    return None;
                }
                x_min.push(0);
            }
            -1 => {
                let bounds = bounds?;
                x_min.push(i16::from_be_bytes([bounds[0], bounds[1]]));
                out.extend(n.to_be_bytes());
                out.extend(bounds);
                let mut has_instructions = false;
                loop {
                    let flag_bytes = composites.bytes(2)?;
                    let flag = u16::from_be_bytes([flag_bytes[0], flag_bytes[1]]);
                    // The glyph's index, its two arguments, and its scale or matrix.
                    let mut len = 2 + if flag & 0x0001 != 0 { 4 } else { 2 };
                    len += match flag {
                        f if f & 0x0008 != 0 => 2,
                        f if f & 0x0040 != 0 => 4,
                        f if f & 0x0080 != 0 => 8,
                        _ => 0,
                    };
                    out.extend(flag_bytes);
                    out.extend(composites.bytes(len)?);
                    has_instructions |= flag & 0x0100 != 0;
                    if flag & 0x0020 == 0 {
                        break;
                    }
                }
                if has_instructions {
                    let len = coords.short255()?;
                    out.extend(len.to_be_bytes());
                    out.extend(instructions.bytes(len.into())?);
                }
            }
            1.. => {
                let mut ends = Vec::with_capacity(n as usize);
                let mut total = 0u16;
                for _ in 0..n {
                    total = total.checked_add(points.short255()?)?;
                    ends.push(total.checked_sub(1)?);
                }
                outline.clear();
                let (mut x, mut y) = (0i16, 0i16);
                let (mut low, mut high) = ((i16::MAX, i16::MAX), (i16::MIN, i16::MIN));
                for _ in 0..total {
                    let flag = flags.u8()?;
                    let (dx, dy) = triplet(flag & 0x7f, &mut coords)?;
                    (x, y) = (x.checked_add(dx)?, y.checked_add(dy)?);
                    low = (low.0.min(x), low.1.min(y));
                    high = (high.0.max(x), high.1.max(y));
                    outline.push((dx, dy, flag & 0x80 == 0));
                }
                if total == 0 {
                    (low, high) = ((0, 0), (0, 0));
                }
                let bounds = bounds
                    .take()
                    .unwrap_or_else(|| [low.0, low.1, high.0, high.1].map(i16::to_be_bytes).concat());
                x_min.push(i16::from_be_bytes([bounds[0], bounds[1]]));
                out.extend(n.to_be_bytes());
                out.extend(bounds);
                ends.iter().for_each(|e| out.extend(e.to_be_bytes()));
                let len = coords.short255()?;
                out.extend(len.to_be_bytes());
                out.extend(instructions.bytes(len.into())?);
                simple_outline(&outline, bit(overlaps, i), &mut out);
            }
            _ => return None,
        }
        while out.len() % 4 != 0 {
            out.push(0);
        }
        if out.len() > MAX_SFNT {
            return None;
        }
        offsets.push(out.len());
    }
    let mut loca = Vec::with_capacity(offsets.len() * 4);
    for o in offsets {
        if long_offsets {
            loca.extend((o as u32).to_be_bytes());
        } else {
            loca.extend(u16::try_from(o / 2).ok()?.to_be_bytes());
        }
    }
    Some(Glyphs { glyf: out, loca, x_min })
}

/// Write a simple glyph's points as `glyf` has them (OpenType, "glyf": flags, then the x and the
/// y coordinates, each as short as it can be).
fn simple_outline(points: &[(i16, i16, bool)], overlaps: bool, out: &mut Vec<u8>) {
    let (mut xs, mut ys) = (Vec::new(), Vec::new());
    for (i, &(dx, dy, on)) in points.iter().enumerate() {
        let mut flag = u8::from(on);
        if i == 0 && overlaps {
            flag |= 0x40;
        }
        for (d, short, same, to) in [(dx, 0x02, 0x10, &mut xs), (dy, 0x04, 0x20, &mut ys)] {
            match (d, u8::try_from(d.unsigned_abs())) {
                (0, _) => flag |= same,
                (_, Ok(b)) => {
                    flag |= short | if d > 0 { same } else { 0 };
                    to.push(b);
                }
                _ => to.extend(d.to_be_bytes()),
            }
        }
        out.push(flag);
    }
    out.extend(xs);
    out.extend(ys);
}

/// §5.2: how far a point is from the one before it, by the low seven bits of its flag.
fn triplet(index: u8, r: &mut Reader) -> Option<(i16, i16)> {
    let sign = |positive: bool, v: i32| if positive { v } else { -v };
    let i = i32::from(index);
    let mut next = || r.u8().map(i32::from);
    let (dx, dy) = match index {
        0..=9 => (0, sign(i & 1 != 0, (i >> 1) * 256 + next()?)),
        10..=19 => (sign(i & 1 != 0, ((i - 10) >> 1) * 256 + next()?), 0),
        _ => {
            let (x, y) = match index {
                20..=83 => {
                    let (b, i) = (next()?, i - 20);
                    ((i >> 4) * 16 + 1 + (b >> 4), ((i >> 2) & 3) * 16 + 1 + (b & 15))
                }
                84..=119 => {
                    let i = i - 84;
                    ((i / 12) * 256 + 1 + next()?, ((i % 12) >> 2) * 256 + 1 + next()?)
                }
                120..=123 => {
                    let (a, b, c) = (next()?, next()?, next()?);
                    ((a << 4) | (b >> 4), ((b & 15) << 8) | c)
                }
                _ => ((next()? << 8) | next()?, (next()? << 8) | next()?),
            };
            (sign(i & 1 != 0, x), sign(i & 2 != 0, y))
        }
    };
    Some((i16::try_from(dx).ok()?, i16::try_from(dy).ok()?))
}

/// Reconstruct `hmtx`, whose left side bearings are the glyphs' left edges (§5.4).
fn hmtx(table: &[u8], hhea: &[u8], glyphs: &Glyphs) -> Option<Vec<u8>> {
    let mut r = Reader::new(table);
    let flags = r.u8()?;
    let count = glyphs.x_min.len();
    let metrics = usize::from(u16::from_be_bytes(hhea.get(34..36)?.try_into().ok()?));
    if flags & 0xfc != 0 || flags & 3 == 0 || metrics == 0 || metrics > count {
        return None;
    }
    let advances = r.bytes(metrics * 2)?;
    let mut bearings: Vec<i16> = Vec::with_capacity(count);
    for (absent, range) in [(flags & 1 != 0, 0..metrics), (flags & 2 != 0, metrics..count)] {
        for i in range {
            bearings.push(if absent { glyphs.x_min[i] } else { r.u16()? as i16 });
        }
    }
    let mut out = Vec::with_capacity(count * 4);
    for (i, b) in bearings.into_iter().enumerate() {
        if i < metrics {
            out.extend(&advances[i * 2..i * 2 + 2]);
        }
        out.extend(b.to_be_bytes());
    }
    Some(out)
}
