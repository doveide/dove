//! The hex view's model, without a window: bytes read in contiguous runs
//! from a start address, sixteen to a row, each run with the file offset it
//! came from; how a byte shows as text; and what the selected bytes read as.

use dove_binary::wire::bytes::HexBytes;

pub const ROW_BYTES: usize = 16;

/// Bytes read from `start` onward, with no gap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub start: u64,
    pub bytes: Vec<u8>,
    /// (index in `bytes`, file offset there), one per read.
    pieces: Vec<(usize, u64)>,
    /// A read stopped at the end of the file's bytes.
    pub ended: bool,
}

impl Run {
    pub fn new(start: u64) -> Run {
        Run { start, ..Run::default() }
    }

    /// The address the next read starts at.
    pub fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    /// Add a read; one that does not start where this run ends is refused.
    pub fn push(&mut self, read: HexBytes) -> bool {
        if read.address != self.end() {
            return false;
        }
        self.ended = read.is_short();
        self.pieces.push((self.bytes.len(), read.file_offset));
        self.bytes.extend_from_slice(&read.bytes);
        true
    }

    pub fn rows(&self) -> usize {
        self.bytes.len().div_ceil(ROW_BYTES)
    }

    pub fn row_address(&self, row: usize) -> u64 {
        self.start + (row * ROW_BYTES) as u64
    }

    /// The bytes of `row`.
    pub fn row(&self, row: usize) -> &[u8] {
        let from = (row * ROW_BYTES).min(self.bytes.len());
        &self.bytes[from..(from + ROW_BYTES).min(self.bytes.len())]
    }

    pub fn contains(&self, address: u64) -> bool {
        (self.start..self.end()).contains(&address)
    }

    /// The row holding `address`.
    pub fn row_of(&self, address: u64) -> Option<usize> {
        self.contains(address).then(|| ((address - self.start) as usize) / ROW_BYTES)
    }

    /// The file offset of the byte at `address`.
    pub fn file_offset(&self, address: u64) -> Option<u64> {
        let index = usize::try_from(address.checked_sub(self.start)?).ok().filter(|index| *index < self.bytes.len())?;
        let piece = self.pieces.partition_point(|(start, _)| *start <= index).checked_sub(1)?;
        let (start, offset) = self.pieces[piece];
        Some(offset + (index - start) as u64)
    }

    /// Up to `count` bytes from `address`.
    pub fn bytes_at(&self, address: u64, count: usize) -> &[u8] {
        let Some(index) =
            address.checked_sub(self.start).and_then(|index| usize::try_from(index).ok()).filter(|index| *index < self.bytes.len())
        else {
            return &[];
        };
        &self.bytes[index..(index + count).min(self.bytes.len())]
    }
}

/// Where reading starts for `address`: its 256-byte block, so a few rows
/// before it show too (sections start on larger boundaries).
pub fn start_for(address: u64) -> u64 {
    address & !0xff
}

/// A byte in the text column: printable ASCII as itself, anything else as `·`.
pub fn printable(byte: u8) -> char {
    if byte.is_ascii_graphic() || byte == b' ' { byte as char } else { '·' }
}

/// What the selected bytes read as (A4's inspector): the widest of 8, 4,
/// 2 or 1 bytes that fits, little-endian, signed in decimal and unsigned
/// in hexadecimal ("As int32 -490680", "As uint32 0xfff88348").
pub fn values(bytes: &[u8]) -> Vec<(String, String)> {
    let Some(width) = [8usize, 4, 2, 1].into_iter().find(|width| bytes.len() >= *width) else {
        return Vec::new();
    };
    let value = bytes[..width].iter().rev().fold(0u64, |value, byte| value << 8 | u64::from(*byte));
    let bits = width * 8;
    let signed = if bits == 64 { value as i64 } else { ((value << (64 - bits)) as i64) >> (64 - bits) };
    vec![(format!("As int{bits}"), signed.to_string()), (format!("As uint{bits}"), format!("0x{value:0digits$x}", digits = width * 2))]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(address: u64, file_offset: u64, bytes: Vec<u8>, requested: usize) -> HexBytes {
        HexBytes { address, file_offset, source_index: 0, requested_length: requested, bytes }
    }

    #[test]
    fn reads_join_into_rows_with_their_file_offsets() {
        let mut run = Run::new(0x1000);
        assert!(run.push(read(0x1000, 0x400, (0..20).collect(), 20)));
        // A read elsewhere is refused.
        assert!(!run.push(read(0x2000, 0x900, vec![1], 1)));
        // The next section's bytes come from another place in the file.
        assert!(run.push(read(0x1014, 0x800, vec![0xaa; 4], 16)));
        assert!(run.ended);
        assert_eq!(run.rows(), 2);
        assert_eq!(run.row(1), [16, 17, 18, 19, 0xaa, 0xaa, 0xaa, 0xaa]);
        assert_eq!(run.row_address(1), 0x1010);
        assert_eq!(run.row_of(0x1013), Some(1));
        assert_eq!(run.row_of(0x1018), None);
        assert_eq!(run.file_offset(0x1013), Some(0x413));
        assert_eq!(run.file_offset(0x1015), Some(0x801));
        assert_eq!(run.file_offset(0x1018), None);
        assert_eq!(run.bytes_at(0x1012, 4), [18, 19, 0xaa, 0xaa]);
        assert_eq!(run.bytes_at(0x0fff, 4), [] as [u8; 0]);
        assert_eq!(start_for(0x1_4000_1062), 0x1_4000_1000);
    }

    #[test]
    fn text_shows_printable_bytes_only() {
        assert_eq!(printable(b'A'), 'A');
        assert_eq!(printable(b' '), ' ');
        assert_eq!(printable(0), '·');
        assert_eq!(printable(0xe9), '·');
    }

    #[test]
    fn the_inspector_reads_the_widest_integer_that_fits() {
        // cmp rax, -1: 48 83 f8 ff.
        let bytes = [0x48, 0x83, 0xf8, 0xff, 0x0f, 0x84, 0xdf, 0x00];
        assert_eq!(values(&bytes[..4]), [("As int32".to_owned(), "-490680".to_owned()), ("As uint32".to_owned(), "0xfff88348".to_owned())]);
        assert_eq!(values(&bytes[..6])[1].1, "0xfff88348", "six bytes read as four");
        assert_eq!(values(&bytes)[1], ("As uint64".to_owned(), "0x00df840ffff88348".to_owned()));
        assert_eq!(values(&[0xff])[0], ("As int8".to_owned(), "-1".to_owned()));
        assert_eq!(values(&[0x90, 0x90, 0x90])[1], ("As uint16".to_owned(), "0x9090".to_owned()));
        assert!(values(&[]).is_empty());
    }
}
