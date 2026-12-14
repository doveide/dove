//! The call-boundaries layer (`PassSet::CALL_BOUNDARIES`,
//! docs/pseudocode-semantics.md "Call boundaries"): what crosses a call.
//!
//! - Stack arguments. An x86-64 call passes its fifth (Microsoft x64) or
//!   seventh (System V AMD64) and later arguments in the caller's
//!   outgoing-argument area: the slots above the home space (Microsoft) or at
//!   the stack pointer (System V) when the call is made. Call recovery took
//!   them only past a full set of register arguments the caller set or a
//!   prototype counted, so a call whose caller hands on registers it never
//!   set (a compiler drops a constant argument its callee does not read)
//!   lost its stack arguments and printed their stores as dead locals. The
//!   layer takes a stack argument only on two pieces of evidence that
//!   agree: the callee reads the slot (its own body, or the body a direct
//!   tail jump of it hands its stack to unchanged, `callee_reads`), and the
//!   caller stored to that slot of its outgoing area after any earlier call
//!   and join, right before the call. The register positions before the
//!   first stack argument are shown with what the caller left in them,
//!   marked `/*?*/` where the callee does not read them.
//! - Incoming stack parameters. A function whose header declares
//!   `stack_28` reads it under that name, with the width its loads read,
//!   instead of `*(uint32_t*)(rsp + 0x28)` under a `uint64_t stack_28`.
//! - Exported results. A function a table the loader reads exports to other
//!   modules (`CalleeSource::exported_entry`) may be called from outside the
//!   image, so the image's own call sites are not evidence that its result
//!   is unread: the return-types, pair-results and float-results layers
//!   leave such a function's result in place.

use crate::ir::CallConvention;

use super::calls::{
    entry_stack_offset, incoming_stack_base, stack_argument_slot_bytes, stack_pointer,
};
use super::hir::{ArgLoc, Function, Op, Target, Terminator, ValueId, VarId};
use crate::ssa::Variable;

/// Incoming stack slots one answer describes, bit `i` for slot `i`.
pub const MAX_SLOTS: usize = 32;
/// Add and subtract steps followed from an address back to the stack
/// pointer's entry value.
const MAX_OFFSET_STEPS: usize = 16;

/// What the function at an address reads of its arguments
/// (`CalleeSource::stack_argument_reads`): the argument registers of the
/// convention, as a mask over `argument_registers`, and the incoming stack
/// parameter slots, bit `i` for the slot `i` words above the first
/// (`incoming_stack_base`). Both are lower bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StackReads {
    pub registers: u32,
    pub slots: u32,
}

/// How many bytes of each incoming slot the caller must supply, measured
/// from the low end of the slot. Zero means no known read. An incomplete
/// body can rule out a narrow store but cannot certify that it suffices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StackWidths {
    pub bytes: [u8; super::calls::MAX_STACK_ARGUMENTS],
    pub exact: bool,
}

/// The conventions whose stack arguments the layer takes.
pub(crate) fn takes_stack_arguments(convention: CallConvention) -> bool {
    matches!(
        convention,
        CallConvention::MicrosoftX64 | CallConvention::SysvAmd64
    )
}

/// The offset of `value` from the stack pointer's entry value, following
/// additions and subtractions of constants (an unsimplified body computes
/// `rsp - 8 + 0x30` in two steps).
pub(crate) fn deep_stack_offset(function: &Function, value: ValueId, sp: VarId) -> Option<i64> {
    let mut offset = 0i64;
    let mut at = value;
    for _ in 0..MAX_OFFSET_STEPS {
        let current = function.values.get(at as usize)?;
        let constant = |id: ValueId| match function.values.get(id as usize).map(|value| &value.op) {
            Some(Op::Const(constant)) => match current.bits {
                64 => Some(constant.get() as u64 as i64),
                32 => Some(i64::from(constant.get() as u32 as i32)),
                _ => None,
            },
            _ => None,
        };
        match &current.op {
            Op::LiveIn(var) if *var == sp => return Some(offset),
            Op::Bin(crate::ir::BinaryOp::Add, a, b) => {
                if let Some(constant) = constant(*b) {
                    offset = offset.checked_add(constant)?;
                    at = *a;
                } else {
                    offset = offset.checked_add(constant(*a)?)?;
                    at = *b;
                }
            }
            Op::Bin(crate::ir::BinaryOp::Subtract, a, b) => {
                offset = offset.checked_sub(constant(*b)?)?;
                at = *a;
            }
            _ => return None,
        }
    }
    None
}

