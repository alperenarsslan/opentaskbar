//! Structural checks for TrueType and OpenType files.
//!
//! The renderer parses the file itself. These checks only make sure that a
//! damaged, truncated or unrelated file never reaches it.

use super::{FontError, MAX_FONT_BYTES};

const HEADER_BYTES: usize = 12;
const RECORD_BYTES: usize = 16;
const MAX_TABLES: usize = 64;
const HEAD_MAGIC: u32 = 0x5F0F_3CF5;
const NAME_LEGACY_FAMILY: u16 = 1;
const NAME_TYPOGRAPHIC_FAMILY: u16 = 16;

#[derive(Clone, Copy)]
struct Table<'a> {
    tag: [u8; 4],
    checksum: u32,
    start: usize,
    data: &'a [u8],
}

fn be16(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes(bytes.try_into().ok()?))
}

fn be32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

/// Accepts `bytes` only when it is a complete static font named `family` with
/// the given weight: known signature, tables inside the file and not overlapping,
/// matching checksums, and the tables every renderer needs.
pub fn validate_font(bytes: &[u8], family: &str, weight: u16) -> Result<(), FontError> {
    if bytes.len() > MAX_FONT_BYTES {
        return Err(FontError::TooLarge);
    }
    let tables = read_tables(bytes).map_err(FontError::InvalidFont)?;
    check_required(&tables).map_err(FontError::InvalidFont)?;
    let table = |tag: &[u8; 4]| tables.iter().find(|table| table.tag == *tag);

    let class = table(b"OS/2").and_then(|table| be16(table.data, 4));
    if class != Some(weight) {
        return Err(FontError::InvalidFont("unexpected weight"));
    }
    let named = table(b"name")
        .and_then(|table| family_name(table.data))
        .is_some_and(|name| matches_family(&name, family, weight));
    if named {
        Ok(())
    } else {
        Err(FontError::InvalidFont("unexpected family name"))
    }
}

fn read_tables(bytes: &[u8]) -> Result<Vec<Table<'_>>, &'static str> {
    if !matches!(be32(bytes, 0), Some(0x0001_0000 | 0x4F54_544F)) {
        return Err("unknown signature");
    }
    let count = usize::from(be16(bytes, 4).ok_or("truncated header")?);
    if count == 0 || count > MAX_TABLES {
        return Err("implausible table count");
    }
    let directory_end = HEADER_BYTES + count * RECORD_BYTES;
    if bytes.len() < directory_end {
        return Err("truncated table directory");
    }
    let mut tables: Vec<Table<'_>> = Vec::with_capacity(count);
    for index in 0..count {
        let record = HEADER_BYTES + index * RECORD_BYTES;
        let field = |offset| be32(bytes, record + offset).ok_or("truncated table directory");
        let tag = field(0)?.to_be_bytes();
        let checksum = field(4)?;
        let start = field(8)? as usize;
        let length = field(12)? as usize;
        let end = start.checked_add(length).ok_or("table out of bounds")?;
        if start < directory_end || !start.is_multiple_of(4) {
            return Err("table out of bounds");
        }
        let data = bytes.get(start..end).ok_or("table out of bounds")?;
        if tables.iter().any(|table| table.tag == tag) {
            return Err("duplicate table");
        }
        tables.push(Table {
            tag,
            checksum,
            start,
            data,
        });
    }

    let mut order: Vec<(usize, usize)> = tables
        .iter()
        .map(|table| (table.start, table.start + table.data.len()))
        .collect();
    order.sort_unstable();
    if order.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err("overlapping tables");
    }
    if tables.iter().any(|table| checksum(table) != table.checksum) {
        return Err("checksum mismatch");
    }
    Ok(tables)
}

/// Sum of the table's big-endian words, padded with zeros. The whole-file
/// adjustment stored in `head` counts as zero, as the format requires.
fn checksum(table: &Table<'_>) -> u32 {
    let mut sum = 0u32;
    for (index, chunk) in table.data.chunks(4).enumerate() {
        if index == 2 && table.tag == *b"head" {
            continue;
        }
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum = sum.wrapping_add(u32::from_be_bytes(word));
    }
    sum
}

fn check_required(tables: &[Table<'_>]) -> Result<(), &'static str> {
    let data = |tag: &[u8; 4]| {
        tables
            .iter()
            .find(|table| table.tag == *tag && !table.data.is_empty())
            .map(|table| table.data)
    };
    if data(b"fvar").is_some() {
        return Err("variable font");
    }
    if data(b"cmap").is_none() {
        return Err("missing table");
    }
    let outlines = (data(b"glyf").is_some() && data(b"loca").is_some()) || data(b"CFF ").is_some();
    if !outlines {
        return Err("missing outlines");
    }
    let head = data(b"head").ok_or("missing table")?;
    if be32(head, 12) != Some(HEAD_MAGIC)
        || !be16(head, 18).is_some_and(|units| (16..=16_384).contains(&units))
    {
        return Err("invalid head table");
    }
    let glyphs = data(b"maxp")
        .and_then(|table| be16(table, 4))
        .filter(|glyphs| *glyphs > 0)
        .ok_or("invalid maxp table")?;
    let metrics = data(b"hhea")
        .and_then(|table| be16(table, 34))
        .filter(|metrics| (1..=glyphs).contains(metrics))
        .ok_or("invalid hhea table")?;
    let metrics_bytes = usize::from(metrics) * 4 + usize::from(glyphs - metrics) * 2;
    if data(b"hmtx").is_none_or(|table| table.len() < metrics_bytes) {
        return Err("invalid hmtx table");
    }
    Ok(())
}

/// The typographic family name, or the legacy one when the font has no other.
fn family_name(table: &[u8]) -> Option<String> {
    let find = |wanted: u16| {
        let count = usize::from(be16(table, 2)?);
        let strings = usize::from(be16(table, 4)?);
        (0..count).find_map(|index| {
            let record = 6 + index * 12;
            let platform = be16(table, record)?;
            // Unicode and the Windows platform both store UTF-16BE names.
            if !matches!(platform, 0 | 3) || be16(table, record + 6)? != wanted {
                return None;
            }
            let length = usize::from(be16(table, record + 8)?);
            let start = strings + usize::from(be16(table, record + 10)?);
            let raw = table.get(start..start + length)?;
            let units: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            String::from_utf16(&units)
                .ok()
                .filter(|name| !name.is_empty())
        })
    };
    find(NAME_TYPOGRAPHIC_FAMILY).or_else(|| find(NAME_LEGACY_FAMILY))
}

/// Legacy names of the middle weights carry the style ("Family SemiBold").
fn matches_family(name: &str, family: &str, weight: u16) -> bool {
    if name.eq_ignore_ascii_case(family) {
        return true;
    }
    let styles: &[&str] = match weight {
        500 => &["Medium"],
        600 => &["SemiBold", "Semi Bold", "DemiBold"],
        _ => &[],
    };
    styles
        .iter()
        .any(|style| name.eq_ignore_ascii_case(&format!("{family} {style}")))
}
