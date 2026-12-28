//! The container of TrueType and OpenType fonts ("sfnt"): reading its numbers, and putting one
//! together from its tables.

/// The largest font that is unwrapped (a guard against small files that claim to be huge).
pub const MAX_SFNT: usize = 64 << 20;

/// Reads big-endian data from the front.
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data }
    }

    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.data.split_at_checked(n)?;
        self.data = rest;
        Some(head)
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.bytes(2)?.try_into().ok()?))
    }

    pub fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.bytes(4)?.try_into().ok()?))
    }

    /// WOFF2 §3.1 "UIntBase128": at most five bytes, and the shortest form.
    pub fn base128(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            if (i == 0 && b == 0x80) || value & 0xfe00_0000 != 0 {
                return None;
            }
            value = value << 7 | u32::from(b & 0x7f);
            if b & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    /// WOFF2 §3.1 "255UInt16".
    pub fn short255(&mut self) -> Option<u16> {
        Some(match self.u8()? {
            253 => self.u16()?,
            254 => u16::from(self.u8()?) + 506,
            255 => u16::from(self.u8()?) + 253,
            b => b.into(),
        })
    }
}

/// OpenType, "Calculating Checksums": the sum of a table's 32-bit words.
fn checksum(table: &[u8]) -> u32 {
    table.chunks(4).fold(0, |sum: u32, c| {
        let mut word = [0; 4];
        word[..c.len()].copy_from_slice(c);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// The font of kind `flavor` with `tables` (OpenType, "Organization of an OpenType Font"): the
/// directory is sorted by tag, and each table starts at a multiple of four.
pub fn build(flavor: u32, mut tables: Vec<([u8; 4], Vec<u8>)>) -> Option<Vec<u8>> {
    tables.sort_by_key(|t| t.0);
    let count = u16::try_from(tables.len()).ok().filter(|&n| n > 0 && n < 4096)?;
    let header = 12 + 16 * tables.len();
    let total = tables.iter().try_fold(header, |sum, t| sum.checked_add(t.1.len().checked_add(3)? & !3))?;
    if total > MAX_SFNT {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    let entry_selector = count.ilog2() as u16;
    let search_range = (1u16 << entry_selector) * 16;
    out.extend(flavor.to_be_bytes());
    for v in [count, search_range, entry_selector, count * 16 - search_range] {
        out.extend(v.to_be_bytes());
    }
    let mut offset = header;
    for (tag, table) in &tables {
        out.extend(tag);
        for v in [checksum(table), offset as u32, table.len() as u32] {
            out.extend(v.to_be_bytes());
        }
        offset += (table.len() + 3) & !3;
    }
    for (_, table) in &tables {
        out.extend(table);
        out.resize((out.len() + 3) & !3, 0);
    }
    Some(out)
}
