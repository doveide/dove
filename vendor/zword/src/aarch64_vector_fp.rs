//! Single- and double-precision vector encodings from Arm DDI 0602.
//! https://developer.arm.com/documentation/ddi0602/latest/

use super::{Aarch64VectorFloatOp, Effect, LiftStatus, RegisterSlice};

const VECTOR_BITS: u8 = 128;

pub(super) fn lift(word: u32) -> Option<(LiftStatus, Vec<Effect>)> {
    use Aarch64VectorFloatOp::*;

    let upper = word & (1 << 30) != 0;
    let bits = if upper { VECTOR_BITS } else { 64 };
    let rd = word & 31;
    let rn = (word >> 5) & 31;
    let rm = (word >> 16) & 31;

    // FCVTN and FCVTN2 use Q to select the destination half. The mask fixes
    // sz=1 for f64-to-f32 narrowing. Both forms read the full source vector.
    if word & 0xbfff_fc00 == 0x0e61_6800 {
        return Some(vector_float(
            NarrowConvert { upper },
            bits,
            32,
            vec![vector(rn, VECTOR_BITS)],
            rd,
        ));
    }

    // Three-register encodings vary Q, sz, Rm, Rn, and Rd. Two-register
    // encodings fix bits 20:16 as part of their opcode.
    let op = match word & 0xbfa0_fc00 {
        0x0e20_d400 => Add,
        0x2e20_dc00 => Multiply,
        0x0e20_cc00 => FusedMultiplyAdd,
        _ => match word & 0xbfbf_fc00 {
            0x2ea0_f800 => Negate,
            0x0e21_a800 => ConvertToSignedNearestEven,
            _ => return None,
        },
    };

    let lane_bits = 32 << ((word >> 22) & 1);
    // sz:Q == 10 is undefined in these vector encodings.
    if lane_bits == bits {
        return None;
    }

    let source = vector(rn, bits);
    let operands = match op {
        Add | Multiply => vec![source, vector(rm, bits)],
        FusedMultiplyAdd => vec![vector(rd, bits), source, vector(rm, bits)],
        _ => vec![source],
    };
    Some(vector_float(op, bits, lane_bits, operands, rd))
}

/// Single- and double-precision vector SCVTF, UCVTF, FCVTZS and FCVTZU
/// (vector, integer) and FABD (vector), from semantic profile bit 74:
/// `0 Q U 01110 0 sz 10000 11101 10 Rn Rd` (SCVTF, UCVTF), `0 Q U 01110 1
/// sz 10000 11011 10 Rn Rd` (FCVTZS, FCVTZU) and `0 Q 1 01110 1 sz 1 Rm
/// 11010 1 Rn Rd` (FABD). sz:Q = 10 is unallocated. A vector form never
/// merges: the bits above its data size are zero.
pub(super) fn lift_conversions(word: u32) -> Option<(LiftStatus, Vec<Effect>)> {
    use Aarch64VectorFloatOp::*;

    let op = match word & 0xbfbf_fc00 {
        0x0e21_d800 => ConvertFromSigned,
        0x2e21_d800 => ConvertFromUnsigned,
        0x0ea1_b800 => ConvertToSignedTowardZero,
        0x2ea1_b800 => ConvertToUnsignedTowardZero,
        _ if word & 0xbfa0_fc00 == 0x2ea0_d400 => AbsoluteDifference,
        _ => return None,
    };
    let bits = if word & (1 << 30) != 0 {
        VECTOR_BITS
    } else {
        64
    };
    let lane_bits = 32 << ((word >> 22) & 1);
    if lane_bits == bits {
        return None;
    }
    let rd = word & 31;
    let rn = (word >> 5) & 31;
    let mut operands = vec![vector(rn, bits)];
    if op == AbsoluteDifference {
        operands.push(vector((word >> 16) & 31, bits));
    }
    Some(vector_float(op, bits, lane_bits, operands, rd))
}

