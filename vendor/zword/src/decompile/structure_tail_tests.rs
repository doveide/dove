//! Indirect jumps that leave the function as tail calls.

use crate::decompile::emit::tests::{check_citations, check_traces, run, side, text};
use crate::decompile::ssa_build::tests::{
    absolute, add, block, call, constant, function, read, write,
};
use crate::ir::{CallConvention, ControlTarget, Effect, FunctionIr, Location, Value};

/// `jmp [address]`, a jump through a fixed slot.
fn jump_through(address: u64) -> Effect {
    Effect::Branch {
        target: ControlTarget::Indirect {
            value: Value::Read {
                location: Box::new(Location::Memory {
                    address: absolute(address),
                    bits: 64,
                }),
            },
        },
        condition: None,
    }
}

/// `jmp rax`.
fn jump_to(root: &str) -> Effect {
    Effect::Branch {
        target: ControlTarget::Indirect { value: read(root) },
        condition: None,
    }
}

/// `rdi = rsi; jmp [0x9000]`: a stub that forwards to a slot's function.
fn slot_stub() -> FunctionIr {
    function(vec![block(
        0,
        &[],
        vec![write("rdi", read("rsi")), jump_through(0x9000)],
    )])
}

#[test]
fn a_jump_through_a_fixed_slot_with_the_entry_stack_is_a_tail_call() {
    let ir = slot_stub();
    let output = run(&ir, Some(side("elf", "x86_64")));
    let text = text(&output);
    assert!(text.contains("/* tail call */"), "{text}");
    // Bracketed whole: `return ((*p)(args));`.
    assert!(text.contains("return ((*"), "{text}");
    assert!(!text.contains("__jump_indirect"), "{text}");
    // The jump's own state reaches the callee: rdi holds rsi.
    assert!(text.contains("(rsi"), "{text}");
    assert_eq!(check_traces("slot_stub", &ir, &output), 6);
    check_citations("slot_stub", &output);
}

#[test]
fn a_jump_to_what_a_call_returned_stays_an_indirect_jump() {
    // A delay-load thunk: the resolver's result is the function to run.
    let ir = function(vec![block(
        0,
        &[],
        vec![call(CallConvention::MicrosoftX64, Some(1)), jump_to("rax")],
    )]);
    let output = run(&ir, Some(side("pe", "x86_64")));
    let text = text(&output);
    assert!(text.contains("__jump_indirect"), "{text}");
    assert!(!text.contains("tail call"), "{text}");
}
#[test]
fn a_jump_with_a_frame_of_its_own_stays_an_indirect_jump() {
    // rsp is 8 below its entry value at the jump: not a tail call.
    let ir = function(vec![block(
        0,
        &[],
        vec![
            write("rsp", add(read("rsp"), constant(u64::MAX - 7))),
            jump_through(0x9000),
        ],
    )]);
    let output = run(&ir, Some(side("elf", "x86_64")));
    let text = text(&output);
    assert!(text.contains("__jump_indirect"), "{text}");
    assert!(!text.contains("tail call"), "{text}");
}

#[test]
fn a_jump_through_a_table_entry_stays_an_indirect_jump() {
    // `jmp [0x5000 + rcx * 8]`: maybe a switch whose table is unknown.
    let ir = function(vec![block(
        0,
        &[],
        vec![Effect::Branch {
            target: ControlTarget::Indirect {
                value: Value::Read {
                    location: Box::new(Location::Memory {
                        address: crate::ir::EffectiveAddress::from(
                            crate::ir::EffectiveAddressParts {
                                index: Some(crate::decompile::ssa_build::tests::slice(
                                    "rcx", 0, 64,
                                )),
                                scale: 8,
                                displacement: 0x5000,
                                absolute: None,
                                ..absolute(0).into_parts()
                            },
                        ),
                        bits: 64,
                    }),
                },
            },
            condition: None,
        }],
    )]);
    let output = run(&ir, Some(side("elf", "x86_64")));
    let text = text(&output);
    assert!(text.contains("__jump_indirect"), "{text}");
}

