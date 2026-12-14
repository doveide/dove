//! The printing half of the valid-C layer (`PassSet::VALID_C`, profile bit
//! 40): x86 operations that spread one result over two registers print as
//! C operators where C computes exactly the same bits, and every other
//! multi-register intrinsic prints as a call C accepts.
//!
//! - **Division.** `DIV`/`IDIV` divide the double-width value `rdx:rax` by
//!   the operand. When the high half is zero (`xor edx, edx; div`) or the
//!   sign of the low half (`cdq; idiv`, `cqo; idiv`, `sar edx, 31`), the
//!   dividend is the low half alone, unsigned or signed, and the quotient
//!   (`rax`) and remainder (`rdx`) are C's `/` and `%` of it in that type:
//!   both truncate toward zero and give the remainder the dividend's sign
//!   (C11 6.5.5). The instruction faults where C's division is undefined
//!   (a zero divisor, `INT_MIN / -1`), so on every input it completes on
//!   the two agree.
//! - **Multiplication.** The low half of `MUL`/`IMUL`'s double-width
//!   product (`rax`) is the product modulo the width, which unsigned C
//!   multiplication computes for both signednesses. The high half (`rdx`)
//!   is the product computed in the next wider type and shifted down:
//!   `uint64_t` for 32-bit operands, and GNU C's `unsigned __int128` for
//!   64-bit ones.
//!
//! Only the 32- and 64-bit forms are printed so: they write the whole
//! register (a 32-bit write clears the upper half), where the 8- and 16-bit
//! forms keep the register's upper bits, which the operator would not show.
//! - **Other intrinsics.** A result is named in the intrinsic's own name
//!   (`__x86_float_bits32_add__xmm0(...)`) instead of a member access on
//!   the call, and several results are written through pointers listed
//!   after the inputs in the order the name gives them
//!   (`__x86_string_element_bits64_move_count__rsi__rdi(..., &v1, &v2)`)
//!   instead of `&reg=var`, which assigns to an address.

use super::*;

