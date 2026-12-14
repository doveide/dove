//! Read-only access to 64-bit IDA database format version 6.
//!
//! The ID0 records and ID1 flags are database data, not verified original
//! executable bytes. Other database sections are not interpreted here.

mod cache;

pub use cache::query_store;
mod functions;
mod id0;
mod id1;
mod types;

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::ZlibDecoder;
use serde_json::{Value, json};

pub use id1::Range;

/// ID0 records in key order: each key and value as stored.
pub type Records = Vec<(Vec<u8>, Vec<u8>)>;

/// The maximum compressed or expanded size of one database section.
const MAX_SECTION_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug)]
struct Limit(&'static str);
impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Limit {}

/// Raw ID0 records and ID1 ranges from a version 6 64-bit database.
#[derive(Default)]
pub struct Database {
    pub records: Records,
    pub ranges: Vec<Range>,
    partial: Option<&'static str>,
}

impl Database {
    /// Open a database without changing it or creating IDA work files.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_sections(path, true, true)
    }

    fn open_sections(path: &Path, need_id0: bool, need_id1: bool) -> Result<Self> {
        let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let file_len = file.metadata()?.len();
        let mut header = [0u8; 32];
        file.read_exact(&mut header)
            .context("reading IDA database header")?;
        ensure!(&header[..4] == b"IDA2", "not a 64-bit IDA database");
        ensure!(header[4..6] == [0, 0], "invalid IDA database header");
        ensure!(
            &header[26..30] == b"\xdd\xcc\xbb\xaa",
            "invalid IDA database signature"
        );
        ensure!(
            u16::from_le_bytes([header[30], header[31]]) == 6,
            "unsupported IDA database format version (only version 6 is supported)"
        );
        let id0_offset = u64::from_le_bytes(header[6..14].try_into()?);
        let id1_offset = u64::from_le_bytes(header[14..22].try_into()?);
        ensure!(
            id0_offset != id1_offset,
            "overlapping IDA database sections"
        );
        let (records, partial) = if need_id0 {
            let id0 =
                read_section(&mut file, file_len, id0_offset).context("reading ID0 section")?;
            id0::parse(&id0).context("parsing ID0 section")?
        } else {
            (Vec::new(), None)
        };
        let ranges = if need_id1 {
            let id1 =
                read_section(&mut file, file_len, id1_offset).context("reading ID1 section")?;
            id1::parse(&id1).context("parsing ID1 section")?
        } else {
            Vec::new()
        };
        Ok(Self {
            records,
            ranges,
            partial,
        })
    }
}

/// The decompressed ID0 section of a database.
fn read_id0(path: &Path) -> Result<Vec<u8>> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let file_len = file.metadata()?.len();
    let mut header = [0u8; 32];
    file.read_exact(&mut header)
        .context("reading IDA database header")?;
    ensure!(
        &header[..4] == b"IDA2" && header[4..6] == [0, 0],
        "not a 64-bit IDA database"
    );
    ensure!(
        &header[26..30] == b"\xdd\xcc\xbb\xaa" && u16::from_le_bytes([header[30], header[31]]) == 6,
        "unsupported IDA database format"
    );
    let offset = u64::from_le_bytes(header[6..14].try_into()?);
    ensure!(
        offset != u64::from_le_bytes(header[14..22].try_into()?),
        "overlapping IDA database sections"
    );
    read_section(&mut file, file_len, offset).context("reading ID0 section")
}

const FUNCS_NETNODE: &[u8] = b"N$ funcs";

/// An address name: `.`, the address, then tag `N`.
fn is_name_key(key: &[u8]) -> bool {
    key.len() == 10 && key[0] == b'.' && key[9] == b'N'
}

/// The ID0 records `functions` and `names` read: the `$ funcs` netnode,
/// its supvals and the address names. The netnode sorts after every node
/// key, so it is found in a walk of its own where other records do not use
/// the output budget. The second walk keeps only the supvals and names.
fn claim_records(id0: &[u8], limits: id0::Limits) -> Result<(Records, Vec<&'static str>)> {
    let (mut records, first) = id0::parse_matching(id0, &|key| key == FUNCS_NETNODE, limits)?;
    let prefix = match records.as_slice() {
        [(_, value)] => <[u8; 8]>::try_from(value.as_slice()).ok().map(|node| {
            let mut prefix = [0u8; 10];
            prefix[0] = b'.';
            prefix[1..9].copy_from_slice(&u64::from_le_bytes(node).to_be_bytes());
            prefix[9] = b'S';
            prefix
        }),
        _ => None,
    };
    let keep = |key: &[u8]| is_name_key(key) || prefix.is_some_and(|p| key.starts_with(&p));
    let (rest, second) = id0::parse_matching(id0, &keep, limits)?;
    records.extend(rest);
    let mut reasons: Vec<_> = first.into_iter().collect();
    reasons.extend(second.filter(|reason| !reasons.contains(reason)));
    Ok((records, reasons))
}

