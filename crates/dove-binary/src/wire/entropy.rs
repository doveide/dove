//! How random a section's bytes are, and whether a file looks packed. The
//! engine measures neither for PE, ELF or Mach-O, so the client does: it
//! reads a section's file bytes with `read_artifact_bytes` (sampled evenly
//! for a big section) and measures their Shannon entropy, in bits per byte
//! (0 to 8).
//!
//! A file looks packed when both of these hold:
//!
//! - **An executable section is almost random:** its entropy is at least
//!   [`RANDOM_BITS`]. Compiled x86-64 and ARM code measures about 5.5 to 6.8
//!   bits per byte, compressed or encrypted data 7.5 and up; 7.2 keeps a
//!   margin on both sides. Sections with fewer than [`MIN_SECTION_BYTES`]
//!   bytes in the file are too small to say.
//! - **Few functions for that much code:** under [`MAX_FUNCTIONS_PER_MIB`]
//!   functions per MiB of executable file bytes. Compiled code has a
//!   function every 100 to 2,000 bytes (500 to 10,000 per MiB; a small
//!   GUI program has about 3,600); an unpacking stub in front of compressed code has a
//!   handful.
//!
//! Entropy is an observation of the bytes; "packed" is an inference.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::common::reply_message;

/// The most bytes one `read_artifact_bytes` call returns.
pub const WINDOW_BYTES: u64 = 4096;
/// Windows read from one section at most: a section up to 64 KiB is read
/// whole, a bigger one in this many windows spread evenly over it. 64 KiB of
/// samples measure entropy to within a few thousandths of a bit.
pub const MAX_WINDOWS: u64 = 16;
/// Entropy from which an executable section reads as almost random.
pub const RANDOM_BITS: f64 = 7.2;
/// Executable sections smaller than this in the file are not judged.
pub const MIN_SECTION_BYTES: u64 = 4096;
/// Functions per MiB of executable bytes under which code reads as too
/// sparse for compiled code.
pub const MAX_FUNCTIONS_PER_MIB: f64 = 64.;

const MIB: f64 = 1024. * 1024.;

/// The Shannon entropy of `counts` (a byte histogram), in bits per byte;
/// `None` with no bytes.
pub fn shannon(counts: &[u64; 256]) -> Option<f64> {
    let total: u64 = counts.iter().sum();
    if total == 0 {
        return None;
    }
    let total = total as f64;
    let bits = counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            let p = *count as f64 / total;
            -p * p.log2()
        })
        .sum::<f64>();
    Some(bits.clamp(0., 8.))
}

/// Add `bytes` to the histogram `counts`.
pub fn tally(counts: &mut [u64; 256], bytes: &[u8]) {
    for byte in bytes {
        counts[usize::from(*byte)] += 1;
    }
}

/// The windows (file offset, length) to read of a section that holds
/// `size` bytes from file offset `offset`: all of it up to
/// [`MAX_WINDOWS`] windows, else that many spread evenly from its start to
/// its end.
pub fn sample_windows(offset: u64, size: u64) -> Vec<(u64, u64)> {
    if size == 0 {
        return Vec::new();
    }
    let whole = size.div_ceil(WINDOW_BYTES);
    if whole <= MAX_WINDOWS {
        return (0..whole).map(|ix| (offset + ix * WINDOW_BYTES, WINDOW_BYTES.min(size - ix * WINDOW_BYTES))).collect();
    }
    // The last window ends at the section's end.
    let span = size - WINDOW_BYTES;
    (0..MAX_WINDOWS).map(|ix| (offset + span * ix / (MAX_WINDOWS - 1), WINDOW_BYTES)).collect()
}

/// `read_artifact_bytes` arguments for one window.
pub fn window_arguments(binary_id: &str, offset: u64, length: u64) -> Value {
    json!({"binary_id": binary_id, "offset": offset, "length": length.min(WINDOW_BYTES)})
}

/// The bytes of a `read_artifact_bytes` reply.
pub fn window_bytes(reply: &Value) -> Result<Vec<u8>, String> {
    let data = reply["data_base64"].as_str().ok_or_else(|| reply_message(reply, "The reply holds no bytes."))?;
    STANDARD.decode(data).map_err(|_| "The reply's bytes are not base64.".to_owned())
}

/// What is known of one section for the verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionEntropy {
    pub name: String,
    pub executable: bool,
    /// Bytes the section holds in the file.
    pub file_size: u64,
    /// Bits per byte, once measured.
    pub entropy: Option<f64>,
}

/// Why a file looks packed.
#[derive(Debug, Clone, PartialEq)]
pub struct Packed {
    /// Functions the analysis found.
    pub functions: u64,
    /// Executable bytes in the file.
    pub code_bytes: u64,
    /// The executable sections that are almost random, and their entropy.
    pub random: Vec<(String, f64)>,
}