fn vector_float(
    op: Aarch64VectorFloatOp,
    bits: u8,
    lane_bits: u8,
    operands: Vec<RegisterSlice>,
    rd: u32,
) -> (LiftStatus, Vec<Effect>) {
    (
        LiftStatus::Exact,
        vec![Effect::Aarch64VectorFloat {
            op,
            bits: bits.into(),
            lane_bits: lane_bits.into(),
            operands,
            destination: vector(rd, VECTOR_BITS),
        }],
    )
}

fn vector(register: u32, bits: u8) -> RegisterSlice {
    RegisterSlice {
        root: crate::ir::aarch64_v(register),
        low_bit: 0,
        bits,
    }
}

#[cfg(test)]
mod tests {
    use super::Aarch64VectorFloatOp::*;
    use super::*;

    #[test]
    fn same_width_operations_lift_each_arrangement_and_read_old_accumulator() {
        // LLVM MC encodings, including registers that alias their destination.
        for (word, op, bits, lane_bits, rd, sources) in [
            (0x0e3d_d7df, Add, 64, 32, 31, &[30, 29][..]),
            (0x4e22_d402, Add, 128, 32, 2, &[0, 2][..]),
            (0x4e62_d402, Add, 128, 64, 2, &[0, 2][..]),
            (0x2e3f_dfbe, Multiply, 64, 32, 30, &[29, 31][..]),
            (0x6e25_dc20, Multiply, 128, 32, 0, &[1, 5][..]),
            (0x6e66_dc00, Multiply, 128, 64, 0, &[0, 6][..]),
            (0x0e3e_cffd, FusedMultiplyAdd, 64, 32, 29, &[29, 31, 30][..]),
            (0x4e22_cc05, FusedMultiplyAdd, 128, 32, 5, &[5, 0, 2][..]),
            (0x4e63_cc06, FusedMultiplyAdd, 128, 64, 6, &[6, 0, 3][..]),
            (0x2ea0_f800, Negate, 64, 32, 0, &[0][..]),
            (0x6ea0_fbdf, Negate, 128, 32, 31, &[30][..]),
            (0x6ee0_f863, Negate, 128, 64, 3, &[3][..]),
            (
                0x0e21_abfe,
                ConvertToSignedNearestEven,
                64,
                32,
                30,
                &[31][..],
            ),
            (
                0x4e21_abfe,
                ConvertToSignedNearestEven,
                128,
                32,
                30,
                &[31][..],
            ),
            (
                0x4e61_a883,
                ConvertToSignedNearestEven,
                128,
                64,
                3,
                &[4][..],
            ),
        ] {
            assert_effect(
                word,
                op,
                bits,
                lane_bits,
                rd,
                sources
                    .iter()
                    .map(|&register| vector(register, bits))
                    .collect(),
            );
        }
    }

    #[test]
    fn narrowing_reads_full_width_and_distinguishes_destination_halves() {
        // Both forms work with Vd == Vn.
        assert_effect(
            0x0e61_6800,
            NarrowConvert { upper: false },
            64,
            32,
            0,
            vec![vector(0, 128)],
        );
        assert_effect(
            0x4e61_6bff,
            NarrowConvert { upper: true },
            128,
            32,
            31,
            vec![vector(31, 128)],
        );
    }