/// Lazily parsed inventory of one immutable database snapshot.
#[derive(Default)]
pub struct Inventory {
    db: Database,
    records_loaded: bool,
    /// The records `functions` and `names` read, and why they are partial.
    claims: Option<Records>,
    claims_partial: Vec<&'static str>,
    ranges_loaded: bool,
    functions: Option<Vec<Value>>,
    names: Option<Vec<Value>>,
    types: Option<Vec<Value>>,
    no_til: bool,
    function_partial: Vec<&'static str>,
    name_partial: Vec<&'static str>,
    id1_partial: Option<&'static str>,
    type_partial: Option<&'static str>,
}

impl Inventory {
    /// Query the same snapshot path throughout this inventory's lifetime.
    pub fn query(
        &mut self,
        path: &Path,
        section: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        ensure!(
            matches!(
                section,
                "records" | "ranges" | "flags" | "functions" | "names" | "types"
            ),
            "unknown i64 section"
        );
        ensure!((1..=256).contains(&limit), "i64 page limit must be 1..=256");
        if section == "types" {
            if self.types.is_none() && !self.no_til && self.type_partial.is_none() {
                match read_til(path)
                    .and_then(|til| til.map(|til| types::inventory(&til)).transpose())
                {
                    Ok(Some((rows, partial))) => {
                        self.types = Some(rows);
                        self.type_partial = partial;
                    }
                    Ok(None) => self.no_til = true,
                    Err(error) => {
                        if let Some(limit) = error.downcast_ref::<Limit>() {
                            self.type_partial = Some(limit.0);
                        } else {
                            return Err(error);
                        }
                    }
                }
            }
            let mut page =
                inventory_page(section, self.types.as_deref().unwrap_or(&[]), offset, limit)?;
            if self.no_til {
                page["availability"] = json!("no_til_section");
            }
            mark_partial(
                &mut page,
                &self.type_partial.into_iter().collect::<Vec<_>>(),
            );
            return Ok(page);
        }
        let need_id0 = section == "records" && !self.records_loaded;
        if matches!(section, "functions" | "names") && self.claims.is_none() {
            match read_id0(path)
                .and_then(|id0| claim_records(&id0, id0::LIMITS).context("parsing ID0 section"))
            {
                Ok((records, reasons)) => {
                    self.claims = Some(records);
                    self.claims_partial = reasons;
                }
                Err(error) => {
                    if let Some(limit) = error.downcast_ref::<Limit>() {
                        self.claims = Some(Vec::new());
                        self.claims_partial = vec![limit.0];
                    } else {
                        return Err(error);
                    }
                }
            }
        }
        let need_id1 = matches!(section, "ranges" | "flags" | "names") && !self.ranges_loaded;
        if need_id0 {
            match Database::open_sections(path, true, false) {
                Ok(parsed) => {
                    self.db.records = parsed.records;
                    self.db.partial = parsed.partial;
                }
                Err(error) => {
                    if let Some(limit) = error.downcast_ref::<Limit>() {
                        self.db.partial = Some(limit.0);
                    } else {
                        return Err(error);
                    }
                }
            }
            self.records_loaded = true;
        }
        if need_id1 {
            match Database::open_sections(path, false, true) {
                Ok(parsed) => self.db.ranges = parsed.ranges,
                Err(error) => {
                    if let Some(limit) = error.downcast_ref::<Limit>() {
                        self.id1_partial = Some(limit.0);
                    } else {
                        return Err(error);
                    }
                }
            }
            self.ranges_loaded = true;
        }
        let db = &self.db;
        let claims = self.claims.as_deref().unwrap_or(&[]);
        if section == "functions" {
            if !claims.iter().any(|(key, _)| key == FUNCS_NETNODE) {
                let mut page = inventory_page(section, &[], offset, limit)?;
                let mut reasons = self.claims_partial.clone();
                if reasons.is_empty() {
                    reasons.push("missing_$ funcs_netnode");
                }
                mark_partial(&mut page, &reasons);
                return Ok(page);
            }
            if self.functions.is_none() {
                self.functions = Some(functions::inventory_bounded(
                    claims,
                    &mut self.function_partial,
                )?);
            }
            let mut page =
                inventory_page(section, self.functions.as_deref().unwrap(), offset, limit)?;
            let mut reasons = self.function_partial.clone();
            reasons.extend(&self.claims_partial);
            mark_partial(&mut page, &reasons);
            return Ok(page);
        }
        if section == "names" {
            if self.names.is_none() {
                self.names = Some(functions::names_bounded(
                    claims,
                    &db.ranges,
                    &mut self.name_partial,
                )?);
            }
            let mut page = inventory_page(section, self.names.as_deref().unwrap(), offset, limit)?;
            let mut reasons = self.name_partial.clone();
            reasons.extend(&self.claims_partial);
            reasons.extend(self.id1_partial);
            mark_partial(&mut page, &reasons);
            return Ok(page);
        }
        let total = match section {
            "records" => db.records.len(),
            "ranges" => db.ranges.len(),
            "flags" => db.ranges.iter().map(|range| range.flags.len()).sum(),
            _ => unreachable!(),
        };
        let start = offset.min(total);
        let mut rows = Vec::new();
        match section {
            "records" => {
                let mut size = 0usize;
                for (key, value) in db.records.iter().skip(start).take(limit) {
                    let original_size = key.len().div_ceil(3) * 4 + value.len().div_ceil(3) * 4;
                    let truncated = original_size > 240 * 1024;
                    let key_part =
                        &key[..key.len().min(if truncated { 90 * 1024 } else { key.len() })];
                    let value_part =
                        &value[..value
                            .len()
                            .min(if truncated { 90 * 1024 } else { value.len() })];
                    let encoded_size =
                        key_part.len().div_ceil(3) * 4 + value_part.len().div_ceil(3) * 4;
                    if !rows.is_empty() && size + encoded_size > 256 * 1024 {
                        break;
                    }
                    size += encoded_size;
                    let mut row = json!({"key_base64": STANDARD.encode(key_part), "value_base64": STANDARD.encode(value_part)});
                    if truncated {
                        row["truncated"] = json!(true);
                        row["key_bytes"] = json!(key.len());
                        row["value_bytes"] = json!(value.len());
                    }
                    rows.push(row);
                }
            }
            "ranges" => {
                for range in db.ranges.iter().skip(start).take(limit) {
                    rows.push(json!({"start": format!("0x{:x}", range.start), "end": format!("0x{:x}", range.end), "flags_count": range.flags.len()}));
                }
            }
            "flags" => {
                let mut skip = start;
                for range in &db.ranges {
                    if skip >= range.flags.len() {
                        skip -= range.flags.len();
                        continue;
                    }
                    for (index, flag) in range
                        .flags
                        .iter()
                        .enumerate()
                        .skip(skip)
                        .take(limit - rows.len())
                    {
                        rows.push(json!({"address": format!("0x{:x}", range.start + index as u64), "flags": flag, "initialized": flag & 0x100 != 0, "byte": flag & 0xff}));
                    }
                    skip = 0;
                    if rows.len() == limit {
                        break;
                    }
                }
            }
            _ => unreachable!(),
        }
        let next = start + rows.len();
        let mut page = json!({
            "source": "ida_database",
            "observation": "database_derived_not_original_file",
            "section": section,
            "offset": start,
            "total": total,
            "next_offset": (next < total).then_some(next),
            "rows": rows,
        });
        let reasons: Vec<_> = match section {
            "records" => db.partial.into_iter().collect(),
            "ranges" | "flags" => self.id1_partial.into_iter().collect(),
            _ => Vec::new(),
        };
        mark_partial(&mut page, &reasons);
        Ok(page)
    }
}

