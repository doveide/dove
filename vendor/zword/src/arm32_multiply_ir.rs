//! Integer multiplication and division, from IR schema 61
//! (`ARM32_INDIRECT_IR_SCHEMA_VERSION`). Earlier schemas leave these
//! instructions opaque.
//!
//! - `MUL`, `MLA` and `MLS` (T32, and A32 under any condition): the low 32
//!   bits of `Rn * Rm`, plus or minus `Ra`. The low half of a product does
//!   not depend on signedness. A32 `MULS` and `MLAS` set N and Z from the
//!   result and keep C and V (ARMv6 and later).
//! - `UMULL`, `SMULL`, `UMLAL` and `SMLAL` (T32, and A32 under any
//!   condition, without S): the 64-bit product of the zero- or
//!   sign-extended operands, plus `RdHi:RdLo` for the accumulating forms;
//!   `RdLo` receives its low word and `RdHi` its high word. All inputs are
//!   read before either write.
//! - `UDIV` and `SDIV` (T32, and unconditional A32): the quotient rounded
//!   toward zero (`Effect::Aarch64Divide`, whose semantics are the Arm
//!   ARM's for these instructions). A zero divisor yields zero, which is the
//!   result when M-profile `CCR.DIV_0_TRP` (or R-profile `SCTLR.DZ`) is
//!   clear; with it set the instruction faults, which is outside the
//!   successful path the IR models. `SDIV` of `0x80000000` by -1 is
//!   `0x80000000`.
//!
//! The Arm ARM makes these encodings UNPREDICTABLE with SP or PC as an
//! operand (T32), PC as an operand (A32), or `RdHi == RdLo`; those, and the
//! halfword and long halfword multiplies, stay unmodeled.

use super::{
    ArmMode, BinaryOp, Effect, FlagRule, LiftStatus, Lifted, Value, binary, conditional_write,
    constant, read, register, write,
};

const SP: u32 = 13;
const PC: u32 = 15;
const AL: u8 = 14;

enum Multiply {
    /// `Rd = Rn * Rm (+/- Ra)`; `sets_flags` for A32 `MULS` and `MLAS`.
    Word {
        rd: u32,
        rn: u32,
        rm: u32,
        accumulate: Option<(u32, BinaryOp)>,
        sets_flags: bool,
    },
    /// `RdHi:RdLo = Rn * Rm (+ RdHi:RdLo)`.
    Long {
        rd_lo: u32,
        rd_hi: u32,
        rn: u32,
        rm: u32,
        signed: bool,
        accumulate: bool,
    },
    Divide {
        rd: u32,
        rn: u32,
        rm: u32,
        signed: bool,
    },
}

pub(super) fn lift(mode: ArmMode, bytes: &[u8]) -> Option<Lifted> {
    let (operation, condition) = match (mode, bytes) {
        (ArmMode::Thumb, &[b0, b1, b2, b3]) => (
            decode_t32(u16::from_le_bytes([b0, b1]), u16::from_le_bytes([b2, b3]))?,
            AL,
        ),
        (ArmMode::Arm, &[b0, b1, b2, b3]) => {
            let word = u32::from_le_bytes([b0, b1, b2, b3]);
            let condition = (word >> 28) as u8;
            if condition == 15 {
                return None;
            }
            (decode_a32(word)?, condition)
        }
        _ => return None,
    };
    lift_operation(operation, condition)
}

/// The register writes of a multiply inside a Thumb IT block, which the IT
/// lifter predicates: `MUL`, `MLA` and `MLS` only.
pub(super) fn lift_in_it(bytes: &[u8]) -> Option<Lifted> {
    let [b0, b1, b2, b3] = *bytes else {
        return None;
    };
    match decode_t32(u16::from_le_bytes([b0, b1]), u16::from_le_bytes([b2, b3]))? {
        operation @ Multiply::Word { .. } => lift_operation(operation, AL),
        _ => None,
    }
}

