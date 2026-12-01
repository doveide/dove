//! Columns in the unit a server counts in.

use lsp_types::PositionEncodingKind;

/// What an LSP `Position.character` counts: UTF-8 bytes, UTF-16 code units
/// (the protocol's default) or characters. Negotiated at initialize; the
/// client offers all three, UTF-8 first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PositionEncoding {
    Utf8,
    #[default]
    Utf16,
    Utf32,
}

impl PositionEncoding {
    /// The encoding a server announced (`None`: it said nothing, so UTF-16).
    pub fn from_kind(kind: Option<&PositionEncodingKind>) -> Self {
        match kind.map(PositionEncodingKind::as_str) {
            Some("utf-8") => PositionEncoding::Utf8,
            Some("utf-32") => PositionEncoding::Utf32,
            _ => PositionEncoding::Utf16,
        }
    }

    pub fn kind(self) -> PositionEncodingKind {
        match self {
            PositionEncoding::Utf8 => PositionEncodingKind::UTF8,
            PositionEncoding::Utf16 => PositionEncodingKind::UTF16,
            PositionEncoding::Utf32 => PositionEncodingKind::UTF32,
        }
    }

    /// The byte index in `line` (one line, without its line break) of
    /// `column`. Columns past the end clamp to it; a column inside a
    /// character (half a surrogate pair, a byte in the middle of a UTF-8
    /// sequence) rounds down to that character's start.
    pub fn byte_of_column(self, line: &str, column: u32) -> usize {
        let column = column as usize;
        match self {
            PositionEncoding::Utf8 => line.floor_char_boundary(column.min(line.len())),
            PositionEncoding::Utf16 => {
                let mut units = 0;
                for (byte, ch) in line.char_indices() {
                    units += ch.len_utf16();
                    if units > column {
                        return byte;
                    }
                }
                line.len()
            }
            PositionEncoding::Utf32 => line.char_indices().nth(column).map_or(line.len(), |(byte, _)| byte),
        }
    }

    /// The column of byte index `byte` in `line` (clamped to the line,
    /// rounded down to a character boundary).
    pub fn column_of_byte(self, line: &str, byte: usize) -> u32 {
        let prefix = &line[..line.floor_char_boundary(byte.min(line.len()))];
        let column = match self {
            PositionEncoding::Utf8 => prefix.len(),
            PositionEncoding::Utf16 => prefix.chars().map(char::len_utf16).sum(),
            PositionEncoding::Utf32 => prefix.chars().count(),
        };
        column as u32
    }
}

#[cfg(test)]
mod tests {
    use super::PositionEncoding::{self, *};

    #[test]
    fn negotiation() {
        assert_eq!(PositionEncoding::from_kind(None), Utf16);
        assert_eq!(PositionEncoding::from_kind(Some(&Utf8.kind())), Utf8);
        assert_eq!(PositionEncoding::from_kind(Some(&Utf32.kind())), Utf32);
        assert_eq!(PositionEncoding::from_kind(Some(&"utf-7".to_owned().into())), Utf16);
    }

    #[test]
    fn columns() {
        // 'a' 1 byte, 'é' 2 bytes, '😀' 4 bytes / 2 UTF-16 units, 'b'.
        let line = "aé😀b";
        for (encoding, columns) in [
            (Utf8, [0u32, 1, 3, 7, 8]),
            (Utf16, [0, 1, 2, 4, 5]),
            (Utf32, [0, 1, 2, 3, 4]),
        ] {
            for (byte, column) in [0usize, 1, 3, 7, 8].into_iter().zip(columns) {
                assert_eq!(encoding.byte_of_column(line, column), byte, "{encoding:?} {column}");
                assert_eq!(encoding.column_of_byte(line, byte), column, "{encoding:?} {byte}");
            }
            assert_eq!(encoding.byte_of_column(line, 99), line.len());
        }
        // Half a surrogate pair and the middle of a UTF-8 sequence.
        assert_eq!(Utf16.byte_of_column(line, 3), 3);
        assert_eq!(Utf8.byte_of_column(line, 5), 3);
        assert_eq!(Utf8.column_of_byte(line, 5), 3);
    }
}
