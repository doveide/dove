use anyhow::{Context, Result, ensure};
use std::collections::HashSet;

// Limits apply to expanded keys as well as values, since prefix compression can
// otherwise amplify a small section into an arbitrarily large result.
pub(super) const MAX_RECORDS: usize = 2_000_000;
pub(super) const MAX_OUTPUT_BYTES: usize = 256 * 1024 * 1024;

/// How many records, and how many key and value bytes, a walk keeps.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub records: usize,
    pub bytes: usize,
    pub walk_bytes: usize,
}

pub(super) const LIMITS: Limits = Limits {
    records: MAX_RECORDS,
    bytes: MAX_OUTPUT_BYTES,
    // Allow more key bytes than the 512 MiB input so normal prefix
    // compression still works on the filtered function and name walks.
    walk_bytes: 1024 * 1024 * 1024,
};

fn u16_at(data: &[u8], offset: usize) -> Result<usize> {
    let bytes = data.get(offset..offset + 2).context("truncated ID0 u16")?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]) as usize)
}

fn u32_at(data: &[u8], offset: usize) -> Result<usize> {
    let bytes = data.get(offset..offset + 4).context("truncated ID0 u32")?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
}

fn record(page: &[u8], offset: usize, min_offset: usize) -> Result<(&[u8], &[u8])> {
    ensure!(offset >= min_offset, "ID0 record overlaps page directory");
    let key_len = u16_at(page, offset)?;
    let key_start = offset + 2;
    let key_end = key_start + key_len;
    let key = page.get(key_start..key_end).context("truncated ID0 key")?;
    let value_len = u16_at(page, key_end)?;
    let value = page
        .get(key_end + 2..key_end + 2 + value_len)
        .context("truncated ID0 value")?;
    Ok((key, value))
}

enum Item {
    Page(usize),
    Record(Vec<u8>, Vec<u8>),
}

/// Every record of the tree, in key order, up to the caps.
pub(super) fn parse(data: &[u8]) -> Result<(super::Records, Option<&'static str>)> {
    parse_matching(data, &|_| true, LIMITS)
}