#[test]
fn an_aarch64_jump_with_the_link_register_set_to_a_constant_stays_an_indirect_jump() {
    // `ldr x0, [x1]; adr x30, 0x40; br x16`: the target returns to 0x40, inside this
    // function, not to the caller (Arm ARM: RET branches to X30). That is
    // a call, not a tail call.
    let ir = function(vec![block(
        0,
        &[],
        vec![
            write(
                "x0",
                Value::Read {
                    location: Box::new(Location::Memory {
                        address: crate::decompile::ssa_build::tests::based("x1", 0),
                        bits: 64,
                    }),
                },
            ),
            write("x30", constant(0x40)),
            jump_to("x16"),
        ],
    )]);
    let output = run(&ir, Some(side("elf", "aarch64")));
    let text = text(&output);
    assert!(text.contains("__jump_indirect"), "{text}");
    assert!(!text.contains("tail call"), "{text}");
}

#[test]
fn an_aarch64_jump_with_the_entry_link_register_is_a_tail_call() {
    // `x0 = [x1]; br x16` leaves X30 and SP as they came: the target
    // returns straight to the caller.
    let ir = function(vec![block(
        0,
        &[],
        vec![
            write(
                "x0",
                Value::Read {
                    location: Box::new(Location::Memory {
                        address: crate::decompile::ssa_build::tests::based("x1", 0),
                        bits: 64,
                    }),
                },
            ),
            jump_to("x16"),
        ],
    )]);
    let output = run(&ir, Some(side("elf", "aarch64")));
    let text = text(&output);
    assert!(text.contains("/* tail call */"), "{text}");
    assert!(!text.contains("__jump_indirect"), "{text}");
    assert_eq!(check_traces("aarch64 tail jump", &ir, &output), 6);
}

#[test]
fn a_jump_through_a_pointer_argument_is_a_tail_call() {
    // `rdi = [rdi]; jmp rsi` with the entry stack: a call of the function
    // rsi points to.
    let ir = function(vec![block(
        0,
        &[],
        vec![
            write(
                "rdi",
                Value::Read {
                    location: Box::new(Location::Memory {
                        address: crate::decompile::ssa_build::tests::based("rdi", 0),
                        bits: 64,
                    }),
                },
            ),
            jump_to("rsi"),
        ],
    )]);
    let output = run(&ir, Some(side("elf", "x86_64")));
    let text = text(&output);
    assert!(text.contains("/* tail call */"), "{text}");
    assert_eq!(check_traces("pointer_argument", &ir, &output), 6);
}

/// `autia x16, x17`: authenticate X16 into itself.
fn authenticate_x16() -> Effect {
    use crate::decompile::ssa_build::tests::slice;
    Effect::Aarch64PointerAuth {
        op: crate::ir::Aarch64PacOp::Authenticate,
        key: crate::ir::Aarch64PacKey::Ia,
        pointer: read("x16"),
        modifier: Some(Box::new(read("x17"))),
        modifier2: None,
        destination: Some(slice("x16", 0, 64)),
    }
}

/// `ldr x16, [0x9000]`, then `autia x16, x17` `count` times, then `br x16`.
fn authenticated_jump(count: usize) -> FunctionIr {
    let mut effects = vec![write(
        "x16",
        Value::Read {
            location: Box::new(Location::Memory {
                address: absolute(0x9000),
                bits: 64,
            }),
        },
    )];
    effects.extend((0..count).map(|_| authenticate_x16()));
    effects.push(jump_to("x16"));
    function(vec![block(0, &[], effects)])
}

#[test]
fn a_chain_of_authentications_before_a_jump_is_followed_to_a_bounded_depth() {
    // Finding 2-P1: the judgement of the jump's target followed one
    // authentication per stack frame.
    const PROBE: &str = "structure_tail::tail_target";
    for count in [1_usize, 16, 17, 200, 5_000] {
        let ir = authenticated_jump(count);
        crate::recursion_probe::reset(PROBE);
        let output = run(&ir, Some(side("macho", "aarch64")));
        let depth = crate::recursion_probe::max(PROBE);
        let text = text(&output);
        assert_eq!(depth, 1, "{count} authentications: {depth} frames");
        if count <= 16 {
            assert!(text.contains("/* tail call */"), "{count}: {text}");
        } else {
            // Past the limit the jump is not judged: it stays an explicit
            // indirect jump.
            assert!(!text.contains("tail call"), "{count}");
            assert!(text.contains("__jump_indirect"), "{count}");
        }
    }
}

