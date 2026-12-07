//! WOFF 1.0 (W3C WOFF File Format 1.0): unwrap a WOFF file into the TrueType/OpenType
//! (sfnt) font it carries. Each table is stored zlib-compressed unless compressing didn't
//! make it smaller (§5). Malformed files give None.

use std::io::Read;

/// The largest sfnt we rebuild (a guard against hostile `totalSfntSize`/`origLength`).
const MAX_SFNT: usize = 64 << 20;

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// The sfnt font inside WOFF file `woff`.
pub fn decode(woff: &[u8]) -> Option<Vec<u8>> {
    // §3 WOFF header: signature, flavor, length, numTables, reserved, totalSfntSize, …
    if woff.get(0..4)? != b"wOFF" {
        return None;
    }
    let flavor = u32_at(woff, 4)?;
    let length = u32_at(woff, 8)? as usize;
    let num_tables = u16_at(woff, 12)? as usize;
    if length != woff.len() || u16_at(woff, 14)? != 0 || num_tables == 0 {
        return None;
    }
    // §4 table directory: 20 bytes per table after the 44-byte header.
    struct Entry {
        tag: u32,
        offset: usize,
        comp_len: usize,
        orig_len: usize,
        checksum: u32,
    }
    let mut entries = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let at = 44 + i * 20;
        let e = Entry {
            tag: u32_at(woff, at)?,
            offset: u32_at(woff, at + 4)? as usize,
            comp_len: u32_at(woff, at + 8)? as usize,
            orig_len: u32_at(woff, at + 12)? as usize,
            checksum: u32_at(woff, at + 16)?,
        };
        if e.comp_len > e.orig_len || e.offset.checked_add(e.comp_len)? > woff.len() {
            return None;
        }
        entries.push(e);
    }
    // The sfnt: its offset table, table records, then each table padded to 4 bytes.
    let header_len = 12 + 16 * num_tables;
    let total: usize =
        entries.iter().try_fold(header_len, |acc, e| acc.checked_add((e.orig_len + 3) & !3))?;
    if total > MAX_SFNT {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    let entry_selector = (num_tables as u32).ilog2() as u16;
    let search_range = (1u16 << entry_selector) * 16;
    out.extend(flavor.to_be_bytes());
    out.extend((num_tables as u16).to_be_bytes());
    out.extend(search_range.to_be_bytes());
    out.extend(entry_selector.to_be_bytes());
    out.extend((num_tables as u16 * 16).saturating_sub(search_range).to_be_bytes());
    let mut offset = header_len;
    for e in &entries {
        out.extend(e.tag.to_be_bytes());
        out.extend(e.checksum.to_be_bytes());
        out.extend((offset as u32).to_be_bytes());
        out.extend((e.orig_len as u32).to_be_bytes());
        offset += (e.orig_len + 3) & !3;
    }
    for e in &entries {
        let stored = &woff[e.offset..e.offset + e.comp_len];
        if e.comp_len == e.orig_len {
            out.extend_from_slice(stored);
        } else {
            let mut table = Vec::with_capacity(e.orig_len);
            flate2::read::ZlibDecoder::new(stored)
                .take(e.orig_len as u64 + 1)
                .read_to_end(&mut table)
                .ok()?;
            if table.len() != e.orig_len {
                return None;
            }
            out.extend(table);
        }
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::decode;

    /// A WOFF of one stored table and one compressed table.
    fn woff(tables: &[(&[u8; 4], &[u8], bool)]) -> Vec<u8> {
        use std::io::Write;
        let mut dir = Vec::new();
        let mut data = Vec::new();
        let base = 44 + 20 * tables.len();
        for (tag, body, compress) in tables {
            let stored = if *compress {
                let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
                z.write_all(body).unwrap();
                z.finish().unwrap()
            } else {
                body.to_vec()
            };
            dir.extend(*tag);
            dir.extend(((base + data.len()) as u32).to_be_bytes());
            dir.extend((stored.len() as u32).to_be_bytes());
            dir.extend((body.len() as u32).to_be_bytes());
            dir.extend(0u32.to_be_bytes());
            data.extend(stored);
            while data.len() % 4 != 0 {
                data.push(0);
            }
        }
        let mut out = b"wOFF\0\x01\0\0".to_vec();
        out.extend(((base + data.len()) as u32).to_be_bytes());
        out.extend((tables.len() as u16).to_be_bytes());
        out.extend([0, 0]);
        out.extend([0u8; 28]);
        out.extend(dir);
        out.extend(data);
        out
    }

    #[test]
    fn tables_are_unwrapped_and_inflated() {
        let big = vec![7u8; 100];
        let f = woff(&[(b"head", b"abc", false), (b"glyf", &big, true)]);
        let sfnt = decode(&f).unwrap();
        assert_eq!(&sfnt[0..6], &[0, 1, 0, 0, 0, 2]);
        // Records: head at 44 (3 bytes, padded), glyf at 48.
        assert_eq!(&sfnt[12..16], b"head");
        assert_eq!(u32::from_be_bytes(sfnt[20..24].try_into().unwrap()), 44);
        assert_eq!(&sfnt[44..47], b"abc");
        assert_eq!(&sfnt[48..148], &big[..]);
    }

    #[test]
    fn malformed_files_are_refused() {
        let f = woff(&[(b"head", b"abc", false)]);
        for n in 0..f.len() {
            assert!(decode(&f[..n]).is_none());
        }
        let mut bad = f.clone();
        bad[8..12].copy_from_slice(&9999u32.to_be_bytes());
        assert!(decode(&bad).is_none());
        let mut huge = f;
        huge[44 + 12..44 + 16].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(decode(&huge).is_none());
    }
}
