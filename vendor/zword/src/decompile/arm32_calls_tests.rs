//! Tests of the direct-call index of ARM32 images (`arm32_calls`).

use super::Arm32Calls;
use crate::arm32::ArmMode;

/// Little-endian bytes of Thumb halfwords.
fn thumb(halfwords: &[u16]) -> Vec<u8> {
    halfwords.iter().flat_map(|h| h.to_le_bytes()).collect()
}

/// Little-endian bytes of A32 words.
fn a32(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

#[test]
fn a_thumb_bl_enters_thumb_code_at_its_destination() {
    // 0x1000: bl 0x1010; nop; ... (0x1010 is in the segment)
    let mut halfwords = vec![0xf000, 0xf806, 0xbf00];
    halfwords.resize(16, 0xbf00);
    let calls = Arm32Calls::of_bytes(0x1000, &thumb(&halfwords), true);
    assert!(calls.called(0x1010, ArmMode::Thumb));
    // Only the call's own destination, and only in the set it enters.
    assert!(!calls.called(0x1010, ArmMode::Arm));
    assert!(!calls.called(0x1004, ArmMode::Thumb));
}

#[test]
fn the_second_halfword_of_a_wide_instruction_is_not_read_as_one() {
    // 0x1000: ldr.w r0, [r1] with a second halfword of 0xf000, then a
    // halfword 0xf806 and padding. Read from 0x1002, `f000 f806` would be a
    // `bl 0x1010`; the sweep reads `f8d1 f000` as one instruction.
    let mut halfwords = vec![0xf8d1, 0xf000, 0xf806, 0xbf00];
    halfwords.resize(16, 0xbf00);
    let calls = Arm32Calls::of_bytes(0x1000, &thumb(&halfwords), true);
    assert_eq!(calls, Arm32Calls::default());
}

#[test]
fn the_shared_limit_applies_before_growing_either_vector() {
    let mut calls = Arm32Calls::default();
    let block = thumb(&[0xf000, 0xf806, 0xf000, 0xe806]);
    assert_eq!(calls.scan::<2>(0x1000, &block, true, &|_| true), Some(()));
    assert_eq!(calls.thumb, [0x1010]);
    assert_eq!(calls.arm, [0x1014]);
    let saved = calls.clone();
    // Neither a rejected candidate nor a duplicate may allocate a new row.
    assert_eq!(calls.scan::<2>(0x1000, &block, true, &|_| false), Some(()));
    assert_eq!(calls.scan::<2>(0x1000, &block, true, &|_| true), None);
    assert_eq!(
        calls.scan::<2>(0x2000, &a32(&[0xeb00_0002]), false, &|_| true),
        None
    );
    assert_eq!(calls, saved);
    let mut one = Arm32Calls::default();
    assert_eq!(one.scan::<1>(0x1000, &block, true, &|_| true), None);
    assert_eq!(one.thumb, [0x1010]);
    assert!(one.arm.is_empty());
    assert_eq!(one.scan::<2>(u64::MAX - 1, &block, true, &|_| true), None);
}

#[test]
fn a_destination_outside_the_code_is_not_kept() {
    // bl 0x2000 from a segment that ends at 0x1020.
    let mut halfwords = vec![0xf000, 0xfffe];
    halfwords.resize(16, 0xbf00);
    let calls = Arm32Calls::of_bytes(0x1000, &thumb(&halfwords), true);
    assert!(!calls.called(0x2000, ArmMode::Thumb));
}

#[test]
fn a32_calls_are_read_unless_the_core_runs_thumb_only() {
    // 0x2000: bl 0x2010 (0xeb000002), then nops (0xe320f000).
    let mut words = vec![0xeb00_0002];
    words.resize(8, 0xe320_f000);
    let bytes = a32(&words);
    let calls = Arm32Calls::of_bytes(0x2000, &bytes, false);
    assert!(calls.called(0x2010, ArmMode::Arm));
    assert!(!calls.called(0x2010, ArmMode::Thumb));
    let thumb_only = Arm32Calls::of_bytes(0x2000, &bytes, true);
    assert!(!thumb_only.called(0x2010, ArmMode::Arm));
}

#[test]
fn blx_enters_the_other_instruction_set() {
    // Thumb 0x1000: blx 0x1010 (first f000, second e806: the A32
    // destination is pc 0x1004, aligned down to a word, plus 0xc).
    let mut halfwords = vec![0xf000, 0xe806];
    halfwords.resize(16, 0xbf00);
    let calls = Arm32Calls::of_bytes(0x1000, &thumb(&halfwords), true);
    assert!(calls.called(0x1010, ArmMode::Arm));
    assert!(!calls.called(0x1010, ArmMode::Thumb));
    // A32 0x2000: blx 0x2012 (0xfb000002: H = 1 adds two bytes) enters
    // Thumb code.
    let mut words = vec![0xfb00_0002];
    words.resize(8, 0xe320_f000);
    let calls = Arm32Calls::of_bytes(0x2000, &a32(&words), false);
    assert!(calls.called(0x2012, ArmMode::Thumb));
}
