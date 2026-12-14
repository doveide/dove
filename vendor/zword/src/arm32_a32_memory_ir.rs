//! A32 single and dual register transfers, from IR schema 61
//! (`ARM32_INDIRECT_IR_SCHEMA_VERSION`). Earlier schemas lift only the
//! literal `LDR` and the word `LDR`/`STR` with an immediate offset; the
//! rest stayed opaque, which in an ARMv7-A image such as u-boot is most of
//! its memory access.
//!
//! - `LDR`, `LDRB`, `STR`, `STRB` (Arm ARM A5.3) with an immediate offset
//!   or a register offset shifted left by 0 to 31 and added, and
//!   `LDRH`, `LDRSH`, `LDRSB`, `STRH`, `LDRD`, `STRD` (A5.2.8, extra load
//!   and store) with an immediate or an added register offset: the access
//!   at the offset, pre-indexed or post-indexed address the encoding gives,
//!   zero- or sign-extended to 32 bits for a narrow load, and with
//!   write-back the base moved by the offset. Every address is computed
//!   from the original base. A doubleword transfer moves Rt at the address
//!   and Rt+1 four bytes above.
//! - A literal load (base PC, offset addressing) reads the word-aligned PC
//!   plus 8 plus the offset.
//!
//! Only unconditional transfers are lifted: a predicated load must not be
//! evaluated when its condition fails. A load to the PC (a branch), the
//! unprivileged forms (`LDRT` and the like), a subtracted or shifted-right
//! register offset, a register offset with PC, and the register choices the
//! Arm ARM makes UNPREDICTABLE (write-back to a transferred register or to
//! PC, an odd or LR first register of a doubleword) stay unmodeled.

use super::{
    BinaryOp, Effect, LiftStatus, Lifted, Location, binary, constant, read, register,
    transfers::{address, transfer},
};

const PC: u32 = 15;
const LR: u32 = 14;

pub(super) fn lift(word: u32, pc: u64) -> Option<Lifted> {
    if word >> 28 != 0xe {
        return None;
    }
    let pre = word & 0x0100_0000 != 0;
    let add = word & 0x0080_0000 != 0;
    let writeback = !pre || word & 0x0020_0000 != 0;
    if !pre && word & 0x0020_0000 != 0 {
        return None; // LDRT, STRT and the other unprivileged forms.
    }
    let load = word & 0x0010_0000 != 0;
    let rn = (word >> 16) & 15;
    let rt = (word >> 12) & 15;
    let (bits, signed, dual, offset, load) = match word & 0x0e00_0000 {
        // Word and unsigned byte: cond 01 I P U B W L Rn Rt offset.
        0x0400_0000 | 0x0600_0000 => {
            let register_offset = word & 0x0200_0000 != 0;
            if register_offset && word & 0x10 != 0 {
                return None; // media instructions
            }
            let bits = if word & 0x0040_0000 != 0 { 8 } else { 32 };
            let offset = if register_offset {
                // Only Rm LSL #imm5 added.
                if (word >> 5) & 3 != 0 || !add {
                    return None;
                }
                Offset::Register {
                    rm: word & 15,
                    shift: (word >> 7) & 31,
                }
            } else {
                Offset::Immediate(word & 0xfff)
            };
            (bits, false, false, offset, load)
        }
        // Extra load/store: cond 000 P U I W L Rn Rt imm4H 1 op2 1 imm4L.
        0x0000_0000 if word & 0x90 == 0x90 && word & 0x60 != 0 => {
            let (bits, signed, dual) = match ((word >> 5) & 3, load) {
                (1, _) => (16, false, false),
                (2, true) => (8, true, false),
                (3, true) => (16, true, false),
                (2, false) | (3, false) => (32, false, true),
                _ => return None,
            };
            // LDRD is op2 = 2 with L = 0, STRD op2 = 3 with L = 0.
            let load = if dual { (word >> 5) & 3 == 2 } else { load };
            let offset = if word & 0x0040_0000 != 0 {
                Offset::Immediate(((word >> 4) & 0xf0) | (word & 15))
            } else {
                if (word >> 8) & 15 != 0 || !add {
                    return None;
                }
                Offset::Register {
                    rm: word & 15,
                    shift: 0,
                }
            };
            (bits, signed, dual, offset, load)
        }
        _ => return None,
    };
    finish(Transfer {
        load,
        bits,
        signed,
        dual,
        rn,
        rt,
        offset,
        pre,
        add,
        writeback,
        pc,
    })
}

