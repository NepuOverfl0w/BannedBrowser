//! WOFF 1.0 (W3C WOFF File Format 1.0): unwrap a WOFF file into the TrueType/OpenType
//! (sfnt) font it carries. Each table is stored zlib-compressed unless compressing didn't
//! make it smaller (§5). Malformed files give None.

use crate::sfnt::{self, Reader, MAX_SFNT};
use std::io::Read;

/// The sfnt font inside WOFF file `woff`.
pub fn decode(woff: &[u8]) -> Option<Vec<u8>> {
    // §3 WOFF header: signature, flavor, length, numTables, reserved, totalSfntSize, …
    let mut r = Reader::new(woff);
    if r.bytes(4)? != b"wOFF" {
        return None;
    }
    let flavor = r.u32()?;
    let length = r.u32()? as usize;
    let num_tables = r.u16()? as usize;
    if length != woff.len() || r.u16()? != 0 || num_tables == 0 {
        return None;
    }
    r.bytes(28)?;
    // §4 table directory: 20 bytes per table after the 44-byte header.
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    let mut total = 0usize;
    for _ in 0..num_tables {
        let tag: [u8; 4] = r.bytes(4)?.try_into().ok()?;
        let offset = r.u32()? as usize;
        let comp_len = r.u32()? as usize;
        let orig_len = r.u32()? as usize;
        r.u32()?; // origChecksum: made again
        total = total.checked_add(orig_len)?;
        if comp_len > orig_len || total > MAX_SFNT || tables.iter().any(|t| t.0 == tag) {
            return None;
        }
        let stored = woff.get(offset..offset.checked_add(comp_len)?)?;
        let table = if comp_len == orig_len {
            stored.to_vec()
        } else {
            let mut table = Vec::new();
            flate2::read::ZlibDecoder::new(stored).take(orig_len as u64 + 1).read_to_end(&mut table).ok()?;
            table
        };
        if table.len() != orig_len {
            return None;
        }
        tables.push((tag, table));
    }
    sfnt::build(flavor, tables)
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
        // Records, by tag: glyf at 44 (100 bytes), head at 144 (3 bytes, padded).
        assert_eq!((&sfnt[12..16], &sfnt[28..32]), (&b"glyf"[..], &b"head"[..]));
        assert_eq!(u32::from_be_bytes(sfnt[36..40].try_into().unwrap()), 144);
        assert_eq!(&sfnt[44..144], &big[..]);
        assert_eq!(&sfnt[144..], b"abc\0");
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
