use iced_x86::FlowControl;
use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::{DecodeError, InstDecoder, Instruction, Opcode, Operand};

pub(crate) const INSTRUCTION_BYTES: usize = 4;

pub(crate) fn is_aarch64(architecture: &str) -> bool {
    matches!(architecture, "aarch64" | "aarch64_ilp32")
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Instruction, DecodeError> {
    // A64 instruction fetches are always little-endian. An ELF data byte
    // order flag does not change the order of these instruction bytes.
    InstDecoder::default().decode(&mut U8Reader::new(bytes))
}

/// One A64 word of arm64e.x1 code: the encodings of `crate::aarch64_ext`
/// first, then the vendored decoder, whose reading of the PC-relative
/// PAuth_LR forms is corrected.
pub(crate) fn decode_x1(bytes: &[u8]) -> crate::analysis::DecodedInstruction {
    use crate::analysis::DecodedInstruction;
    if let Ok(word) = <[u8; INSTRUCTION_BYTES]>::try_from(bytes) {
        let word = u32::from_le_bytes(word);
        if let Some(instruction) = crate::aarch64_ext::decode(word) {
            return DecodedInstruction::Aarch64Ext(instruction);
        }
        if let Some(instruction) = crate::aarch64_ext::corrected(word) {
            return DecodedInstruction::Aarch64(Ok(instruction), INSTRUCTION_BYTES);
        }
    }
    DecodedInstruction::Aarch64(decode(bytes), bytes.len())
}

pub(crate) fn flow(instruction: &Instruction) -> Option<FlowControl> {
    Some(match instruction.opcode {
        Opcode::B | Opcode::Bcc(14..=15) | Opcode::BCcc(14..=15) => {
            FlowControl::UnconditionalBranch
        }
        Opcode::BL => FlowControl::Call,
        Opcode::Bcc(_)
        | Opcode::BCcc(_)
        | Opcode::CBZ
        | Opcode::CBNZ
        | Opcode::TBZ
        | Opcode::TBNZ => FlowControl::ConditionalBranch,
        Opcode::BR | Opcode::BRAA | Opcode::BRAAZ | Opcode::BRAB | Opcode::BRABZ => {
            FlowControl::IndirectBranch
        }
        Opcode::BLR | Opcode::BLRAA | Opcode::BLRAAZ | Opcode::BLRAB | Opcode::BLRABZ => {
            FlowControl::IndirectCall
        }
        Opcode::RET
        | Opcode::RETAA
        | Opcode::RETAB
        | Opcode::RETAASPPC
        | Opcode::RETABSPPC
        | Opcode::RETAASPPCR
        | Opcode::RETABSPPCR => FlowControl::Return,
        // Exception return may transfer to a different instruction stream.
        Opcode::ERET | Opcode::ERETAA | Opcode::ERETAB | Opcode::DRPS => {
            FlowControl::IndirectBranch
        }
        Opcode::UDF
        | Opcode::SVC
        | Opcode::HVC
        | Opcode::SMC
        | Opcode::BRK
        | Opcode::HLT
        | Opcode::DCPS1
        | Opcode::DCPS2
        | Opcode::DCPS3 => FlowControl::Exception,
        Opcode::Invalid => return None,
        _ => FlowControl::Next,
    })
}

pub(crate) fn direct_target(address: u64, instruction: &Instruction) -> Option<u64> {
    instruction.operands.iter().find_map(|operand| {
        if let Operand::PCOffset(offset) = operand {
            Some(address.wrapping_add_signed(*offset))
        } else {
            None
        }
    })
}

/// A canonical frame record, optionally preceded by landing-pad and PAC hints.
/// This is speculative entry evidence, independent of the decoder. In
/// arm64e.x1 code (`arm64e_x1`) the return address may also be signed with
/// the FEAT_PAuth_LR forms PACIASPPC and PACIBSPPC, which arm64e.x1
/// functions use where arm64e functions use PACIASP and PACIBSP.
pub(crate) fn frame_sequence(bytes: &[u8], arm64e_x1: bool) -> Option<usize> {
    fn word(bytes: &[u8]) -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?))
    }

    let mut frame = 0;
    if matches!(word(bytes)?, 0xd503245f | 0xd50324df) {
        frame += INSTRUCTION_BYTES;
    }
    let sign = word(&bytes[frame..])?;
    if matches!(sign, 0xd503233f | 0xd503237f)
        || (arm64e_x1 && matches!(sign, 0xdac1a3fe | 0xdac1a7fe))
    {
        frame += INSTRUCTION_BYTES;
    }
    let save = word(&bytes[frame..])?;
    let setup = word(&bytes[frame + INSTRUCTION_BYTES..])?;
    // STP x29, x30, [sp, #-offset]!; MOV x29, sp
    (save & 0xffe0_7fff == 0xa9a0_7bfd && setup == 0x9100_03fd).then_some(frame)
}