#[derive(Clone, Copy)]
enum Offset {
    Immediate(u32),
    Register { rm: u32, shift: u32 },
}

struct Transfer {
    load: bool,
    bits: u16,
    signed: bool,
    dual: bool,
    rn: u32,
    rt: u32,
    offset: Offset,
    pre: bool,
    add: bool,
    writeback: bool,
    pc: u64,
}

fn finish(t: Transfer) -> Option<Lifted> {
    let Transfer {
        load,
        bits,
        signed,
        dual,
        rn,
        rt,
        offset,
        pre,
        add,
        writeback,
        pc,
    } = t;
    let rt2 = rt + 1;
    if rt == PC
        || (dual && (rt % 2 == 1 || rt == LR))
        || (writeback && (rn == PC || rn == rt || (dual && rn == rt2)))
    {
        return None;
    }
    if let Offset::Register { rm, .. } = offset
        && (rm == PC || (writeback && rm == rn))
    {
        return None;
    }
    let immediate = |value: u32| -> i64 {
        if add {
            i64::from(value)
        } else {
            -i64::from(value)
        }
    };
    // The address of the access, from the original base.
    let at = |extra: i64| match (offset, pre) {
        (Offset::Immediate(value), true) if rn == PC => {
            let base = (pc as u32).wrapping_add(8) & !3;
            address(
                None,
                None,
                0,
                Some(u64::from(
                    base.wrapping_add((immediate(value) + extra) as i32 as u32),
                )),
            )
        }
        (Offset::Immediate(value), true) => address(Some(rn), None, immediate(value) + extra, None),
        (Offset::Register { rm, shift }, true) => {
            let mut parts = address(Some(rn), Some(rm), extra, None);
            parts.scale = 1 << shift;
            parts
        }
        (_, false) => address(Some(rn), None, extra, None),
    };
    if rn == PC && (!pre || !load || matches!(offset, Offset::Register { .. })) {
        return None;
    }
    let mut effects = Vec::with_capacity(3);
    if dual {
        for (register_number, extra) in [(rt, 0), (rt2, 4)] {
            effects.extend(transfer(load, register_number, 32, false, at(extra))?.1);
        }
    } else {
        effects.extend(transfer(load, rt, bits, signed, at(0))?.1);
    }
    if writeback {
        let moved = match offset {
            Offset::Immediate(value) => binary(
                if add {
                    BinaryOp::Add
                } else {
                    BinaryOp::Subtract
                },
                read(rn),
                constant(value),
                32,
            ),
            Offset::Register { rm, shift } => binary(
                BinaryOp::Add,
                read(rn),
                binary(BinaryOp::ShiftLeft, read(rm), constant(shift), 32),
                32,
            ),
        };
        effects.push(Effect::Write {
            destination: Location::Register {
                slice: register(rn),
            },
            value: moved,
            zero_extend_upper: false,
        });
    }
    Some((LiftStatus::Exact, effects))
}

#[cfg(test)]
mod tests {
    use super::super::{
        ARM32_INDIRECT_IR_SCHEMA_VERSION, InstructionRecord, Value, lift_record, read_location,
    };
    use super::*;
    use crate::arm32::ArmMode;

    fn lifted(hex: &str, schema: u32) -> (LiftStatus, Vec<Effect>) {
        let record = InstructionRecord {
            address: 0x1000,
            size: 4,
            bytes: crate::analysis::RecordBytes::from_hex(hex).unwrap(),
            text: String::new(),
            flow: "next".into(),
            successors: smallvec::smallvec![0x1004],
            jump_table: None,
            go_call: None,
            pe_import: None,
            xbe_kernel_import: None,
            thumb_it: None,
        };
        let ir = lift_record(&record, ArmMode::Arm, schema);
        (ir.status, ir.effects)
    }

    fn mem(base: u32, index: Option<(u32, u32)>, displacement: i64, bits: u16) -> Location {
        let mut parts = address(Some(base), index.map(|(rm, _)| rm), displacement, None);
        if let Some((_, scale)) = index {
            parts.scale = scale;
        }
        Location::Memory {
            address: parts,
            bits,
        }
    }

    fn load(rt: u32, location: Location, signed: Option<bool>) -> Effect {
        let mut value = read_location(location);
        if let Some(signed) = signed {
            value = Value::Extend {
                value: Box::new(value),
                bits: 32,
                signed,
            };
        }
        Effect::Write {
            destination: Location::Register {
                slice: register(rt),
            },
            value,
            zero_extend_upper: false,
        }
    }