/// Return a bounded page of database observations.
pub fn query(path: &Path, section: &str, offset: usize, limit: usize) -> Result<Value> {
    Inventory::default().query(path, section, offset, limit)
}

fn mark_partial(page: &mut Value, reasons: &[&str]) {
    if !reasons.is_empty() {
        page["partial"] = json!(true);
        page["partial_reasons"] = json!(reasons);
    }
}

struct SizeLimit {
    size: usize,
    limit: usize,
}
impl Write for SizeLimit {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() > self.limit - self.size {
            return Err(std::io::Error::other("size limit"));
        }
        self.size += data.len();
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialized_size(value: &Value, limit: usize) -> Option<usize> {
    let mut counter = SizeLimit { size: 0, limit };
    serde_json::to_writer(&mut counter, value)
        .ok()
        .map(|()| counter.size)
}

fn inventory_page(section: &str, rows: &[Value], offset: usize, limit: usize) -> Result<Value> {
    let total = rows.len();
    let start = offset.min(total);
    let mut page = Vec::new();
    let mut size = 0usize;
    for source in rows.iter().skip(start).take(limit) {
        let (row, row_size) = if let Some(size) = serialized_size(source, 256 * 1024) {
            (source.clone(), size)
        } else {
            let mut fields = serde_json::Map::new();
            if let Some(source) = source.as_object() {
                for (key, value) in source {
                    if let Some(text) = value.as_str() {
                        let mut end = text.len().min(16 * 1024);
                        while !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        fields.insert(key.clone(), json!(&text[..end]));
                    } else if serialized_size(value, 16 * 1024).is_some() {
                        fields.insert(key.clone(), value.clone());
                    }
                }
            }
            fields.insert("truncated".into(), json!(true));
            fields.insert("reason".into(), json!("row_exceeds_response_size_limit"));
            let mut row = Value::Object(fields);
            let row_size = match serialized_size(&row, 256 * 1024) {
                Some(size) => size,
                None => {
                    row = json!({"truncated": true, "reason": "row_exceeds_response_size_limit"});
                    serialized_size(&row, 256 * 1024).unwrap()
                }
            };
            (row, row_size)
        };
        if !page.is_empty() && size + row_size > 256 * 1024 {
            break;
        }
        size += row_size;
        page.push(row);
    }
    let next = start + page.len();
    Ok(json!({
        "source": "ida_database",
        "observation": "database_derived_not_original_file",
        "section": section,
        "offset": start,
        "total": total,
        "next_offset": (next < total).then_some(next),
        "rows": page,
    }))
}

/// Exercise the three section parsers directly in the defensive-input harness.
#[doc(hidden)]
pub fn fuzz_sections(data: &[u8]) -> bool {
    let a = id0::parse(data).is_ok();
    let b = id1::parse(data).is_ok();
    let c = types::inventory(data).is_ok();
    a || b || c
}

fn read_til(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let file_len = file.metadata()?.len();
    let mut header = [0u8; 56];
    file.read_exact(&mut header)
        .context("reading IDA database header")?;
    ensure!(
        &header[..4] == b"IDA2" && header[4..6] == [0, 0],
        "not a 64-bit IDA database"
    );
    ensure!(
        &header[26..30] == b"\xdd\xcc\xbb\xaa" && u16::from_le_bytes([header[30], header[31]]) == 6,
        "unsupported IDA database format"
    );
    let offset = u64::from_le_bytes(header[48..56].try_into()?);
    if offset == 0 {
        return Ok(None);
    }
    read_section(&mut file, file_len, offset)
        .context("reading TIL section")
        .map(Some)
}

fn read_section(file: &mut File, file_len: u64, offset: u64) -> Result<Vec<u8>> {
    read_section_limited(file, file_len, offset, MAX_SECTION_BYTES)
}

fn read_section_limited(file: &mut File, file_len: u64, offset: u64, max: u64) -> Result<Vec<u8>> {
    ensure!(
        offset >= 32 && offset.checked_add(9).is_some_and(|end| end <= file_len),
        "invalid section offset"
    );
    file.seek(SeekFrom::Start(offset))?;
    let mut header = [0u8; 9];
    file.read_exact(&mut header)?;
    let length = u64::from_le_bytes(header[1..].try_into()?);
    ensure!(
        offset
            .checked_add(9)
            .and_then(|start| start.checked_add(length))
            .is_some_and(|end| end <= file_len),
        "invalid section length"
    );
    ensure!(
        matches!(header[0], 0 | 2),
        "unsupported IDA section compression {}",
        header[0]
    );
    if length > max {
        return Err(Limit("section_compressed_bytes_limit").into());
    }
    let input = file.take(length);
    let output = match header[0] {
        // A stored section is exactly its length, reserved once.
        0 => read_reserved(input, length, length)?,
        2 => read_reserved(ZlibDecoder::new(input), max + 1, length)?,
        codec => bail!("unsupported IDA section compression {codec}"),
    };
    if output.len() as u64 > max {
        return Err(Limit("section_expanded_bytes_limit").into());
    }
    Ok(output)
}

/// The most a buffer of unknown final size grows by at once.
const MAX_GROWTH: u64 = 64 * 1024 * 1024;

/// Read at most `max` bytes, reserving `first` bytes up front and then
/// growing by at most `MAX_GROWTH` at a time, where `read_to_end` would
/// double the buffer: a 512 MiB section no longer costs a 1 GiB buffer.
/// A reservation the allocator refuses fails the read with an error
/// instead of aborting the process.
fn read_reserved(mut input: impl Read, max: u64, first: u64) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut want = first.min(max);
    loop {
        reserve(&mut output, want)?;
        let read = (&mut input).take(want).read_to_end(&mut output)?;
        let remaining = max - output.len() as u64;
        if (read as u64) < want || remaining == 0 {
            return Ok(output);
        }
        want = (output.len() as u64)
            .clamp(64 * 1024, MAX_GROWTH)
            .min(remaining);
    }
}