impl Printer<'_> {
    /// The suffix the valid-C layer adds to an effect intrinsic's name:
    /// `__<register>` for each result, in order. Empty under every other
    /// profile, and for an effect without a result.
    pub(super) fn valid_c_suffix(&self, written: &[String]) -> String {
        if !self.valid_c {
            return String::new();
        }
        written.iter().map(|name| format!("__{name}")).collect()
    }

    /// The input of `reads` that is register `root`, by its value.
    fn input_of(
        &self,
        reads: &[crate::decompile::hir::VarId],
        args: &[ValueId],
        root: &str,
    ) -> Option<ValueId> {
        reads
            .iter()
            .zip(args.iter())
            .find(|&(&var, _)| self.function.var_is(var, root))
            .map(|(_, &arg)| arg)
    }

    /// The value whose low `bits` bits `id` is: through zero and sign
    /// extensions of a value at least that wide and extractions of bit 0.
    fn low_part(&self, mut id: ValueId, bits: u16) -> ValueId {
        for _ in 0..8 {
            match self.function.value(id).op {
                Op::Ext { v, .. } if self.function.value(v).bits >= bits => id = v,
                Op::Extract { lo: 0, v } if self.function.value(id).bits >= bits => id = v,
                _ => break,
            }
        }
        id
    }

    /// Whether `high` is what the double-width dividend's high half holds
    /// when the dividend is `low`'s low `bits` bits extended: zero for an
    /// unsigned division, `low >> (bits - 1)` (arithmetic) for a signed one.
    fn extends_dividend(&self, low: ValueId, high: ValueId, bits: u16, signed: bool) -> bool {
        let function = self.function;
        let mut high = high;
        // A 32-bit write of EDX clears the upper half of RDX.
        if let Op::Ext { signed: false, v } = function.value(high).op
            && function.value(v).bits == bits
        {
            high = v;
        }
        if !signed {
            return matches!(function.value(high).op, Op::Const(value) if value.get() == 0);
        }
        let Op::Bin(
            BinaryOp::ShiftArithmeticRight | BinaryOp::X86ShiftArithmeticRight,
            shifted,
            count,
        ) = function.value(high).op
        else {
            return false;
        };
        function.value(high).bits == bits
            && matches!(function.value(count).op,
                Op::Const(value) if value.get() == u128::from(bits - 1))
            && self.low_part(shifted, bits) == self.low_part(low, bits)
    }

    /// Print `(intN_t)` or `(uintN_t)` and the low `bits` of `value`.
    fn typed_low(&mut self, line: &mut Line, value: ValueId, bits: u16, signed: bool) {
        let _ = write!(line.text, "({}int{bits}_t)", if signed { "" } else { "u" });
        self.operand(line, value, UNARY);
    }

    /// The operand of a division or multiplication as an expression of
    /// `bits` bits, through `source_operand` without its `src=` label.
    fn typed_source(
        &mut self,
        line: &mut Line,
        source: &IrValue,
        bits: u16,
        signed: bool,
        reads: &[crate::decompile::hir::VarId],
        args: &[ValueId],
    ) -> bool {
        let _ = write!(line.text, "({}int{bits}_t)(", if signed { "" } else { "u" });
        let printed = self.source_operand_as(line, source, bits, reads, args, false, "");
        line.text.push(')');
        printed
    }

    /// An x86 division or multiplication with one result printed as the C
    /// operator that computes it exactly (see the module documentation).
    /// `false`, with nothing printed, when the operation has no such form;
    /// the caller then prints the intrinsic.
    pub(super) fn exact_x86_effect(
        &mut self,
        line: &mut Line,
        effect: &Effect,
        reads: &[crate::decompile::hir::VarId],
        args: &[ValueId],
        result: &str,
    ) -> bool {
        if !self.valid_c {
            return false;
        }
        let Some(low) = self.input_of(reads, args, "rax") else {
            return false;
        };
        let start = line.text.len();
        let tokens = line.tokens.len();
        let printed = match *effect {
            Effect::X86Divide {
                ref divisor,
                bits: bits @ (32 | 64),
                signed,
            } => {
                let Some(high) = self.input_of(reads, args, "rdx") else {
                    return false;
                };
                let operator = match result {
                    "rax" => " / ",
                    "rdx" => " % ",
                    _ => return false,
                };
                if !self.extends_dividend(low, high, bits, signed) {
                    return false;
                }
                let _ = write!(line.text, "(uint{bits}_t)(");
                self.typed_low(line, low, bits, signed);
                line.text.push_str(operator);
                let printed = self.typed_source(line, divisor, bits, signed, reads, args);
                line.text.push(')');
                printed
            }
            Effect::X86WideMultiply {
                ref multiplier,
                bits,
                signed,
            } => match (result, bits) {
                // The low half: the product modulo 2^bits.
                ("rax", 32 | 64) => {
                    let _ = write!(line.text, "(uint{bits}_t)(");
                    self.typed_low(line, low, bits, false);
                    line.text.push_str(" * ");
                    let printed = self.typed_source(line, multiplier, bits, false, reads, args);
                    line.text.push(')');
                    printed
                }
                // The high half: the product in the next wider type,
                // shifted down by the width.
                ("rdx", 32 | 64) => {
                    let (wide, narrow) = match (bits, signed) {
                        (64, false) => ("unsigned __int128", "uint64_t"),
                        (64, true) => ("__int128", "int64_t"),
                        (_, false) => ("uint64_t", "uint32_t"),
                        (_, true) => ("int64_t", "int32_t"),
                    };
                    let _ = write!(line.text, "(uint{bits}_t)((({wide})({narrow})");
                    self.operand(line, low, UNARY);
                    let _ = write!(line.text, " * ({wide})");
                    let printed = self.typed_source(line, multiplier, bits, signed, reads, args);
                    let _ = write!(line.text, ") >> {bits})");
                    printed
                }
                _ => return false,
            },
            _ => return false,
        };
        if !printed {
            // The operand is one `source_operand` does not print: take the
            // partial text back and let the intrinsic print.
            line.text.truncate(start);
            line.tokens.truncate(tokens);
            return false;
        }
        true
    }
}