/// A Microsoft x64 resolver thunk: the argument registers spilled to the
/// home space, `rsp -= 0x28`, a call, the registers reloaded, `rsp +=
/// 0x28` and `jmp rax`. `between` stands after the call.
fn resolver_thunk(argument: Value, between: Vec<Effect>) -> FunctionIr {
    use crate::decompile::ssa_build::tests::{based, load, store};
    let arguments = ["rcx", "rdx", "r8", "r9"];
    let mut effects: Vec<Effect> = arguments
        .iter()
        .enumerate()
        .map(|(index, root)| store(based("rsp", 8 + 8 * index as i64), read(root)))
        .collect();
    effects.push(write("rsp", add(read("rsp"), constant(u64::MAX - 0x27))));
    effects.push(write("rcx", argument));
    effects.push(call(CallConvention::MicrosoftX64, Some(1)));
    effects.extend(between);
    effects.extend(
        arguments
            .iter()
            .enumerate()
            .map(|(index, root)| write(root, load(based("rsp", 0x30 + 8 * index as i64)))),
    );
    effects.push(write("rsp", add(read("rsp"), constant(0x28))));
    effects.push(jump_to("rax"));
    function(vec![block(0, &[], effects)])
}

#[test]
fn a_resolver_thunk_that_reloads_its_spilled_arguments_tail_calls_the_result() {
    let ir = resolver_thunk(constant(0x5000), Vec::new());
    let output = crate::decompile::emit::tests::run_profile(
        &ir,
        Some(side("pe", "x86_64")),
        crate::decompile::profile::current(),
    );
    let text = text(&output);
    // The entry values pass on untouched: the callee takes what the
    // caller passed, which the text does not know (valid-C layer: a
    // comment, and the target called through a function pointer).
    assert!(
        text.contains("((uint64_t (*)())v1)(/* unknown arguments */)); /* tail call */"),
        "{text}"
    );
    assert!(!text.contains("__jump_indirect"), "{text}");
    // The spills nothing printed reads are saves the header names.
    assert!(!text.contains("rsp + 8"), "{text}");
    assert!(
        text.contains("saves of rcx, rdx, r8, r9 not shown"),
        "{text}"
    );
    assert!(check_traces("resolver_thunk", &ir, &output) > 0);
    // Before the use-types layer the jump stays as it is.
    let before = crate::decompile::emit::tests::run_profile(
        &ir,
        Some(side("pe", "x86_64")),
        crate::decompile::profile::without_use_types(crate::decompile::profile::current()),
    );
    let before = crate::decompile::emit::tests::text(&before);
    assert!(before.contains("__jump_indirect"), "{before}");
}

#[test]
fn a_resolver_thunk_whose_slots_may_change_stays_an_indirect_jump() {
    use crate::decompile::ssa_build::tests::{based, store};
    let current = crate::decompile::profile::current();
    // The resolver is given an address of the frame: it may write the slots.
    let given = resolver_thunk(add(read("rsp"), constant(0x30)), Vec::new());
    // A store between the call and the reloads writes a slot.
    let written = resolver_thunk(
        constant(0x5000),
        vec![store(based("rsp", 0x38), constant(7))],
    );
    for ir in [given, written] {
        let output =
            crate::decompile::emit::tests::run_profile(&ir, Some(side("pe", "x86_64")), current);
        let text = text(&output);
        assert!(text.contains("__jump_indirect"), "{text}");
        assert!(!text.contains("tail call"), "{text}");
    }
}