/// The records whose keys `keep` accepts, in key order. The whole tree is
/// walked, each page once. Only kept records count towards the output
/// limits. The walk itself has a separate budget for expanded keys.
pub(super) fn parse_matching(
    data: &[u8],
    keep: &dyn Fn(&[u8]) -> bool,
    limits: Limits,
) -> Result<(super::Records, Option<&'static str>)> {
    ensure!(data.len() >= 64, "truncated ID0 header");
    ensure!(
        data.get(19..29) == Some(b"B-tree v2\0"),
        "unsupported ID0 B-tree version"
    );
    let page_size = u16_at(data, 4)?;
    let root = u32_at(data, 6)?;
    let declared_records = u32_at(data, 10)?;
    let page_count = u32_at(data, 14)?;
    ensure!(
        page_size >= 64 && data.len() >= page_size,
        "invalid ID0 page size"
    );
    ensure!(page_count < data.len() / page_size, "truncated ID0 pages");
    let mut partial = None;
    if root == 0 {
        ensure!(declared_records == 0, "missing ID0 root page");
        return Ok((Vec::new(), None));
    }

    let mut pending = vec![Item::Page(root)];
    let mut visited = HashSet::new();
    let mut output = Vec::new();
    let mut output_bytes = 0usize;
    let mut remaining_keys = limits.walk_bytes;
    // An inventory can select only a few keys. Compare the header with
    // everything the tree reached, including records the caller discarded.
    let mut encountered = 0usize;
    'walk: while let Some(item) = pending.pop() {
        let page_index = match item {
            Item::Record(key, value) => {
                if output.len() == limits.records {
                    partial = Some("id0_record_limit");
                    break;
                }
                output.push((key, value));
                continue;
            }
            Item::Page(index) => index,
        };
        ensure!(
            page_index != 0 && page_index < data.len() / page_size,
            "invalid ID0 page reference"
        );
        ensure!(visited.insert(page_index), "cyclic or shared ID0 page");
        ensure!(visited.len() <= page_count, "too many reachable ID0 pages");
        let page = &data[page_index * page_size..(page_index + 1) * page_size];
        let preceding = u32_at(page, 0)?;
        let count = u16_at(page, 4)?;
        let min_offset = (count + 2) * 6;
        ensure!(min_offset <= page_size, "invalid ID0 page directory");
        encountered += count;
        let mut entries = Vec::with_capacity(count);
        let mut last_key = Vec::new();
        let mut key = Vec::new();
        for i in 0..count {
            let entry = 6 + i * 6;
            let offset = u16_at(page, entry + 4)?;
            ensure!(offset != 0, "deleted ID0 record in active page");
            let (suffix, value) = record(page, offset, min_offset)?;
            let indent = if preceding == 0 {
                u16_at(page, entry)?
            } else {
                0
            };
            ensure!(indent <= last_key.len(), "invalid ID0 key prefix");
            // A filtered-out record still costs the whole expanded key.
            let Some(remaining) = remaining_keys.checked_sub(indent + suffix.len()) else {
                partial = Some("id0_key_walk_bytes_limit");
                break 'walk;
            };
            remaining_keys = remaining;
            key.clear();
            key.extend_from_slice(&last_key[..indent]);
            key.extend_from_slice(suffix);
            if preceding == 0 {
                last_key.clear();
                last_key.extend_from_slice(&key);
            }
            let child = if preceding != 0 {
                u32_at(page, entry)?
            } else {
                0
            };
            let kept = keep(&key);
            if kept {
                output_bytes = output_bytes
                    .checked_add(key.len() + value.len())
                    .context("ID0 output size overflow")?;
                if output_bytes > limits.bytes {
                    partial = Some("id0_output_bytes_limit");
                    break 'walk;
                }
            }
            entries.push((kept.then(|| (key.clone(), value.to_vec())), child));
        }
        let kept = entries
            .iter()
            .filter(|(record, _)| record.is_some())
            .count();
        if output.len() + pending.len() + kept > limits.records + page_count {
            partial = Some("id0_entry_limit");
            break;
        }
        for (record, child) in entries.into_iter().rev() {
            if child != 0 {
                pending.push(Item::Page(child));
            }
            if let Some((key, value)) = record {
                pending.push(Item::Record(key, value));
            }
        }
        if preceding != 0 {
            pending.push(Item::Page(preceding));
        }
    }
    if partial.is_none() && encountered != declared_records {
        partial = Some("id0_record_count_mismatch");
    }
    Ok((output, partial))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(pages: usize, root: u32) -> Vec<u8> {
        let mut data = vec![0; (pages + 1) * 128];
        data[4..6].copy_from_slice(&128u16.to_le_bytes());
        data[6..10].copy_from_slice(&root.to_le_bytes());
        data[14..18].copy_from_slice(&(pages as u32).to_le_bytes());
        data[19..29].copy_from_slice(b"B-tree v2\0");
        data
    }

    fn entry(page: &mut [u8], slot: usize, field: u32, offset: usize, key: &[u8], value: &[u8]) {
        let at = 6 + slot * 6;
        page[at..at + 4].copy_from_slice(&field.to_le_bytes());
        page[at + 4..at + 6].copy_from_slice(&(offset as u16).to_le_bytes());
        page[offset..offset + 2].copy_from_slice(&(key.len() as u16).to_le_bytes());
        page[offset + 2..offset + 2 + key.len()].copy_from_slice(key);
        let pos = offset + 2 + key.len();
        page[pos..pos + 2].copy_from_slice(&(value.len() as u16).to_le_bytes());
        page[pos + 2..pos + 2 + value.len()].copy_from_slice(value);
    }

    #[test]
    fn reads_index_and_prefix_compressed_leaves_in_order() {
        let mut data = tree(3, 1);
        let root = &mut data[128..256];
        root[..4].copy_from_slice(&2u32.to_le_bytes());
        root[4..6].copy_from_slice(&1u16.to_le_bytes());
        entry(root, 0, 3, 100, b"b", b"index");
        let left = &mut data[256..384];
        left[4..6].copy_from_slice(&2u16.to_le_bytes());
        entry(left, 0, 0, 90, b"a\0", b"one");
        entry(left, 1, 1, 110, b"z", b"two");
        let right = &mut data[384..512];
        right[4..6].copy_from_slice(&1u16.to_le_bytes());
        entry(right, 0, 0, 100, b"c", b"three");
        assert_eq!(
            parse(&data).unwrap().0,
            vec![
                (b"a\0".to_vec(), b"one".to_vec()),
                (b"az".to_vec(), b"two".to_vec()),
                (b"b".to_vec(), b"index".to_vec()),
                (b"c".to_vec(), b"three".to_vec())
            ]
        );
    }

    #[test]
    fn filtered_prefix_keys_count_toward_the_walk_budget() {
        let mut data = tree(1, 1);
        data[10..14].copy_from_slice(&2u32.to_le_bytes());
        let leaf = &mut data[128..256];
        leaf[4..6].copy_from_slice(&2u16.to_le_bytes());
        entry(leaf, 0, 0, 80, b"prefix1", b"");
        entry(leaf, 1, 6, 110, b"2", b"");
        let filter = |_: &[u8]| false;
        let limit = Limits {
            walk_bytes: 13,
            ..LIMITS
        };
        let (rows, cut) = parse_matching(&data, &filter, limit).unwrap();
        assert!(rows.is_empty());
        assert_eq!(cut, Some("id0_key_walk_bytes_limit"));
        let exact = Limits {
            walk_bytes: 14,
            ..LIMITS
        };
        assert_eq!(parse_matching(&data, &filter, exact).unwrap().1, None);
    }

    #[test]
    fn rejects_cycles_and_bad_prefixes() {
        let mut data = tree(1, 1);
        data[128..132].copy_from_slice(&1u32.to_le_bytes());
        assert!(parse(&data).is_err());
        data[128..132].fill(0);
        data[132..134].copy_from_slice(&1u16.to_le_bytes());
        entry(&mut data[128..256], 0, 1, 100, b"a", b"");
        assert!(parse(&data).is_err());
        assert!(parse(&data[..200]).is_err());
    }
}