    /// Semantic profile bit 74: `scvtf v0.2d, v1.2d` 4e61d820, `ucvtf
    /// v2.4s, v3.4s` 6e21d862, `fcvtzs v4.2s, v5.2s` 0ea1b8a4, `fcvtzu
    /// v6.2d, v7.2d` 6ee1b8e6 and `fabd v0.4s, v1.4s, v2.4s` 6ea2d420; the
    /// 1d arrangement (sz:Q = 10) is unallocated.
    #[test]
    fn conversions_and_fabd_lift_each_arrangement_under_bit_74() {
        use Aarch64VectorFloatOp::*;
        let expected = |op, bits: u8, lane_bits: u8, operands: Vec<u32>, rd: u32| {
            Some(vector_float(
                op,
                bits,
                lane_bits,
                operands.into_iter().map(|n| vector(n, bits)).collect(),
                rd,
            ))
        };
        assert_eq!(
            lift_conversions(0x4e61_d820),
            expected(ConvertFromSigned, 128, 64, vec![1], 0)
        );
        assert_eq!(
            lift_conversions(0x6e21_d862),
            expected(ConvertFromUnsigned, 128, 32, vec![3], 2)
        );
        assert_eq!(
            lift_conversions(0x0ea1_b8a4),
            expected(ConvertToSignedTowardZero, 64, 32, vec![5], 4)
        );
        assert_eq!(
            lift_conversions(0x6ee1_b8e6),
            expected(ConvertToUnsignedTowardZero, 128, 64, vec![7], 6)
        );
        assert_eq!(
            lift_conversions(0x6ea2_d420),
            expected(AbsoluteDifference, 128, 32, vec![1, 2], 0)
        );
        for word in [0x0e61_d820, 0x2ee2_d420, 0x5e61_d820, 0x0e79_d820] {
            assert_eq!(lift_conversions(word), None, "{word:#x}");
        }
        // The lift of earlier profiles leaves them all opaque.
        for word in [
            0x4e61_d820,
            0x6e21_d862,
            0x0ea1_b8a4,
            0x6ee1_b8e6,
            0x6ea2_d420,
        ] {
            assert_eq!(lift(word), None, "{word:#x}");
        }
    }

    #[test]
    fn rejects_undefined_arrangements_and_nearby_encodings() {
        for word in [
            0x0e62_d402, // FADD with sz:Q = 10.
            0x2e66_dc00, // FMUL with sz:Q = 10.
            0x0e63_cc06, // FMLA with sz:Q = 10.
            0x2ee0_f863, // FNEG with sz:Q = 10.
            0x0e61_a883, // FCVTNS with sz:Q = 10.
            0x0e21_681f, // FCVTN f32 to f16.
            0x4e21_681f, // FCVTN2 f32 to f16.
            0x5e61_a8c5, // FCVTNS scalar.
            0x6e21_abfe, // FCVTNU.
            0x4e21_cbfe, // FCVTAS.
            0x4efe_cffd, // FMLS.
            0x4e7f_dfbe, // FMULX.
            0x4efd_d7df, // FSUB.
            0x6e7d_d7df, // FADDP.
            0x4ee0_fbdf, // FABS.
            0x4f82_1005, // FMLA by element.
            0x4f85_9020, // FMUL by element.
            0x0e5d_17df, // FADD FP16.
            0x2e5f_1fbe, // FMUL FP16.
            0x0e5e_0ffd, // FMLA FP16.
            0x2ef8_fbdf, // FNEG FP16.
            0x0e79_abfe, // FCVTNS FP16.
        ] {
            assert!(lift(word).is_none(), "{word:08x}");
        }
    }

    fn assert_effect(
        word: u32,
        op: Aarch64VectorFloatOp,
        bits: u8,
        lane_bits: u8,
        rd: u32,
        operands: Vec<RegisterSlice>,
    ) {
        let (status, effects) = lift(word).unwrap_or_else(|| panic!("missing lift for {word:08x}"));
        assert_eq!(status, LiftStatus::Exact);
        let [
            Effect::Aarch64VectorFloat {
                op: actual_op,
                bits: actual_bits,
                lane_bits: actual_lane_bits,
                operands: actual_operands,
                destination,
            },
        ] = effects.as_slice()
        else {
            panic!("expected exactly one vector floating-point effect for {word:08x}");
        };
        assert_eq!(*actual_op, op, "{word:08x}");
        assert_eq!(*actual_bits, u16::from(bits), "{word:08x}");
        assert_eq!(*actual_lane_bits, u16::from(lane_bits), "{word:08x}");
        assert_eq!(actual_operands, &operands, "{word:08x}");
        assert_eq!(destination.root, format!("v{rd}"), "{word:08x}");
        assert_eq!((destination.low_bit, destination.bits), (0, 128));
    }
}
