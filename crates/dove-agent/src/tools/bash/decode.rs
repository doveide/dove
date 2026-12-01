//! Turns one pipe's byte chunks into text.
//!
//! A UTF-8 character split across two chunks is held back until it is
//! complete. On Windows, a chunk that is not UTF-8 at all usually comes from a
//! native program writing in the console's legacy code page; it is decoded
//! with that code page instead of being turned into replacement characters.

const BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Default)]
pub(crate) struct Decoder {
    pending: Vec<u8>,
    started: bool,
}

impl Decoder {
    /// The text of `bytes` (with what was held back before), minus a trailing
    /// incomplete character.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        if !self.started {
            if self.pending.len() < BOM.len() && BOM.starts_with(&self.pending) {
                return String::new();
            }
            self.started = true;
            if self.pending.starts_with(BOM) {
                self.pending.drain(..BOM.len());
            }
        }
        let invalid = match std::str::from_utf8(&self.pending) {
            Ok(_) => false,
            Err(error) => error.error_len().is_some(),
        };
        if invalid && let Some(text) = legacy::decode(&self.pending) {
            self.pending.clear();
            return text;
        }
        lossy(&mut self.pending, false)
    }

    /// Whatever is still held back, at the end of the stream.
    pub(crate) fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        if let Some(text) = legacy::decode(&self.pending) {
            self.pending.clear();
            return text;
        }
        lossy(&mut self.pending, true)
    }
}

/// Decodes `pending` as UTF-8 with replacement characters for invalid
/// sequences, leaving an incomplete trailing character in `pending` unless
/// `all`.
fn lossy(pending: &mut Vec<u8>, all: bool) -> String {
    let mut out = String::with_capacity(pending.len());
    let mut rest: &[u8] = pending;
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                rest = &[];
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                out.push_str(std::str::from_utf8(&rest[..valid]).unwrap_or_default());
                match error.error_len() {
                    Some(len) => {
                        out.push(char::REPLACEMENT_CHARACTER);
                        rest = &rest[valid + len..];
                    }
                    None if all => {
                        out.push(char::REPLACEMENT_CHARACTER);
                        rest = &[];
                        break;
                    }
                    None => {
                        rest = &rest[valid..];
                        break;
                    }
                }
            }
        }
    }
    let kept = rest.len();
    pending.drain(..pending.len() - kept);
    out
}

#[cfg(windows)]
pub(crate) mod legacy {
    use windows_sys::Win32::{
        Globalization::{GetACP, GetOEMCP, MB_ERR_INVALID_CHARS, MultiByteToWideChar},
        System::Console::GetConsoleOutputCP,
    };

    const UTF8: u32 = 65001;

    /// `bytes` in the console output code page (the OEM code page when dove
    /// has no console, which is what its console children default to), else
    /// in the ANSI code page; `None` when neither decodes them cleanly.
    pub(crate) fn decode(bytes: &[u8]) -> Option<String> {
        // SAFETY: argument-less queries.
        let (console, ansi) = unsafe {
            let console = GetConsoleOutputCP();
            (if console == 0 { GetOEMCP() } else { console }, GetACP())
        };
        [console, ansi]
            .into_iter()
            .filter(|&page| page != UTF8)
            .find_map(|page| decode_code_page(page, bytes))
    }

    /// `bytes` decoded with Windows code page `page`; `None` when they are
    /// not valid in it.
    pub(crate) fn decode_code_page(page: u32, bytes: &[u8]) -> Option<String> {
        if bytes.is_empty() {
            return Some(String::new());
        }
        let len = i32::try_from(bytes.len()).ok()?;
        // SAFETY: lengths match the buffers; the first call only measures.
        unsafe {
            let needed = MultiByteToWideChar(page, MB_ERR_INVALID_CHARS, bytes.as_ptr(), len, std::ptr::null_mut(), 0);
            if needed <= 0 {
                return None;
            }
            let mut wide = vec![0u16; needed as usize];
            let written = MultiByteToWideChar(page, MB_ERR_INVALID_CHARS, bytes.as_ptr(), len, wide.as_mut_ptr(), needed);
            if written <= 0 {
                return None;
            }
            wide.truncate(written as usize);
            Some(String::from_utf16_lossy(&wide))
        }
    }
}

#[cfg(not(windows))]
pub(crate) mod legacy {
    /// Unix output is UTF-8 or nothing in particular: no fallback.
    pub(crate) fn decode(_bytes: &[u8]) -> Option<String> {
        None
    }
}