/// The incoming stack slots a built (unsimplified) callee body reads, and
/// those it hands on, plus the interior slots of wide stores that earlier
/// profiles skipped. A slot is read where the body
/// loads from it and never stores to it;
/// a slot the body stores to is its own. A direct tail jump made with the
/// stack pointer at its entry value hands every slot the body did not store
/// to the destination (`tail_jumps` as for `callee_reads::body_reads`).
pub(crate) fn body_slots(
    function: &Function,
    convention: CallConvention,
    tail_jumps: &[u64],
    widths: &mut StackWidths,
) -> (u32, Vec<(u64, u32)>, u32) {
    if !takes_stack_arguments(convention) {
        return (0, Vec::new(), 0);
    }
    let (Some(base), Some(root)) = (incoming_stack_base(convention), stack_pointer(convention))
    else {
        return (0, Vec::new(), 0);
    };
    let word = stack_argument_slot_bytes(convention);
    let sp = function
        .vars
        .iter()
        .position(|var| matches!(&var.variable, Variable::Register { root: name } if name == root))
        .map(|index| index as VarId);
    let Some(sp) = sp else {
        // The body never names the stack pointer: it reads no slot, and a
        // tail jump hands every slot on as it came.
        return (
            0,
            forwarded_at_jumps(function, None, tail_jumps, u32::MAX),
            0,
        );
    };
    let slot = |offset: i64| -> Option<u32> {
        let relative = offset.checked_sub(base)?;
        if relative < 0 {
            return None;
        }
        let index = relative / word;
        (index < MAX_SLOTS as i64).then(|| 1u32 << index)
    };
    // A slot whose address the body hands on (a variadic function's
    // `va_start` points its overflow area there) is not counted: how many
    // stack arguments a variadic callee reads is the caller's to say, and
    // an alignment push before a call stores to the slot too.
    let (mut read, mut stored) = (0u32, 0u32);
    let mut interior = 0u32;
    // A helper may read more through a pointer to an incoming slot.
    // Register forwarding tracks entry values, not computed addresses.
    widths.exact = !function.blocks.iter().any(|block| {
        matches!(
            block.term,
            Terminator::TailCall { .. }
                | Terminator::IndirectJump { .. }
                | Terminator::Unrecovered { .. }
        )
    });
    for value in &function.values {
        match &value.op {
            Op::Call(_) => widths.exact = false,
            Op::Load { addr, .. } => {
                if let Some(offset) = deep_stack_offset(function, *addr, sp) {
                    // Preserve the original mask for existing profiles.
                    // For widths include every byte of crossing loads.
                    read |= slot(offset).unwrap_or(0);
                    let end = offset.saturating_add(i64::from(value.bits.div_ceil(8)));
                    let limit = base + word * widths.bytes.len() as i64;
                    let start = offset.clamp(base, limit);
                    for index in
                        (start - base) / word..(end.clamp(base, limit) - base + word - 1) / word
                    {
                        let bytes = (end - base - index * word).min(word) as u8;
                        let width = &mut widths.bytes[index as usize];
                        *width = (*width).max(bytes);
                    }
                } else {
                    // A second load through an unresolved address may
                    // extend a known read to the rest of its slot.
                    widths.exact = false;
                }
            }
            Op::Store { addr, v, .. } => {
                // A pointer-sized value may publish the address, including
                // through a join that deep_stack_offset cannot resolve.
                let source = function.value(*v);
                let offset = deep_stack_offset(function, *addr, sp);
                let bytes = i64::from(source.bits.div_ceil(8)).max(1);
                // Saving an unmodified entry register in the local frame
                // or home space cannot expose a computed slot address.
                let save = matches!(source.op, Op::LiveIn(var) if var != sp)
                    && offset.is_some_and(|start| {
                        let end = start.saturating_add(bytes);
                        end <= 0 || (start >= word && end <= base)
                    });
                if source.bits >= 64 && !matches!(source.op, Op::Const(_)) && !save {
                    widths.exact = false;
                }
                if let Some(offset) = offset {
                    let last = offset.saturating_add(bytes - 1);
                    for byte in [offset, last] {
                        if let Some(bit) = slot(byte) {
                            stored |= bit;
                        }
                    }
                    // A wide, unaligned store can cross more than two
                    // slots. Keep those between its endpoints separately
                    // so both old and new callers can use the same cache.
                    if bytes > word {
                        let first = offset.max(base);
                        let last = last.min(base + word * MAX_SLOTS as i64 - 1);
                        if first <= last {
                            let low = (first - base) / word;
                            let high = (last - base) / word;
                            interior |=
                                (u32::MAX << low) & (u32::MAX >> (MAX_SLOTS as i64 - 1 - high));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let read = read & !stored;
    for (index, width) in widths.bytes.iter_mut().enumerate() {
        if (stored | interior) & (1 << index) != 0 {
            *width = 0;
        }
    }
    let forwarded = forwarded_at_jumps(function, Some(sp), tail_jumps, !stored);
    (read, forwarded, interior & !stored)
}

/// The slots `handed` each direct tail jump of the body hands on, by its
/// destination: those a jump made with the stack pointer at its entry
/// value leaves in place.
fn forwarded_at_jumps(
    function: &Function,
    sp: Option<VarId>,
    tail_jumps: &[u64],
    handed: u32,
) -> Vec<(u64, u32)> {
    let mut forwarded: Vec<(u64, u32)> = Vec::new();
    if handed == 0 {
        return forwarded;
    }
    for (index, block) in function.blocks.iter().enumerate() {
        // The destination and the stack pointer's value at the jump, when
        // the block ends in a direct tail jump: a jump the graph names as
        // one to another function's start, or a tail call to a direct
        // target.
        let (destination, sp_value) = match &block.term {
            Terminator::Unrecovered {
                target: Some(destination),
                targets,
                values,
            } => {
                let tail = targets.is_empty()
                    && block
                        .insn_count
                        .checked_sub(1)
                        .and_then(|last| function.insns.get((block.first_insn + last) as usize))
                        .is_some_and(|insn| tail_jumps.contains(&insn.address));
                if !tail {
                    continue;
                }
                let value = sp.and_then(|sp| {
                    values
                        .iter()
                        .find(|(loc, _)| loc.var() == sp)
                        .map(|&(_, value)| value)
                });
                (*destination, value)
            }
            Terminator::TailCall { site, .. } => {
                let Target::Direct { address } = site.target else {
                    continue;
                };
                let value = sp.and_then(|sp| {
                    site.args
                        .iter()
                        .find(|arg| arg.loc == ArgLoc::Register(sp))
                        .map(|arg| arg.value)
                });
                (address, value)
            }
            // A jump through a constant pointer slot (a PLT stub the body
            // runs into): the slot stands for the destination, which the
            // callee source reads when it names an export of the image.
            Terminator::IndirectJump {
                target,
                targets,
                values,
            } if targets.is_empty() => {
                let Some(Op::Load { addr, .. }) =
                    function.values.get(*target as usize).map(|value| &value.op)
                else {
                    continue;
                };
                let Some(Op::Const(slot)) =
                    function.values.get(*addr as usize).map(|value| &value.op)
                else {
                    continue;
                };
                let value = sp.and_then(|sp| {
                    values
                        .iter()
                        .find(|(loc, _)| loc.var() == sp)
                        .map(|&(_, value)| value)
                });
                (slot.get() as u64, value)
            }
            _ => continue,
        };
        let at_entry = match (sp, sp_value) {
            // A register the body never names holds its entry value at the
            // jump unless a call or an unmodeled instruction on the way may
            // have changed it.
            (None, _) => !super::calls::unnamed_may_change(function, index),
            (Some(sp), Some(value)) => deep_stack_offset(function, value, sp) == Some(0),
            // Not observed at the jump: not known to be at its entry value.
            (Some(_), None) => false,
        };
        if !at_entry {
            continue;
        }
        let destination = &destination;
        match forwarded
            .iter_mut()
            .find(|(known, _)| *known == *destination)
        {
            Some((_, mask)) => *mask |= handed,
            None => forwarded.push((*destination, handed)),
        }
    }
    forwarded.sort_unstable();
    forwarded
}

/// The incoming stack slots the function at `entry` reads, following what
/// each body hands on through at most `callee_reads::MAX_DEPTH` functions
/// and `callee_reads::MAX_BODIES` bodies; `None` when the body at `entry`
/// has no answer. A function already on the chain reads nothing more.
pub(crate) fn resolve_slots(
    entry: u64,
    mut body: impl FnMut(u64) -> Option<(u32, Vec<(u64, u32)>)>,
) -> Option<u32> {
    let mut budget = super::callee_reads::MAX_BODIES;
    fn visit(
        entry: u64,
        chain: &mut Vec<u64>,
        budget: &mut usize,
        body: &mut dyn FnMut(u64) -> Option<(u32, Vec<(u64, u32)>)>,
    ) -> Option<u32> {
        *budget = budget.checked_sub(1)?;
        let (mut mask, forwarded) = body(entry)?;
        if chain.len() >= super::callee_reads::MAX_DEPTH {
            return Some(mask);
        }
        chain.push(entry);
        for (destination, handed) in forwarded {
            if handed & !mask == 0 || chain.contains(&destination) {
                continue;
            }
            if let Some(read) = visit(destination, chain, budget, body) {
                mask |= handed & read;
            }
        }
        chain.pop();
        Some(mask)
    }
    visit(entry, &mut Vec::new(), &mut budget, &mut body)
}

/// An incoming stack parameter the header declares, as the body reads it:
/// its offset from the stack pointer's entry value, its name and the width
/// of its widest load (at most 64 bits).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IncomingParam {
    pub offset: i64,
    pub name: String,
    pub bits: u16,
}

/// The stack parameters `summary` declares that the body loads from their
/// own first byte, with the width of the widest such load. Never
/// substitute the parameter's entry value for bytes the body writes.
pub(crate) fn incoming_params(
    function: &Function,
    summary: &super::summary::FunctionSummary,
) -> (Option<VarId>, Vec<IncomingParam>) {
    let Some(convention) = summary.convention.filter(|c| takes_stack_arguments(*c)) else {
        return (None, Vec::new());
    };
    let Some(root) = stack_pointer(convention) else {
        return (None, Vec::new());
    };
    let Some(sp) = function
        .vars
        .iter()
        .position(|var| matches!(&var.variable, Variable::Register { root: name } if name == root))
        .map(|index| index as VarId)
    else {
        return (None, Vec::new());
    };
    let mut params: Vec<IncomingParam> = summary
        .params
        .iter()
        .filter_map(|param| match param.place {
            super::summary::ParamPlace::Stack { offset } => Some(IncomingParam {
                offset: i64::from(offset),
                name: param.name.clone(),
                bits: 0,
            }),
            _ => None,
        })
        .collect();
    if params.is_empty() {
        return (None, params);
    }
    for value in &function.values {
        if let Op::Load { addr, .. } = &value.op
            && value.bits <= 64
            && let Some(offset) = entry_stack_offset(function, *addr, sp)
            && let Some(param) = params.iter_mut().find(|param| param.offset == offset)
        {
            param.bits = param.bits.max(value.bits);
        }
    }
    params.retain(|param| matches!(param.bits, 8 | 16 | 32 | 64));
    // The summary checks stores starting at the slot, and declares
    // intervening positions when a later slot is read. Check the whole
    // byte range before using any of those names in the body.
    for value in &function.values {
        if params.is_empty() {
            break;
        }
        if let Op::Store { addr, v, .. } = &value.op
            && let Some(start) = entry_stack_offset(function, *addr, sp)
        {
            let end = start.saturating_add(i64::from(function.value(*v).bits.div_ceil(8)));
            params.retain(|param| {
                end <= param.offset || param.offset + i64::from(param.bits / 8) <= start
            });
        }
    }
    (Some(sp), params)
}

#[cfg(test)]
#[path = "stack_arguments_tests.rs"]
mod tests;
