//! The source-expressions layer (`PassSet::SOURCE_EXPRESSIONS`): an `if`
//! whose arms only set one join variable prints as one assignment from a
//! conditional expression, and the System V x86-64 variadic prologue's save
//! of the vector registers under its `al` test prints as one statement. Each
//! text is run by the mechanised check (`structure_check`) against its IR.

use crate::decompile::emit::tests::{run_profile, side, text};
use crate::decompile::pipeline::Output;
use crate::decompile::profile::{self, SemanticProfile};
use crate::decompile::ssa_build::tests::{
    absolute, add, based, block, branch, compare, constant, function, legacy_fixtures, load,
    memory, read, read_bits, shaped_fixtures, store, write,
};
use crate::decompile::structure_check::{TextCheck, check};
use crate::ir::{BinaryOp, Effect, FlagRule, FunctionIr};

fn layer() -> &'static SemanticProfile {
    profile::with_source_expressions(profile::native())
}

fn emitted(ir: &FunctionIr, profile: &'static SemanticProfile) -> Output {
    run_profile(ir, Some(side("elf", "x86_64")), profile)
}

/// The text of `ir` under `profile`, after the mechanised check passed it.
fn checked(name: &str, ir: &FunctionIr, profile: &'static SemanticProfile) -> String {
    let output = emitted(ir, profile);
    match check(ir, &output, 1..9) {
        TextCheck::Passed { .. } => {}
        other => panic!("{name}: {other:?}\n{}", text(&output)),
    }
    text(&output)
}

/// What runs after the join: `rax` stored and used, and more statements
/// than the layout copies into each arm of a branch (`MAX_SHARED_TAIL_COST`).
fn join_tail() -> Vec<Effect> {
    let mut tail = vec![
        store(absolute(0x2000), read("rax")),
        store(absolute(0x2008), add(read("rax"), read("rdi"))),
    ];
    tail.extend((0..48).map(|k| store(absolute(0x3000 + 8 * k), read("rsi"))));
    tail.push(Effect::Return { stack_pop_bytes: 0 });
    tail
}

/// `rax = rdi == 0 ? else_value : then_value`, by a branch, then stored:
/// `if (rdi != 0) rax = then_value; else rax = else_value;`.
fn diamond(then_value: u64, else_value: u64) -> FunctionIr {
    function(vec![
        block(
            0,
            &[0x10, 2],
            vec![compare(read("rdi"), constant(0)), branch(0x10, Some("e"))],
        ),
        block(
            2,
            &[0x14],
            vec![write("rax", constant(then_value)), branch(0x14, None)],
        ),
        block(0x10, &[0x14], vec![write("rax", constant(else_value))]),
        block(0x14, &[], join_tail()),
    ])
}

/// `rax = rdi < 4 || rsi < 4`, as unoptimized code computes it: two tests
/// that both reach the arm setting 1, the other arm setting 0.
fn either() -> FunctionIr {
    function(vec![
        block(
            0,
            &[0x10, 2],
            vec![compare(read("rdi"), constant(4)), branch(0x10, Some("b"))],
        ),
        block(
            2,
            &[0x10, 4],
            vec![compare(read("rsi"), constant(4)), branch(0x10, Some("b"))],
        ),
        block(
            4,
            &[0x14],
            vec![write("rax", constant(0)), branch(0x14, None)],
        ),
        block(0x10, &[0x14], vec![write("rax", constant(1))]),
        block(0x14, &[], join_tail()),
    ])
}

#[test]
fn a_variable_both_arms_set_is_assigned_from_a_conditional_expression() {
    let ir = diamond(7, 9);
    let below = checked("diamond below the layer", &ir, profile::native());
    assert!(below.contains("if (") && below.contains("else"), "{below}");
    let printed = checked("diamond", &ir, layer());
    assert!(!printed.contains("if ("), "{printed}");
    assert!(
        printed.contains(") ? 7 : 9;") || printed.contains(") ? 9 : 7;"),
        "{printed}"
    );
}