#[cfg(test)]
mod arm64e_x1_tests {
    use super::*;
    use crate::analysis::{DecodedInstruction, InstructionDecoder, InstructionSet};

    fn decoded(word: u32, address: u64, x1: bool) -> DecodedInstruction {
        let bytes = word.to_le_bytes();
        InstructionDecoder::new(InstructionSet::Aarch64, &bytes, address)
            .with_arm64e_x1(x1)
            .decode()
    }

    #[test]
    fn the_x1_decoder_reads_what_the_vendored_one_rejects() {
        // smax x10, x9, x10; addpt x27, x26, x8, lsl #3; cbgt x3, x2, $-0x4
        for word in [0x9aca_612a_u32, 0x9a08_2f5b, 0xf402_3fe3] {
            assert!(matches!(
                decoded(word, 0x1000, false),
                DecodedInstruction::Aarch64(Err(_), 4)
            ));
            assert!(matches!(
                decoded(word, 0x1000, true),
                DecodedInstruction::Aarch64Ext(_)
            ));
        }
        let mut formatter = None;
        let smax = decoded(0x9aca_612a, 0x1000, true);
        assert_eq!(smax.flow(), Some(FlowControl::Next));
        assert_eq!(smax.text(&mut formatter), "smax x10, x9, x10");
        // CMPBR is a conditional branch with a direct target.
        let branch = decoded(0xf402_3fe3, 0x1000, true);
        assert_eq!(branch.flow(), Some(FlowControl::ConditionalBranch));
        assert_eq!(branch.direct_target(0x1000), Some(0x0ffc));
        // A word both decoders read is decoded alike.
        let add = 0x8b08_0020;
        assert_eq!(
            decoded(add, 0x1000, true).text(&mut formatter),
            decoded(add, 0x1000, false).text(&mut formatter)
        );
    }

    #[test]
    fn pauth_lr_offsets_and_xzr_are_corrected_on_x1_only() {
        let mut formatter = None;
        // retabsppc $-0x238 (objdump); the vendored decoder reads the
        // offset as -((0xffff - imm16) << 2).
        let retab = decoded(0x5520_11df, 0x4000, true);
        assert_eq!(retab.flow(), Some(FlowControl::Return));
        assert_eq!(retab.direct_target(0x4000), Some(0x4000 - 0x238));
        assert_ne!(
            decoded(0x5520_11df, 0x4000, false).direct_target(0x4000),
            Some(0x4000 - 0x238)
        );
        // autibsppcr xzr
        let text = decoded(0xdac1_97fe, 0x4000, true).text(&mut formatter);
        assert!(text.ends_with("xzr"), "{text}");
        let text = decoded(0xdac1_97fe, 0x4000, false).text(&mut formatter);
        assert!(text.ends_with("sp"), "{text}");
    }

    #[test]
    fn a_pac_lr_signed_frame_is_entry_evidence_in_x1_code_only() {
        let frame = |sign: u32| -> Vec<u8> {
            [sign, 0xa9bf_7bfd, 0x9100_03fd]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect()
        };
        assert_eq!(frame_sequence(&frame(0xd503_237f), false), Some(4));
        assert_eq!(frame_sequence(&frame(0xd503_237f), true), Some(4));
        for sign in [0xdac1_a3fe, 0xdac1_a7fe] {
            assert_eq!(frame_sequence(&frame(sign), true), Some(4));
            assert_eq!(frame_sequence(&frame(sign), false), None);
        }
    }
}