fn lift_operation(operation: Multiply, condition: u8) -> Option<Lifted> {
    match operation {
        Multiply::Word {
            rd,
            rn,
            rm,
            accumulate,
            sets_flags,
        } => {
            let product = binary(BinaryOp::Multiply, read(rn), read(rm), 32);
            let (value, flags) = match accumulate {
                None => (product.clone(), (BinaryOp::Multiply, read(rn), read(rm))),
                Some((ra, BinaryOp::Add)) => (
                    binary(BinaryOp::Add, product.clone(), read(ra), 32),
                    (BinaryOp::Add, product, read(ra)),
                ),
                Some((ra, op)) => (
                    binary(op, read(ra), product, 32),
                    (op, read(ra), constant(0)),
                ),
            };
            if !sets_flags {
                return conditional_write(rd, value, condition);
            }
            // MULS and MLAS: N and Z from the result, C and V kept. Only
            // the unconditional forms; MLS has no S form.
            if condition != AL || !matches!(flags.0, BinaryOp::Multiply | BinaryOp::Add) {
                return None;
            }
            let (_, mut effects) = write(rd, value, false)?;
            effects.push(Effect::Flags {
                op: flags.0,
                rule: FlagRule::Arm32LogicKeepCv,
                left: flags.1,
                right: flags.2,
                bits: 32,
            });
            Some((LiftStatus::Exact, effects))
        }
        Multiply::Long {
            rd_lo,
            rd_hi,
            rn,
            rm,
            signed,
            accumulate,
        } => {
            let extend = |register| Value::Extend {
                value: Box::new(read(register)),
                bits: 64,
                signed,
            };
            let mut value = binary(BinaryOp::Multiply, extend(rn), extend(rm), 64);
            if accumulate {
                let addend = binary(
                    BinaryOp::Or,
                    Value::Extend {
                        value: Box::new(read(rd_lo)),
                        bits: 64,
                        signed: false,
                    },
                    binary(
                        BinaryOp::ShiftLeft,
                        Value::Extend {
                            value: Box::new(read(rd_hi)),
                            bits: 64,
                            signed: false,
                        },
                        constant64(32),
                        64,
                    ),
                    64,
                );
                value = binary(BinaryOp::Add, value, addend, 64);
            }
            // A write to a 32-bit register keeps the low 32 bits of its
            // value (as a predicated write's select does): RdLo takes the
            // sum, RdHi the sum shifted down by 32.
            let high = binary(BinaryOp::ShiftRight, value.clone(), constant64(32), 64);
            let low = value;
            let mut effects = conditional_write(rd_lo, low, condition)?.1;
            effects.extend(conditional_write(rd_hi, high, condition)?.1);
            Some((LiftStatus::Exact, effects))
        }
        Multiply::Divide { rd, rn, rm, signed } => {
            if condition != AL {
                // The quotient is an effect of its own, which a condition
                // cannot select.
                return None;
            }
            Some((
                LiftStatus::Exact,
                vec![Effect::Aarch64Divide {
                    destination: register(rd),
                    dividend: read(rn),
                    divisor: Box::new(read(rm)),
                    bits: 32,
                    signed,
                }],
            ))
        }
    }
}

fn constant64(value: u64) -> Value {
    Value::Constant { value, bits: 64 }
}

/// The T32 multiply groups (Arm ARM A6.3.17 and A6.3.18):
/// `1111 1011 0 op1 Rn | Ra Rd 00 op2 Rm` (32-bit results) and
/// `1111 1011 1 op1 Rn | RdLo RdHi op2 Rm` (64-bit results and division).
fn decode_t32(first: u16, second: u16) -> Option<Multiply> {
    if first & 0xff00 != 0xfb00 {
        return None;
    }
    let long = first & 0x80 != 0;
    let rn = u32::from(first & 0xf);
    let ra = u32::from(second >> 12);
    let rd = u32::from((second >> 8) & 0xf);
    let rm = u32::from(second & 0xf);
    let op1 = (first >> 4) & 7;
    let op2 = (second >> 4) & 0xf;
    let valid = |registers: &[u32]| registers.iter().all(|&r| r != SP && r != PC);
    let operation = match (long, op1, op2) {
        // MUL (T2) and MLA (T1): Ra = 1111 is MUL.
        (false, 0b000, 0b0000) => {
            let accumulate = (ra != PC).then_some((ra, BinaryOp::Add));
            if !valid(&[rd, rn, rm]) || ra == SP {
                return None;
            }
            Multiply::Word {
                rd,
                rn,
                rm,
                accumulate,
                sets_flags: false,
            }
        }
        // MLS (T1).
        (false, 0b000, 0b0001) => {
            if !valid(&[rd, rn, rm, ra]) {
                return None;
            }
            Multiply::Word {
                rd,
                rn,
                rm,
                accumulate: Some((ra, BinaryOp::Subtract)),
                sets_flags: false,
            }
        }
        // SMULL, UMULL, SMLAL, UMLAL (T1): RdLo in bits 15:12, RdHi in 11:8.
        (true, 0b000 | 0b010 | 0b100 | 0b110, 0b0000) => {
            let (rd_lo, rd_hi) = (ra, rd);
            if !valid(&[rd_lo, rd_hi, rn, rm]) || rd_lo == rd_hi {
                return None;
            }
            Multiply::Long {
                rd_lo,
                rd_hi,
                rn,
                rm,
                signed: op1 & 0b010 == 0,
                accumulate: op1 & 0b100 != 0,
            }
        }
        // SDIV and UDIV (T1): bits 15:12 are 1111.
        (true, 0b001 | 0b011, 0b1111) => {
            if ra != PC || !valid(&[rd, rn, rm]) {
                return None;
            }
            Multiply::Divide {
                rd,
                rn,
                rm,
                signed: op1 == 0b001,
            }
        }
        _ => return None,
    };
    Some(operation)
}