/// Whether the file looks packed, from its sections and the number of
/// functions found (see the module documentation for the thresholds).
/// `None` while an executable section is not measured yet.
pub fn looks_packed(sections: &[SectionEntropy], functions: u64) -> Option<Packed> {
    let code: Vec<&SectionEntropy> = sections.iter().filter(|section| section.executable && section.file_size > 0).collect();
    if code.iter().any(|section| section.entropy.is_none() && section.file_size >= MIN_SECTION_BYTES) {
        return None;
    }
    let code_bytes: u64 = code.iter().map(|section| section.file_size).sum();
    let random: Vec<(String, f64)> = code
        .iter()
        .filter(|section| section.file_size >= MIN_SECTION_BYTES)
        .filter_map(|section| Some((section.name.clone(), section.entropy.filter(|bits| *bits >= RANDOM_BITS)?)))
        .collect();
    let sparse = (functions as f64) < MAX_FUNCTIONS_PER_MIB * (code_bytes as f64 / MIB);
    (!random.is_empty() && sparse).then_some(Packed { functions, code_bytes, random })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn histogram(bytes: &[u8]) -> [u64; 256] {
        let mut counts = [0; 256];
        tally(&mut counts, bytes);
        counts
    }

    #[test]
    fn entropy_runs_from_one_value_to_every_value() {
        assert_eq!(shannon(&[0; 256]), None);
        assert_eq!(shannon(&histogram(&[0x90; 4096])), Some(0.));
        let every: Vec<u8> = (0..=255).cycle().take(256 * 16).collect();
        assert!((shannon(&histogram(&every)).unwrap() - 8.).abs() < 1e-9);
        // Two values, equally often: one bit.
        let two: Vec<u8> = [0u8, 1].iter().copied().cycle().take(1000).collect();
        assert!((shannon(&histogram(&two)).unwrap() - 1.).abs() < 1e-9);
        // Four values with p = 1/2, 1/4, 1/8, 1/8: 1.75 bits.
        let mut skewed = vec![0u8; 4];
        skewed.extend([1, 1, 2, 3]);
        assert!((shannon(&histogram(&skewed)).unwrap() - 1.75).abs() < 1e-9);
    }

    #[test]
    fn a_small_section_is_read_whole_and_a_big_one_sampled_to_its_end() {
        assert_eq!(sample_windows(0x400, 0), vec![]);
        assert_eq!(sample_windows(0x400, 5000), vec![(0x400, 4096), (0x400 + 4096, 904)]);
        assert_eq!(sample_windows(0, 16 * 4096).len(), 16);
        let big = sample_windows(0x1000, 2 * 1024 * 1024);
        assert_eq!(big.len(), MAX_WINDOWS as usize);
        assert_eq!(big[0], (0x1000, 4096));
        assert_eq!(big.last().unwrap().0 + 4096, 0x1000 + 2 * 1024 * 1024, "the last window ends at the section's end");
        assert!(big.windows(2).all(|pair| pair[1].0 >= pair[0].0 + 4096), "windows do not overlap");
    }

    #[test]
    fn a_window_reply_decodes() {
        assert_eq!(window_bytes(&json!({"status": "complete", "data_base64": "kJDD"})).unwrap(), vec![0x90, 0x90, 0xc3]);
        assert!(window_bytes(&json!({"status": "failed", "message": "offset exceeds artifact size 10"})).is_err());
        assert_eq!(window_arguments("ab", 8192, 10_000)["length"], 4096);
    }

    fn section(name: &str, executable: bool, file_size: u64, entropy: Option<f64>) -> SectionEntropy {
        SectionEntropy { name: name.into(), executable, file_size, entropy }
    }

    #[test]
    fn compiled_code_does_not_look_packed() {
        // An ordinary program: 522 functions in 148 KB of code at 6.3 bits.
        let program = [section(".text", true, 148 * 1024, Some(6.3)), section(".rsrc", false, 84 * 1024, Some(7.9))];
        assert_eq!(looks_packed(&program, 522), None);
        // Random-looking data outside the code says nothing.
        assert_eq!(looks_packed(&[section(".text", true, 2 << 20, Some(6.1)), section(".data", false, 1 << 20, Some(7.99))], 3), None);
    }

    #[test]
    fn random_code_with_few_functions_looks_packed() {
        let upx = [section("UPX0", true, 0, None), section("UPX1", true, 2_200_000, Some(7.9)), section(".rsrc", false, 4096, Some(4.))];
        let packed = looks_packed(&upx, 12).unwrap();
        assert_eq!(packed, Packed { functions: 12, code_bytes: 2_200_000, random: vec![("UPX1".into(), 7.9)] });
    }

    #[test]
    fn both_signs_are_needed() {
        // Random but dense: an encrypted blob in a big, well-understood file.
        assert_eq!(looks_packed(&[section(".text", true, 1 << 20, Some(7.5))], 2_000), None);
        // Sparse but ordinary code: a small hand-written program.
        assert_eq!(looks_packed(&[section(".text", true, 1 << 20, Some(6.0))], 3), None);
        // Too small to judge.
        assert_eq!(looks_packed(&[section(".text", true, 2048, Some(7.9))], 0), None);
    }
}