/// `ldr x8, [x0, x1, lsl #3]; ldr x8, [x8, #0x30]; ldr x16, [x8, #0x18];
/// br x16`, or with `table` `ldr x16, [x0, x1, lsl #3]; br x16`.
fn object_slot_jump(table: bool) -> FunctionIr {
    use crate::decompile::ssa_build::tests::based;
    let indexed = |root: &str| {
        crate::ir::EffectiveAddress::from(crate::ir::EffectiveAddressParts {
            index: Some(crate::decompile::ssa_build::tests::slice("x1", 0, 64)),
            scale: 8,
            ..based(root, 0).into_parts()
        })
    };
    let load = |address| Value::Read {
        location: Box::new(Location::Memory { address, bits: 64 }),
    };
    let effects = if table {
        vec![write("x16", load(indexed("x0"))), jump_to("x16")]
    } else {
        vec![
            write("x8", load(indexed("x0"))),
            write("x8", load(based("x8", 0x30))),
            write("x16", load(based("x8", 0x18))),
            jump_to("x16"),
        ]
    };
    function(vec![block(0, &[], effects)])
}

/// Under semantic profile bit 70 a jump through an object's method slot,
/// the object an element of an array, is a tail call; before it the
/// array's index made it a jump through a table. A jump through an entry
/// of a table of code pointers stays an indirect jump under both.
#[test]
fn a_jump_through_a_method_slot_of_an_array_element_is_a_tail_call_under_bit_70() {
    use crate::decompile::emit::tests::run_profile;
    use crate::decompile::profile;
    let slot = object_slot_jump(false);
    let after = text(&run_profile(
        &slot,
        Some(side("macho", "aarch64")),
        profile::current(),
    ));
    let before = text(&run_profile(
        &slot,
        Some(side("macho", "aarch64")),
        profile::before_tail_pointers(),
    ));
    assert!(after.contains("/* tail call */"), "{after}");
    assert!(!after.contains("__jump_indirect"), "{after}");
    assert!(before.contains("__jump_indirect"), "{before}");
    let table = object_slot_jump(true);
    for semantic in [profile::current(), profile::before_tail_pointers()] {
        let text = text(&run_profile(
            &table,
            Some(side("macho", "aarch64")),
            semantic,
        ));
        assert!(text.contains("__jump_indirect"), "{text}");
    }
}

/// Bit 70's walk takes no index from a join that no loop steps through:
/// `x8` is the entry X0 or X1 + 0x10, as a branch chose, and the method
/// slot it points to is a tail call; before the bit any join of values
/// other than loads was taken for a loop's index. A join that a loop's
/// increment reaches (`x8 += 8` until the flags say stop) stays an index
/// under both.
#[test]
fn a_join_no_loop_steps_is_no_index_under_bit_70() {
    use crate::decompile::emit::tests::run_profile;
    use crate::decompile::profile;
    use crate::decompile::ssa_build::tests::{based, branch};
    let load = |address| Value::Read {
        location: Box::new(Location::Memory { address, bits: 64 }),
    };
    let jump_through_x8 = || vec![write("x16", load(based("x8", 0x18))), jump_to("x16")];
    let joined = function(vec![
        block(0, &[4, 8], vec![branch(8, Some("eq"))]),
        block(4, &[0xc], vec![write("x8", read("x0"))]),
        block(
            8,
            &[0xc],
            vec![write("x8", add(read("x1"), constant(0x10)))],
        ),
        block(0xc, &[], jump_through_x8()),
    ]);
    let stepped = function(vec![
        block(0, &[4], vec![write("x8", read("x0"))]),
        block(
            4,
            &[4, 8],
            vec![
                write("x8", add(read("x8"), constant(8))),
                branch(4, Some("ne")),
            ],
        ),
        block(8, &[], jump_through_x8()),
    ]);
    let run = |ir: &FunctionIr, semantic| {
        text(&run_profile(ir, Some(side("macho", "aarch64")), semantic))
    };
    let after = run(&joined, profile::current());
    assert!(after.contains("/* tail call */"), "{after}");
    assert!(!after.contains("__jump_indirect"), "{after}");
    let before = run(&joined, profile::before_tail_pointers());
    assert!(before.contains("__jump_indirect"), "{before}");
    for semantic in [profile::current(), profile::before_tail_pointers()] {
        let text = run(&stepped, semantic);
        assert!(text.contains("__jump_indirect"), "{text}");
    }
}