#[test]
fn arms_that_set_one_and_zero_assign_the_condition() {
    let printed = checked("Boolean of two tests", &either(), layer());
    assert!(!printed.contains("if ("), "{printed}");
    assert!(printed.contains(" || "), "{printed}");
    for (name, ir) in [("carry", carry(1, 0)), ("no carry", carry(0, 1))] {
        let printed = checked(name, &ir, layer());
        assert!(
            !printed.contains("if (") && !printed.contains(" ? "),
            "{printed}"
        );
    }
}

#[test]
fn arms_that_set_one_and_zero_after_one_comparison_stay_an_if() {
    // A comparison used as a value takes no branch: a branch around 1 and 0
    // is a source `if` or a `?:` of named constants.
    for (yes, no) in [(1, 0), (0, 1)] {
        let printed = checked("Boolean diamond", &diamond(yes, no), layer());
        assert!(
            printed.contains("if (") && !printed.contains(" ? "),
            "{printed}"
        );
    }
}

/// `rax = rdi + rsi; jc`: arms setting `then_value` when the add carries
/// and `else_value` when it does not, the shape of an overflow check.
fn carry(then_value: u64, else_value: u64) -> FunctionIr {
    function(vec![
        block(
            0,
            &[0x10, 2],
            vec![
                write("rax", add(read("rdi"), read("rsi"))),
                Effect::Flags {
                    op: BinaryOp::Add,
                    rule: FlagRule::X86Add,
                    left: read("rdi"),
                    right: read("rsi"),
                    bits: 64,
                },
                store(absolute(0x1ff8), read("rax")),
                branch(0x10, Some("ae")),
            ],
        ),
        block(
            2,
            &[0x14],
            vec![write("rax", constant(then_value)), branch(0x14, None)],
        ),
        block(0x10, &[0x14], vec![write("rax", constant(else_value))]),
        block(0x14, &[], join_tail()),
    ])
}

/// `rax = rdi == 0 ? 0 : rdi + 8` by a branch: the null pointer against an
/// address.
fn null_or_field(offset: Option<u64>) -> FunctionIr {
    let address = match offset {
        Some(offset) => add(read("rdi"), constant(offset)),
        None => load(based("rdi", 8)),
    };
    function(vec![
        block(
            0,
            &[0x10, 2],
            vec![compare(read("rdi"), constant(0)), branch(0x10, Some("e"))],
        ),
        block(2, &[0x14], vec![write("rax", address), branch(0x14, None)]),
        block(0x10, &[0x14], vec![write("rax", constant(0))]),
        block(0x14, &[], join_tail()),
    ])
}

#[test]
fn the_null_pointer_against_an_address_stays_an_if() {
    let printed = checked("null or field", &null_or_field(Some(8)), layer());
    assert!(
        printed.contains("if (") && !printed.contains(" ? "),
        "{printed}"
    );
    // A loaded value against 0 is not an address the text can tell.
    let printed = checked("null or load", &null_or_field(None), layer());
    assert!(
        !printed.contains("if (") && printed.contains(" ? "),
        "{printed}"
    );
}

#[test]
fn an_arm_that_does_more_than_set_the_variable_stays_an_if() {
    let mut ir = diamond(7, 9);
    // The `then` arm also stores.
    ir.blocks[1] = block(
        2,
        &[0x14],
        vec![
            write("rax", constant(7)),
            store(absolute(0x3000), constant(1)),
            branch(0x14, None),
        ],
    );
    let printed = checked("an arm with a store", &ir, layer());
    assert!(
        printed.contains("if (") && !printed.contains(" ? "),
        "{printed}"
    );
}