fn decode_a32(word: u32) -> Option<Multiply> {
    let nibble = |shift: u32| (word >> shift) & 0xf;
    // SDIV and UDIV (A1): cond 0111 0 0 op 1 Rd 1111 Rm 0001 Rn.
    if word & 0x0fd0_f0f0 == 0x0710_f010 {
        let (rd, rm, rn) = (nibble(16), nibble(8), nibble(0));
        if [rd, rm, rn].contains(&PC) {
            return None;
        }
        return Some(Multiply::Divide {
            rd,
            rn,
            rm,
            signed: word & 0x0020_0000 == 0,
        });
    }
    // Multiply (A1): cond 0000 opcode S Rd/RdHi Ra/RdLo Rm 1001 Rn.
    if word & 0x0f00_00f0 != 0x0000_0090 {
        return None;
    }
    let opcode = (word >> 21) & 7;
    let sets_flags = word & 0x0010_0000 != 0;
    let (high, low, rm, rn) = (nibble(16), nibble(12), nibble(8), nibble(0));
    match opcode {
        // MUL: bits 15:12 should be zero.
        0b000 if low == 0 => {
            if [high, rm, rn].contains(&PC) {
                return None;
            }
            Some(Multiply::Word {
                rd: high,
                rn,
                rm,
                accumulate: None,
                sets_flags,
            })
        }
        0b001 => {
            if [high, low, rm, rn].contains(&PC) {
                return None;
            }
            Some(Multiply::Word {
                rd: high,
                rn,
                rm,
                accumulate: Some((low, BinaryOp::Add)),
                sets_flags,
            })
        }
        // MLS: opcode 011 with S clear.
        0b011 if !sets_flags => {
            if [high, low, rm, rn].contains(&PC) {
                return None;
            }
            Some(Multiply::Word {
                rd: high,
                rn,
                rm,
                accumulate: Some((low, BinaryOp::Subtract)),
                sets_flags: false,
            })
        }
        // UMULL, UMLAL, SMULL, SMLAL without S.
        0b100..=0b111 if !sets_flags => {
            if [high, low, rm, rn].contains(&PC) || high == low {
                return None;
            }
            Some(Multiply::Long {
                rd_lo: low,
                rd_hi: high,
                rn,
                rm,
                signed: opcode & 0b010 != 0,
                accumulate: opcode & 0b001 != 0,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        ARM32_INDIRECT_IR_SCHEMA_VERSION, InstructionRecord, Location, SelectCondition, lift_record,
    };
    use super::*;

    fn lifted(mode: ArmMode, hex: &str, schema: u32) -> (LiftStatus, Vec<Effect>) {
        let size = (hex.len() / 2) as u32;
        let record = InstructionRecord {
            address: 0x1000,
            size,
            bytes: crate::analysis::RecordBytes::from_hex(hex).unwrap(),
            text: String::new(),
            flow: "next".into(),
            successors: smallvec::smallvec![0x1000 + u64::from(size)],
            jump_table: None,
            go_call: None,
            pe_import: None,
            xbe_kernel_import: None,
            thumb_it: None,
        };
        let ir = lift_record(&record, mode, schema);
        (ir.status, ir.effects)
    }

    fn reg_write(rd: u32, value: Value) -> Effect {
        Effect::Write {
            destination: Location::Register {
                slice: register(rd),
            },
            value,
            zero_extend_upper: false,
        }
    }

    fn product(rn: u32, rm: u32) -> Value {
        binary(BinaryOp::Multiply, read(rn), read(rm), 32)
    }

    fn long_product(rn: u32, rm: u32, signed: bool) -> Value {
        let extend = |register| Value::Extend {
            value: Box::new(read(register)),
            bits: 64,
            signed,
        };
        binary(BinaryOp::Multiply, extend(rn), extend(rm), 64)
    }

    fn long_writes(rd_lo: u32, rd_hi: u32, value: Value) -> Vec<Effect> {
        vec![
            reg_write(rd_lo, value.clone()),
            reg_write(
                rd_hi,
                binary(BinaryOp::ShiftRight, value, constant64(32), 64),
            ),
        ]
    }

    /// Encodings from `arm-none-eabi-objdump -d` of GCC 13 Cortex-M4 code
    /// and of `arm-linux-gnueabihf-as`, with the operand order the Arm ARM
    /// gives each instruction.
    #[test]
    fn multiplies_and_divides_are_exact_from_schema_61() {
        use ArmMode::{Arm, Thumb};
        let accumulate = |hi: u32, lo: u32, value: Value| {
            let word = |register| Value::Extend {
                value: Box::new(read(register)),
                bits: 64,
                signed: false,
            };
            binary(
                BinaryOp::Add,
                value,
                binary(
                    BinaryOp::Or,
                    word(lo),
                    binary(BinaryOp::ShiftLeft, word(hi), constant64(32), 64),
                    64,
                ),
                64,
            )
        };
        let divide = |rd, rn, rm, signed| {
            vec![Effect::Aarch64Divide {
                destination: register(rd),
                dividend: read(rn),
                divisor: Box::new(read(rm)),
                bits: 32,
                signed,
            }]
        };
        let cases: Vec<(ArmMode, &str, Vec<Effect>)> = vec![
            // mul.w r3, r4, r3
            (Thumb, "04fb03f3", vec![reg_write(3, product(4, 3))]),
            // mla r3, r2, r0, r3
            (
                Thumb,
                "02fb0033",
                vec![reg_write(
                    3,
                    binary(BinaryOp::Add, product(2, 0), read(3), 32),
                )],
            ),
            // mls r0, r1, r2, r3
            (
                Thumb,
                "01fb1230",
                vec![reg_write(
                    0,
                    binary(BinaryOp::Subtract, read(3), product(1, 2), 32),
                )],
            ),
            // smull r0, r1, r2, r3
            (
                Thumb,
                "82fb0301",
                long_writes(0, 1, long_product(2, 3, true)),
            ),
            // umull r0, r1, r2, r3
            (
                Thumb,
                "a2fb0301",
                long_writes(0, 1, long_product(2, 3, false)),
            ),
            // smlal r0, r1, r2, r3
            (
                Thumb,
                "c2fb0301",
                long_writes(0, 1, accumulate(1, 0, long_product(2, 3, true))),
            ),
            // umlal r0, r1, r2, r3
            (
                Thumb,
                "e2fb0301",
                long_writes(0, 1, accumulate(1, 0, long_product(2, 3, false))),
            ),
            // udiv r3, r0, r1 / sdiv r3, r0, r1
            (Thumb, "b0fbf1f3", divide(3, 0, 1, false)),
            (Thumb, "90fbf1f3", divide(3, 0, 1, true)),
            // mul r0, r1, r2
            (Arm, "910200e0", vec![reg_write(0, product(1, 2))]),
            // mla r0, r1, r2, r3
            (
                Arm,
                "913220e0",
                vec![reg_write(
                    0,
                    binary(BinaryOp::Add, product(1, 2), read(3), 32),
                )],
            ),
            // mls r0, r1, r2, r3
            (
                Arm,
                "913260e0",
                vec![reg_write(
                    0,
                    binary(BinaryOp::Subtract, read(3), product(1, 2), 32),
                )],
            ),
            // umull r0, r1, r2, r3 / smull r0, r1, r2, r3
            (
                Arm,
                "920381e0",
                long_writes(0, 1, long_product(2, 3, false)),
            ),
            (Arm, "9203c1e0", long_writes(0, 1, long_product(2, 3, true))),
            // umlal r0, r1, r2, r3
            (
                Arm,
                "9203a1e0",
                long_writes(0, 1, accumulate(1, 0, long_product(2, 3, false))),
            ),
            // udiv r0, r1, r2 / sdiv r0, r1, r2
            (Arm, "11f230e7", divide(0, 1, 2, false)),
            (Arm, "11f210e7", divide(0, 1, 2, true)),
            // muls r0, r1, r2
            (
                Arm,
                "910210e0",
                vec![
                    reg_write(0, product(1, 2)),
                    Effect::Flags {
                        op: BinaryOp::Multiply,
                        rule: FlagRule::Arm32LogicKeepCv,
                        left: read(1),
                        right: read(2),
                        bits: 32,
                    },
                ],
            ),
        ];
        for (mode, hex, effects) in cases {
            let (status, actual) = lifted(mode, hex, ARM32_INDIRECT_IR_SCHEMA_VERSION);
            assert_eq!(status, LiftStatus::Exact, "{hex}");
            assert_eq!(actual, effects, "{hex}");
            let (status, _) = lifted(mode, hex, ARM32_INDIRECT_IR_SCHEMA_VERSION - 1);
            assert_ne!(status, LiftStatus::Exact, "{hex} before schema 61");
        }
    }

    #[test]
    fn a32_conditions_select_each_written_register() {
        // mulne r0, r1, r2
        let (status, effects) = lifted(ArmMode::Arm, "91020010", ARM32_INDIRECT_IR_SCHEMA_VERSION);
        assert_eq!(status, LiftStatus::Exact);
        assert_eq!(
            effects,
            [reg_write(
                0,
                Value::Select {
                    condition: SelectCondition::Arm32 { code: 1 },
                    when_true: Box::new(product(1, 2)),
                    when_false: Box::new(read(0)),
                    bits: 32,
                }
            )]
        );
        // umullne r0, r1, r2, r3: both words selected on the old values.
        let (status, effects) = lifted(ArmMode::Arm, "92038110", ARM32_INDIRECT_IR_SCHEMA_VERSION);
        assert_eq!(status, LiftStatus::Exact);
        assert!(effects.iter().all(|effect| matches!(
            effect,
            Effect::Write {
                value: Value::Select {
                    condition: SelectCondition::Arm32 { code: 1 },
                    ..
                },
                ..
            }
        )));
        assert_eq!(effects.len(), 2);
    }

    /// `mulne.w r0, r1, r2` as the last slot of an `IT NE` block: the
    /// product replaces r0 only when the condition passes. A long multiply
    /// or a division there stays a partial predicated effect.
    #[test]
    fn thumb_it_predicates_the_multiply_write() {
        let in_it = |hex: &str| {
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
                thumb_it: Some(crate::thumb_it::ThumbItSlot {
                    origin: 0xffe,
                    condition: 1,
                    last: true,
                }),
            };
            lift_record(&record, ArmMode::Thumb, ARM32_INDIRECT_IR_SCHEMA_VERSION)
        };
        let ir = in_it("01fb02f0");
        assert_eq!(ir.status, LiftStatus::Exact);
        assert_eq!(
            ir.effects,
            [reg_write(
                0,
                Value::Select {
                    condition: SelectCondition::Arm32 { code: 1 },
                    when_true: Box::new(product(1, 2)),
                    when_false: Box::new(read(0)),
                    bits: 32,
                }
            )]
        );
        for hex in ["a2fb0301", "b0fbf1f3"] {
            assert_eq!(in_it(hex).status, LiftStatus::Partial, "{hex}");
        }
    }

    #[test]
    fn unpredictable_and_unmodeled_forms_are_not_lifted_here() {
        for (mode, hex) in [
            (ArmMode::Thumb, "0dfb03f3"), // mul.w r3, sp, r3
            (ArmMode::Thumb, "04fb0ff3"), // mul.w r3, r4, pc
            (ArmMode::Thumb, "82fb0300"), // smull r0, r0, r2, r3 (RdHi == RdLo)
            (ArmMode::Thumb, "b0fbf1fd"), // udiv sp, r0, r1
            (ArmMode::Arm, "92038010"),   // umullne r0, r0, r2, r3
            (ArmMode::Arm, "11f23017"),   // udivne r0, r1, r2
            (ArmMode::Arm, "920391e0"),   // umulls r0, r1, r2, r3
        ] {
            let bytes: Vec<u8> = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            assert!(lift(mode, &bytes).is_none(), "{hex}");
        }
    }
}
