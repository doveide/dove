//! The number of rows a PE32+ x64 file's headers declare for its exception
//! directory.
//!
//! The analyzer (which reader a function's exception metadata gets), the
//! store (which analyzer a saved graph is named with) and the sweep (which
//! profile a new plan gets) all ask this one question of the same bytes, so
//! they cannot disagree about an image.

use std::io::{Read, Seek, SeekFrom};

/// The size of data directory 3 (the exception directory) over the 12 bytes
/// of an AMD64 `RUNTIME_FUNCTION` row, read from the headers of a PE32+
/// file for machine `0x8664`. `None` for any other file and for headers
/// that end early; zero when the file declares no such directory.
///
/// Only the headers are read: what the directory holds, and whether it is
/// inside the file at all, is for the reader of its rows.
pub(crate) fn exception_directory_rows(file: &mut (impl Read + Seek)) -> Option<u64> {
    const SIGNATURE_AND_FILE_HEADER: usize = 24;
    // The optional header through its fourth data directory.
    const OPTIONAL: usize = 112 + 4 * 8;
    let mut dos = [0; 2];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut dos).ok()?;
    let mut word = [0; 4];
    file.seek(SeekFrom::Start(0x3c)).ok()?;
    file.read_exact(&mut word).ok()?;
    let mut headers = [0; SIGNATURE_AND_FILE_HEADER + OPTIONAL];
    file.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(word))))
        .ok()?;
    file.read_exact(&mut headers).ok()?;
    let u16_at = |at: usize| u16::from_le_bytes([headers[at], headers[at + 1]]);
    let u32_at = |at: usize| {
        u32::from_le_bytes([
            headers[at],
            headers[at + 1],
            headers[at + 2],
            headers[at + 3],
        ])
    };
    let optional = SIGNATURE_AND_FILE_HEADER;
    if &dos != b"MZ"
        || &headers[..4] != b"PE\0\0"
        || u16_at(4) != 0x8664
        || u16_at(optional) != 0x20b
    {
        return None;
    }
    // SizeOfOptionalHeader and NumberOfRvaAndSizes both have to reach the
    // directory for the image to declare it.
    if usize::from(u16_at(20)) < OPTIONAL || u32_at(optional + 108) < 4 {
        return Some(0);
    }
    Some(u64::from(u32_at(optional + 112 + 3 * 8 + 4)) / 12)
}

/// Whether every rule of the PE x64 exception readers reads the directory
/// of a PE32+ x64 file alike: at most [`super::LEGACY_DIRECTORY_ROWS`] rows,
/// none whose end is not after its start, and no more rows than the file
/// has bytes of executable sections. Under those, the rule of `Current`
/// (sweep v139, `UnwindRule::ANY_SIZE`) and the rules before it (sweeps
/// v124 and v138) index the same rows, so a graph those sweeps saved can
/// be the one `Current` makes. `false` when the file is not PE32+ x64 or
/// the directory cannot be read from its section's file data.
///
/// Reads the headers, the section table and, for a directory within the
/// row limit, its at most 384,000 bytes.
pub(crate) fn exception_directory_reads_alike(file: &mut (impl Read + Seek)) -> bool {
    const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
    let Some(rows) = exception_directory_rows(file) else {
        return false;
    };
    if rows > super::LEGACY_DIRECTORY_ROWS {
        return false;
    }
    if rows == 0 {
        return true;
    }
    (|| -> Option<bool> {
        let mut word = [0; 4];
        file.seek(SeekFrom::Start(0x3c)).ok()?;
        file.read_exact(&mut word).ok()?;
        let nt = u64::from(u32::from_le_bytes(word));
        let mut file_header = [0; 24];
        file.seek(SeekFrom::Start(nt)).ok()?;
        file.read_exact(&mut file_header).ok()?;
        let sections = u16::from_le_bytes([file_header[6], file_header[7]]);
        let optional_size = u16::from_le_bytes([file_header[20], file_header[21]]);
        let mut directory = [0; 8];
        file.seek(SeekFrom::Start(nt + 24 + 112 + 3 * 8)).ok()?;
        file.read_exact(&mut directory).ok()?;
        let rva = u32::from_le_bytes(directory[..4].try_into().ok()?);
        let length = rows * 12;
        let table = nt + 24 + u64::from(optional_size);
        let mut executable = 0_u64;
        let mut at = None;
        for index in 0..u64::from(sections) {
            let mut header = [0; 40];
            file.seek(SeekFrom::Start(table + 40 * index)).ok()?;
            file.read_exact(&mut header).ok()?;
            let field = |offset: usize| {
                u32::from_le_bytes(header[offset..offset + 4].try_into().expect("four bytes"))
            };
            let (virtual_size, section_rva, raw_size, raw_offset, flags) =
                (field(8), field(12), field(16), field(20), field(36));
            let data = u64::from(raw_size.min(virtual_size));
            if flags & IMAGE_SCN_MEM_EXECUTE != 0 {
                executable += data;
            }
            let start = u64::from(section_rva);
            if u64::from(rva) >= start && u64::from(rva) + length <= start + data {
                at = Some(u64::from(raw_offset) + u64::from(rva) - start);
            }
        }
        if rows > executable {
            return Some(false);
        }
        let mut bytes = vec![0; usize::try_from(length).ok()?];
        file.seek(SeekFrom::Start(at?)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        Some(bytes.chunks_exact(12).all(|row| {
            let begin = u32::from_le_bytes(row[..4].try_into().expect("four bytes"));
            let end = u32::from_le_bytes(row[4..8].try_into().expect("four bytes"));
            begin < end
        }))
    })()
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::exception_directory_rows;

    fn headers(machine: u16, magic: u16, directories: u32, size: u32) -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x80 + 24 + 240];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&0x80_u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        bytes[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
        bytes[0x94..0x96].copy_from_slice(&240_u16.to_le_bytes());
        bytes[0x98..0x9a].copy_from_slice(&magic.to_le_bytes());
        bytes[0x98 + 108..0x98 + 112].copy_from_slice(&directories.to_le_bytes());
        bytes[0x98 + 112 + 28..0x98 + 112 + 32].copy_from_slice(&size.to_le_bytes());
        bytes
    }

    #[test]
    fn the_headers_of_a_pe32_plus_x64_file_give_the_row_count() {
        let rows = |bytes: Vec<u8>| exception_directory_rows(&mut Cursor::new(bytes));
        assert_eq!(rows(headers(0x8664, 0x20b, 16, 12 * 70_000)), Some(70_000));
        assert_eq!(
            rows(headers(0x8664, 0x20b, 16, 12 * 70_000 + 11)),
            Some(70_000)
        );
        assert_eq!(rows(headers(0x8664, 0x20b, 16, 0)), Some(0));
        // Fewer than four data directories: the image declares none.
        assert_eq!(rows(headers(0x8664, 0x20b, 3, 12 * 70_000)), Some(0));
        // ARM64, PE32, no signature, truncated.
        assert_eq!(rows(headers(0xaa64, 0x20b, 16, 12 * 70_000)), None);
        assert_eq!(rows(headers(0x8664, 0x10b, 16, 12 * 70_000)), None);
        let mut unsigned = headers(0x8664, 0x20b, 16, 12 * 70_000);
        unsigned[0x80] = b'Q';
        assert_eq!(rows(unsigned), None);
        let mut short = headers(0x8664, 0x20b, 16, 12 * 70_000);
        short.truncate(0x80 + 24 + 100);
        assert_eq!(rows(short), None);
        assert_eq!(rows(Vec::new()), None);
    }
}