/// `test al, al; je 0x20; movaps [rsp - 0x88 + 16 * k], xmm<k> for k in
/// 0..8; 0x20: store rdi; ret`, the shape GCC gives a variadic function.
fn variadic(saved: usize) -> FunctionIr {
    let mut saves: Vec<Effect> = (0..saved)
        .map(|k| Effect::Write {
            destination: memory(based("rsp", -0x88 + 16 * k as i64), 128),
            value: read_bits(&format!("xmm{k}"), 128),
            zero_extend_upper: false,
        })
        .collect();
    saves.push(branch(0x20, None));
    function(vec![
        block(
            0,
            &[0x20, 2],
            vec![
                Effect::Flags {
                    op: BinaryOp::And,
                    rule: FlagRule::X86Logic,
                    left: read_bits("rax", 8),
                    right: read_bits("rax", 8),
                    bits: 8,
                },
                branch(0x20, Some("e")),
            ],
        ),
        block(2, &[0x20], saves),
        block(
            0x20,
            &[],
            vec![
                store(absolute(0x2000), read("rdi")),
                Effect::Return { stack_pop_bytes: 0 },
            ],
        ),
    ])
}

#[test]
fn the_variadic_save_of_the_vector_registers_is_one_statement() {
    let ir = variadic(8);
    let below = checked("variadic below the layer", &ir, profile::native());
    assert!(
        below.contains("if (") && below.contains("= xmm7;"),
        "{below}"
    );
    let printed = checked("variadic", &ir, layer());
    assert!(!printed.contains("if ("), "{printed}");
    assert!(
        printed.contains("__x86_save_vector_arguments("),
        "{printed}"
    );
    assert!(printed.contains("(uint8_t)rax != 0);"), "{printed}");
    // Seven saves are not the prologue's.
    let partial = checked("seven saves", &variadic(7), layer());
    assert!(partial.contains("if ("), "{partial}");
    assert!(
        !partial.contains("__x86_save_vector_arguments("),
        "{partial}"
    );
}

#[test]
fn out_of_order_vector_registers_or_offsets_keep_their_stores() {
    for swap_registers in [false, true] {
        let mut ir = variadic(8);
        for (slot, swapped) in [(3, 4), (4, 3)] {
            let (reg, offset) = if swap_registers {
                (swapped, slot)
            } else {
                (slot, swapped)
            };
            ir.blocks[1].instructions[slot].effects[0] = Effect::Write {
                destination: memory(based("rsp", -0x88 + 16 * offset as i64), 128),
                value: read_bits(&format!("xmm{reg}"), 128),
                zero_extend_upper: false,
            };
        }
        let printed = checked("out-of-order saves", &ir, layer());
        assert!(printed.contains("if ("), "{printed}");
        assert_eq!(printed.matches("= xmm").count(), 8, "{printed}");
        assert!(
            !printed.contains("__x86_save_vector_arguments("),
            "{printed}"
        );
    }
}

fn passed(name: &str, ir: &FunctionIr, output: &Output) -> usize {
    match check(ir, output, 1..9) {
        TextCheck::Passed { compared } => compared,
        TextCheck::Skipped(_) => 0,
        TextCheck::Failed(error) => panic!("{name}: {error}\n{}", text(output)),
    }
}

#[test]
fn the_text_of_every_fixture_and_random_program_runs_as_its_ir_does() {
    let mut fixtures: Vec<(String, FunctionIr)> = legacy_fixtures();
    fixtures.extend(shaped_fixtures());
    let mut compared = 0;
    for (name, ir) in &fixtures {
        for format in [None, Some("pe"), Some("elf")] {
            for profile in [layer(), profile::current()] {
                let image = format.map(|format| side(format, "x86_64"));
                compared += passed(name, ir, &run_profile(ir, image, profile));
            }
        }
    }
    use crate::decompile::dom::tests::Rng;
    use crate::decompile::ssa_build::tests::Generator;
    let mut generator = Generator {
        rng: Rng(0x5e1e_c7ed),
    };
    let mut choices = 0;
    for round in 0..400 {
        let ir = generator.function();
        let image = if round % 2 == 0 { "pe" } else { "elf" };
        let output = run_profile(&ir, Some(side(image, "x86_64")), layer());
        choices += text(&output).matches(") ? ").count();
        compared += passed(&format!("random program {round}"), &ir, &output);
    }
    eprintln!("text runs compared {compared}, conditional expressions {choices}");
    assert!(compared >= 1_500, "only {compared} runs were compared");
}