fn reserve(buffer: &mut Vec<u8>, additional: u64) -> Result<()> {
    usize::try_from(additional)
        .ok()
        .and_then(|additional| buffer.try_reserve_exact(additional).ok())
        .with_context(|| format!("cannot reserve {additional} bytes for an IDA database section"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn with_database(bytes: &[u8], check: impl FnOnce(&Path)) {
        let path = std::env::temp_dir().join(format!(
            "zword-i64-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = File::create(&path).unwrap();
        file.write_all(bytes).unwrap();
        drop(file);
        check(&path);
        std::fs::remove_file(path).unwrap();
    }

    pub(super) fn fixture() -> Vec<u8> {
        let mut tree = vec![0; 256];
        tree[4..6].copy_from_slice(&128u16.to_le_bytes());
        tree[6..10].copy_from_slice(&1u32.to_le_bytes());
        tree[10..14].copy_from_slice(&1u32.to_le_bytes());
        tree[14..18].copy_from_slice(&1u32.to_le_bytes());
        tree[19..29].copy_from_slice(b"B-tree v2\0");
        tree[132..134].copy_from_slice(&1u16.to_le_bytes());
        tree[138..140].copy_from_slice(&100u16.to_le_bytes());
        tree[228..230].copy_from_slice(&1u16.to_le_bytes());
        tree[230] = b'k';
        tree[231..233].copy_from_slice(&1u16.to_le_bytes());
        tree[233] = b'v';

        let mut flags = vec![0; 0x4000];
        flags[..4].copy_from_slice(b"VA*\0");
        flags[4..8].copy_from_slice(&3u32.to_le_bytes());
        flags[8..12].copy_from_slice(&1u32.to_le_bytes());
        flags[12..16].copy_from_slice(&2048u32.to_le_bytes());
        flags[16..20].copy_from_slice(&2u32.to_le_bytes());
        flags[20..28].copy_from_slice(&0x1000u64.to_le_bytes());
        flags[28..36].copy_from_slice(&0x1001u64.to_le_bytes());
        flags[0x2000..0x2004].copy_from_slice(&0x190u32.to_le_bytes());

        let mut data = vec![0; 96];
        data[..4].copy_from_slice(b"IDA2");
        data[6..14].copy_from_slice(&96u64.to_le_bytes());
        data[14..22].copy_from_slice(&(96u64 + 9 + tree.len() as u64).to_le_bytes());
        data[26..30].copy_from_slice(b"\xdd\xcc\xbb\xaa");
        data[30..32].copy_from_slice(&6u16.to_le_bytes());
        for section in [&tree, &flags] {
            data.push(0);
            data.extend_from_slice(&(section.len() as u64).to_le_bytes());
            data.extend_from_slice(section);
        }
        data
    }

    /// An ID0 section whose root is one leaf page holding `records`.
    fn id0_leaf(records: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        const PAGE: usize = 2048;
        let mut id0 = vec![0; 2 * PAGE];
        id0[4..6].copy_from_slice(&(PAGE as u16).to_le_bytes());
        id0[6..10].copy_from_slice(&1u32.to_le_bytes());
        id0[10..14].copy_from_slice(&(records.len() as u32).to_le_bytes());
        id0[14..18].copy_from_slice(&1u32.to_le_bytes());
        id0[19..29].copy_from_slice(b"B-tree v2\0");
        let leaf = &mut id0[PAGE..];
        leaf[4..6].copy_from_slice(&(records.len() as u16).to_le_bytes());
        let mut at = (records.len() + 2) * 6;
        for (slot, (key, value)) in records.iter().enumerate() {
            let entry = 6 + slot * 6;
            leaf[entry + 4..entry + 6].copy_from_slice(&(at as u16).to_le_bytes());
            for part in [key, value] {
                leaf[at..at + 2].copy_from_slice(&(part.len() as u16).to_le_bytes());
                leaf[at + 2..at + 2 + part.len()].copy_from_slice(part);
                at += 2 + part.len();
            }
        }
        id0
    }

    #[test]
    fn function_records_survive_the_id0_record_cap() {
        let node = 0xff00_0000_0000_0001u64;
        let netnode = |id: u64, tag: u8, index: Option<u64>| {
            let mut key = vec![b'.'];
            key.extend(id.to_be_bytes());
            key.push(tag);
            key.extend(index.map(u64::to_be_bytes).into_iter().flatten());
            key
        };
        // Cross-references and comments of other nodes sort before the
        // function entries, and every node key sorts before `N$ funcs`.
        let mut records: Vec<_> = (0..6u64)
            .map(|index| (netnode(0x2000 + index, b'x', Some(index)), vec![1; 8]))
            .collect();
        records.push((netnode(node, b'S', Some(0x10)), vec![0x10, 0, 0x20, 0, 0]));
        records.push((netnode(0x10, b'N', None), b"entry\0".to_vec()));
        records.push((FUNCS_NETNODE.to_vec(), node.to_le_bytes().to_vec()));
        let id0 = id0_leaf(&records);
        let small = id0::Limits {
            records: 4,
            bytes: 1 << 20,
            ..id0::LIMITS
        };
        // The whole list stops at its cap before reaching `$ funcs`.
        let (all, cut) = id0::parse_matching(&id0, &|_| true, small).unwrap();
        assert!(all.len() <= 4 && cut.is_some(), "{cut:?}");
        assert!(!all.iter().any(|(key, _)| key == FUNCS_NETNODE));
        // The records functions and names read are all kept.
        let (claims, reasons) = claim_records(&id0, small).unwrap();
        assert_eq!(claims.len(), 3);
        assert!(reasons.is_empty());
        let rows = functions::inventory_bounded(&claims, &mut Vec::new()).unwrap();
        assert_eq!(
            (&rows[0]["start"], &rows[0]["name"]),
            (&json!("0x10"), &json!("entry"))
        );
        // A cap the kept records still reach is partial, with its reason,
        // and the netnode, found on its own, is not lost to it.
        let tiny = id0::Limits {
            records: 1,
            bytes: 1 << 20,
            ..id0::LIMITS
        };
        let (claims, reasons) = claim_records(&id0, tiny).unwrap();
        assert_eq!(reasons, ["id0_record_limit"]);
        assert!(claims.iter().any(|(key, _)| key == FUNCS_NETNODE));
        // Through a whole file, every section stays consistent.
        let mut bytes = fixture();
        let tree_end = 96 + 9 + 256;
        let mut data = bytes[..96].to_vec();
        data[14..22].copy_from_slice(&(105u64 + id0.len() as u64).to_le_bytes());
        data.push(0);
        data.extend((id0.len() as u64).to_le_bytes());
        data.extend(&id0);
        data.extend(bytes.split_off(tree_end));
        with_database(&data, |path| {
            let page = query(path, "functions", 0, 10).unwrap();
            assert_eq!(page["rows"][0]["name"], "entry");
            assert!(page.get("partial").is_none());
            assert_eq!(query(path, "records", 0, 1).unwrap()["total"], 9);
        });
    }

    #[test]
    fn opens_records_and_initialized_bytes_read_only() {
        let data = fixture();
        with_database(&data, |path| {
            let db = Database::open(path).unwrap();
            assert_eq!(db.records, vec![(b"k".to_vec(), b"v".to_vec())]);
            assert_eq!(db.ranges[0].start, 0x1000);
            assert_eq!(db.ranges[0].flags, [0x190]);
            assert_eq!(std::fs::read(path).unwrap(), data);
        });
    }

    #[test]
    fn query_pages_database_data_and_rejects_bad_requests() {
        with_database(&fixture(), |path| {
            let records = query(path, "records", 0, 1).unwrap();
            assert_eq!(records["rows"][0]["key_base64"], "aw==");
            assert_eq!(records["rows"][0]["value_base64"], "dg==");
            assert_eq!(records["observation"], "database_derived_not_original_file");
            assert!(records["next_offset"].is_null());
            let ranges = query(path, "ranges", 0, 1).unwrap();
            assert_eq!(ranges["rows"][0]["start"], "0x1000");
            let flags = query(path, "flags", 0, 1).unwrap();
            assert_eq!(flags["rows"][0]["address"], "0x1000");
            assert_eq!(flags["rows"][0]["initialized"], true);
            assert_eq!(flags["rows"][0]["byte"], 0x90);
            assert_eq!(query(path, "flags", 1, 1).unwrap()["rows"], json!([]));
            assert_eq!(
                query(path, "types", 0, 1).unwrap()["availability"],
                "no_til_section"
            );
            assert_eq!(query(path, "names", 0, 1).unwrap()["rows"], json!([]));
            assert_eq!(query(path, "functions", 0, 1).unwrap()["partial"], true);
            assert!(query(path, "flags", 0, 0).is_err());
            assert!(query(path, "flags", 0, 257).is_err());
            assert!(query(path, "other", 0, 1).is_err());
        });
    }

    #[test]
    fn selects_sections_and_reuses_snapshot_inventory() {
        let mut bytes = fixture();
        bytes[105 + 19] = 0xff;
        with_database(&bytes, |path| {
            let mut inventory = Inventory::default();
            assert_eq!(
                inventory.query(path, "flags", 0, 1).unwrap()["rows"][0]["byte"],
                0x90
            );
            assert!(inventory.query(path, "records", 0, 1).is_err());
            std::fs::write(path, b"changed").unwrap();
            assert_eq!(
                inventory.query(path, "flags", 0, 1).unwrap()["rows"][0]["byte"],
                0x90
            );
        });
    }

    #[test]
    fn oversized_rows_are_truncated_without_losing_pagination() {
        let rows = vec![
            json!({"name": "a".repeat(300_000)}),
            json!({"name": "next"}),
        ];
        let page = inventory_page("types", &rows, 0, 1).unwrap();
        assert_eq!(page["rows"][0]["truncated"], true);
        assert_eq!(page["rows"][0]["name"].as_str().unwrap().len(), 16 * 1024);
        assert_eq!(page["next_offset"], 1);
    }

    #[test]
    fn oversized_raw_record_is_bounded_and_pageable() {
        let mut inventory = Inventory {
            records_loaded: true,
            ..Inventory::default()
        };
        inventory.db.records = vec![
            (vec![b'k'; 300_000], b"value".to_vec()),
            (b"next".to_vec(), vec![]),
        ];
        let page = inventory
            .query(Path::new("unused"), "records", 0, 1)
            .unwrap();
        assert_eq!(page["rows"][0]["truncated"], true);
        assert_eq!(page["rows"][0]["key_bytes"], 300_000);
        assert_eq!(page["next_offset"], 1);
        assert!(serde_json::to_vec(&page).unwrap().len() < 256 * 1024);
    }

    #[test]
    fn mismatched_id0_count_is_partial_in_filtered_and_cached_answers() -> Result<()> {
        let root = crate::store::trust::tests::scratch("i64-count");
        let staging = crate::store::Materialization::new(&root)?;
        let source = staging.directory().join("count.i64");
        let mut bytes = fixture();
        // The tree has one record. Also exercise under-reporting.
        for declared in [0u32, 2] {
            bytes[105 + 10..105 + 14].copy_from_slice(&declared.to_le_bytes());
            std::fs::write(&source, &bytes)?;
            let snapshot = crate::store::snapshot_input(&source, &root, 1_000_000)?;
            let dir = crate::store::object_directory(&root, &snapshot.binary_id, false)?;
            for section in ["records", "names", "functions"] {
                // A v2 lookup cannot establish the count. Leave it alone.
                let old = dir.join(format!("i64-inventory-v2-{section}.id"));
                std::fs::write(&old, b"old lookup")?;
                let direct = query(&source, section, 0, 1)?;
                assert_eq!(direct["partial"], true, "{section}");
                assert_eq!(
                    direct["partial_reasons"],
                    json!(["id0_record_count_mismatch"])
                );
                assert_eq!(direct["total"], usize::from(section == "records"));
                let cached = query_store(&root, &snapshot.binary_id, section, 0, 1)?;
                assert_eq!(cached, direct);
                assert_eq!(std::fs::read(&old)?, b"old lookup");
            }
        }
        drop(staging);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn store_pages_survive_other_snapshots_and_detect_corruption() -> Result<()> {
        let root = crate::store::trust::tests::scratch("i64-pages");
        let staging = crate::store::Materialization::new(&root)?;
        let a = staging.directory().join("a");
        let b = staging.directory().join("b");
        let first = fixture();
        let mut second = first.clone();
        second[105 + 233] = b'w';
        std::fs::write(&a, &first)?;
        std::fs::write(&b, &second)?;
        let a = crate::store::snapshot_input(&a, &root, 1_000_000)?;
        let b = crate::store::snapshot_input(&b, &root, 1_000_000)?;
        let page_a = query_store(&root, &a.binary_id, "records", 0, 1)?;
        let page_b = query_store(&root, &b.binary_id, "records", 0, 1)?;
        assert_ne!(page_a["rows"], page_b["rows"]);
        assert_eq!(query_store(&root, &a.binary_id, "records", 0, 1)?, page_a);
        assert_eq!(query_store(&root, &a.binary_id, "records", 0, 1)?, page_a);
        let dir = crate::store::object_directory(&root, &a.binary_id, false)?;
        let stem = format!("i64-inventory-v{}-records", cache::VERSION);
        let lookup = dir.join(format!("{stem}.id"));
        let id = std::fs::read_to_string(&lookup)?;
        let pack = dir.join(format!("{stem}-{id}.bin"));
        let mut file = std::fs::OpenOptions::new().write(true).open(&pack)?;
        file.write_all(b"X")?;
        drop(file);
        let error = cache::read_page(&mut File::open(pack)?, &a.binary_id, "records", &id, 0, 1)
            .unwrap_err();
        assert_eq!(error.to_string(), "inventory chunk digest mismatch");
        assert_eq!(query_store(&root, &a.binary_id, "records", 0, 1)?, page_a);
        drop(staging);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn store_cache_rejects_redirected_lookup() -> Result<()> {
        let root = crate::store::trust::tests::scratch("i64-redirect");
        let staging = crate::store::Materialization::new(&root)?;
        let source = staging.directory().join("source");
        std::fs::write(&source, fixture())?;
        let snapshot = crate::store::snapshot_input(&source, &root, 1_000_000)?;
        let dir = crate::store::object_directory(&root, &snapshot.binary_id, false)?;
        let target = staging.directory().join("target");
        std::fs::write(&target, b"untouched")?;
        let lookup = dir.join(format!("i64-inventory-v{}-records.id", cache::VERSION));
        std::os::unix::fs::symlink(&target, lookup)?;
        assert!(query_store(&root, &snapshot.binary_id, "records", 0, 1).is_err());
        assert_eq!(std::fs::read(&target)?, b"untouched");
        drop(staging);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn section_limit_is_partial_but_bad_length_is_an_error() {
        let mut bytes = fixture();
        let length = MAX_SECTION_BYTES + 1;
        bytes[97..105].copy_from_slice(&length.to_le_bytes());
        with_database(&bytes, |path| {
            assert!(query(path, "records", 0, 1).is_err());
            let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_len(105 + length).unwrap();
            let page = query(path, "records", 0, 1).unwrap();
            assert_eq!(page["partial"], true);
            assert_eq!(page["partial_reasons"][0], "section_compressed_bytes_limit");
            assert_eq!(page["rows"], json!([]));
            let functions = query(path, "functions", 0, 1).unwrap();
            assert_eq!(
                functions["partial_reasons"],
                json!(["section_compressed_bytes_limit"])
            );
        });
    }

    #[test]
    fn expanded_section_cap_is_distinct_from_corrupt_zlib() {
        use flate2::{Compression, write::ZlibEncoder};
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&[0; 1024]).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut bytes = vec![0; 32];
        bytes.push(2);
        bytes.extend((compressed.len() as u64).to_le_bytes());
        bytes.extend(compressed);
        with_database(&bytes, |path| {
            let mut file = File::open(path).unwrap();
            let error = read_section_limited(&mut file, bytes.len() as u64, 32, 64).unwrap_err();
            assert_eq!(
                error.downcast_ref::<Limit>().unwrap().0,
                "section_expanded_bytes_limit"
            );
        });
        bytes[41] = 0xff;
        with_database(&bytes, |path| {
            let mut file = File::open(path).unwrap();
            let error = read_section_limited(&mut file, bytes.len() as u64, 32, 64).unwrap_err();
            assert!(error.downcast_ref::<Limit>().is_none());
        });
    }

    #[test]
    fn sections_are_read_into_reserved_buffers() {
        // A stored section takes exactly its length.
        let stored = vec![7u8; 3 * 1024 * 1024 + 5];
        let read = read_reserved(&stored[..], stored.len() as u64, stored.len() as u64).unwrap();
        assert_eq!((read.len(), read.capacity()), (stored.len(), stored.len()));
        // An expanded one grows in bounded steps, never doubling past its size.
        let read = read_reserved(&stored[..], u64::MAX >> 1, 1024).unwrap();
        assert_eq!(read, stored);
        assert!(read.capacity() as u64 <= stored.len() as u64 + MAX_GROWTH);
        let read = read_reserved(&stored[..], 4096, 10).unwrap();
        assert_eq!(read.len(), 4096);
        // A reservation the allocator refuses is an error, not an abort.
        let error = read_reserved(&stored[..], u64::MAX, u64::MAX).unwrap_err();
        assert!(error.to_string().starts_with("cannot reserve"), "{error}");
        assert!(error.downcast_ref::<Limit>().is_none());
    }

    #[test]
    fn til_count_cap_is_a_cached_partial_page() {
        let mut til = b"IDATIL".to_vec();
        til.extend(0x12u32.to_le_bytes());
        til.extend(0x10u32.to_le_bytes());
        til.extend([0, 0, 0, 0, 4, 1, 0, 0]);
        til.extend([0; 8]);
        til.extend(3u32.to_le_bytes());
        let record = [
            0xff, 0xff, 0xff, 0xff, b'T', 0, 1, 0, 0, 0, 0, 0, 0, 0, 0x17, 0, 0, 0, 0, 1,
        ];
        let count = 100_001u32;
        til.extend(count.to_le_bytes());
        til.extend((record.len() as u32 * count).to_le_bytes());
        for _ in 0..count {
            til.extend(record);
        }
        let mut bytes = fixture();
        let til_offset = bytes.len() as u64;
        bytes[48..56].copy_from_slice(&til_offset.to_le_bytes());
        bytes.push(0);
        bytes.extend((til.len() as u64).to_le_bytes());
        bytes.extend(til);
        with_database(&bytes, |path| {
            let mut inventory = Inventory::default();
            let page = inventory.query(path, "types", 0, 1).unwrap();
            assert_eq!(page["partial_reasons"][0], "til_record_count_limit");
            assert_eq!(page["rows"], json!([]));
            std::fs::write(path, b"changed").unwrap();
            assert_eq!(inventory.query(path, "types", 0, 1).unwrap(), page);
        });
    }

    #[test]
    fn opens_zlib_sections() {
        use flate2::{Compression, write::ZlibEncoder};
        let source = fixture();
        let tree_end = 96 + 9 + 256;
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&source[105..tree_end]).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut data = source[..96].to_vec();
        data[14..22].copy_from_slice(&(105u64 + compressed.len() as u64).to_le_bytes());
        data.push(2);
        data.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
        data.extend_from_slice(&compressed);
        data.extend_from_slice(&source[tree_end..]);
        with_database(&data, |path| {
            assert_eq!(
                Database::open(path).unwrap().records,
                vec![(b"k".to_vec(), b"v".to_vec())]
            );
        });
    }

    #[test]
    fn rejects_bad_headers_and_truncated_sections() {
        let mut data = fixture();
        data[30] = 7;
        with_database(&data, |path| assert!(Database::open(path).is_err()));
        data[30] = 6;
        data.truncate(data.len() - 1);
        with_database(&data, |path| assert!(Database::open(path).is_err()));
    }
}