    fn store(location: Location, rt: u32, bits: u8) -> Effect {
        let mut slice = register(rt);
        slice.bits = bits;
        Effect::Write {
            destination: location,
            value: read_location(Location::Register { slice }),
            zero_extend_upper: false,
        }
    }

    fn moved(rn: u32, value: Value) -> Effect {
        Effect::Write {
            destination: Location::Register {
                slice: register(rn),
            },
            value,
            zero_extend_upper: false,
        }
    }

    /// Encodings from u-boot's listing (`arm-none-eabi-objdump -d`) and the
    /// assembler, with the operation the Arm ARM gives each.
    #[test]
    fn a32_transfers_are_exact_from_schema_61() {
        let add = |rn, value| binary(BinaryOp::Add, read(rn), constant(value), 32);
        for (hex, effects) in [
            // ldrb r2, [r5, #4]
            ("0420d5e5", vec![load(2, mem(5, None, 4, 8), Some(false))]),
            // strb r3, [r4, #-1]
            ("013044e5", vec![store(mem(4, None, -1, 8), 3, 8)]),
            // ldr r3, [r5, #4]!
            (
                "0430b5e5",
                vec![load(3, mem(5, None, 4, 32), None), moved(5, add(5, 4))],
            ),
            // ldr r2, [r3, r1, lsl #2]
            ("012193e7", vec![load(2, mem(3, Some((1, 4)), 0, 32), None)]),
            // ldrh ip, [r1], #2
            (
                "b2c0d1e0",
                vec![
                    load(12, mem(1, None, 0, 16), Some(false)),
                    moved(1, add(1, 2)),
                ],
            ),
            // ldrh r3, [ip, #2]!
            (
                "b230fce1",
                vec![
                    load(3, mem(12, None, 2, 16), Some(false)),
                    moved(12, add(12, 2)),
                ],
            ),
            // ldrsb r0, [r1, #3] / ldrsh r0, [r1, r2]
            ("d300d1e1", vec![load(0, mem(1, None, 3, 8), Some(true))]),
            (
                "f20091e1",
                vec![load(0, mem(1, Some((2, 1)), 0, 16), Some(true))],
            ),
            // strh r0, [r1, #-6]
            ("b60041e1", vec![store(mem(1, None, -6, 16), 0, 16)]),
            // ldrd r4, r5, [r0, #8] / strd r2, r3, [sp, #-8]!
            (
                "d840c0e1",
                vec![
                    load(4, mem(0, None, 8, 32), None),
                    load(5, mem(0, None, 12, 32), None),
                ],
            ),
            (
                "f8206de1",
                vec![
                    store(mem(13, None, -8, 32), 2, 32),
                    store(mem(13, None, -4, 32), 3, 32),
                    moved(13, binary(BinaryOp::Subtract, read(13), constant(8), 32)),
                ],
            ),
        ] {
            let (status, actual) = lifted(hex, ARM32_INDIRECT_IR_SCHEMA_VERSION);
            assert_eq!(status, LiftStatus::Exact, "{hex}");
            assert_eq!(actual, effects, "{hex}");
            let (status, _) = lifted(hex, ARM32_INDIRECT_IR_SCHEMA_VERSION - 1);
            assert_ne!(status, LiftStatus::Exact, "{hex} before schema 61");
        }
    }

    #[test]
    fn predicated_unprivileged_and_unpredictable_transfers_are_left_alone() {
        for word in [
            0x15d5_2004u32, // ldrbne r2, [r5, #4]
            0xe4f5_2004,    // ldrbt r2, [r5], #4
            0xe5b2_2004,    // ldr r2, [r2, #4]!: write-back to the loaded register
            0xe791_f102,    // ldr pc, [r1, r2, lsl #2]: a branch
            0xe711_2102,    // ldr r2, [r1, -r2, lsl #2]: a subtracted index
            0xe791_2122,    // ldr r2, [r1, r2, lsr #2]
        ] {
            assert!(lift(word, 0x1000).is_none(), "{word:08x}");
        }
        // ldrd r1, r2, [r0]: an odd first register.
        assert!(lift(0xe1c0_10d0, 0x1000).is_none());
        // ldrd lr, [r0]: LR first.
        assert!(lift(0xe1c0_e0d0, 0x1000).is_none());
    }
}
