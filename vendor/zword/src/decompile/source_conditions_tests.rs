//! The source-conditions layer (`PassSet::SOURCE_CONDITIONS`): a rotated
//! loop of an optimized frame whose test holds where it is entered prints
//! as a `while`, and an inner test joins the outer one by `&&` or `||` with
//! the statement its block runs first printed in it, or negated where its
//! arm that is a copy of the outer `if`'s other arm stands crossed. Every
//! text is run by the mechanised check (`structure_check`) against its IR,
//! and the profile below the layer keeps the text it had.

use crate::decompile::emit::tests::{check_traces, run_profile, side, text};
use crate::decompile::profile::{self, SemanticProfile};
use crate::decompile::ssa_build::tests::{
    absolute, add, based, block, branch, call, compare, constant, function, load, read, store,
    write,
};
use crate::decompile::structure_check::{TextCheck, check};
use crate::ir::{CallConvention, Effect, FunctionIr, Value};

fn ret() -> Effect {
    Effect::Return { stack_pop_bytes: 0 }
}

/// The text of `ir` (an ELF x86-64 function) under `selected`, after the
/// statement tree and the printed text both ran as the IR does.
fn checked(name: &str, ir: &FunctionIr, selected: &'static SemanticProfile) -> String {
    let output = run_profile(ir, Some(side("elf", "x86_64")), selected);
    assert!(check_traces(name, ir, &output) > 0, "{name}: tree seeds");
    match check(ir, &output, 1..9) {
        TextCheck::Passed { compared } => assert!(compared > 0, "{name}"),
        other => panic!("{name}: {other:?}\n{}", text(&output)),
    }
    text(&output)
}

/// The text under today's profile and under the one below the layer.
fn both(name: &str, ir: &FunctionIr) -> (String, String) {
    let current = profile::current();
    assert!(current.has_source_conditions());
    let below = profile::before_source_conditions();
    assert!(!below.has_source_conditions());
    let now = checked(name, ir, current);
    let before = checked(&format!("{name} (below the layer)"), ir, below);
    (now, before)
}

/// ```c
/// rcx = start;                    // 0
/// do {                            // 2: the loop, tested at its end
///     *(rcx + 0x9000) = rdi;
///     rcx += 1;
/// } while (rcx < 32);
/// return;                         // 6
/// ```
/// A compiler's counted loop `for (i = start; i < 32; i++)`: with a
/// constant start below the bound it knows the first test holds and tests
/// only at the end.
fn counted(start: u64) -> FunctionIr {
    function(vec![
        block(0, &[2], vec![write("rcx", constant(start))]),
        block(
            2,
            &[2, 6],
            vec![
                store(based("rcx", 0x9000), read("rdi")),
                write("rcx", add(read("rcx"), constant(1))),
                compare(read("rcx"), constant(32)),
                branch(2, Some("b")),
            ],
        ),
        block(6, &[], vec![ret()]),
    ])
}

#[test]
fn a_counted_loop_whose_first_test_holds_is_a_while() {
    let (now, before) = both("counted from 1", &counted(1));
    assert!(before.contains("do {"), "{before}");
    assert!(!now.contains("do {"), "{now}");
    assert_eq!(now.matches("while (").count(), 1, "{now}");
}

#[test]
fn a_loop_whose_first_test_fails_is_no_while() {
    // From 40 the body runs once and the test fails: a `while` would not
    // run it at all.
    let (now, _) = both("counted from 40", &counted(40));
    assert!(!now.contains("while ("), "{now}");
}

#[test]
fn a_loop_from_an_unknown_start_stays_a_do_while() {
    let mut ir = counted(1);
    ir.blocks[0] = block(0, &[2], vec![write("rcx", read("rsi"))]);
    let (now, _) = both("counted from rsi", &ir);
    assert!(now.contains("do {"), "{now}");
}

/// ```c
/// rcx = rdi + 0x80;               // 0
/// do {                            // 2: a walk to a fixed end
///     *(rcx + 0x9000) = rdi;
///     rcx += 8;
/// } while (rcx != rdi + bound);
/// return;                         // 6
/// ```
/// `for (p = q + 0x10; p != q + 0x30; p++)` over 8-byte elements.
fn walk(compare_code: &str) -> FunctionIr {
    function(vec![
        block(
            0,
            &[2],
            vec![write("rcx", add(read("rdi"), constant(0x80)))],
        ),
        block(
            2,
            &[2, 6],
            vec![
                store(based("rcx", 0x9000), read("rdi")),
                write("rcx", add(read("rcx"), constant(8))),
                compare(read("rcx"), add(read("rdi"), constant(0x180))),
                branch(2, Some(compare_code)),
            ],
        ),
        block(6, &[], vec![ret()]),
    ])
}

#[test]
fn a_walk_to_a_fixed_end_from_its_start_is_a_while() {
    // `rdi + 0x80 != rdi + 0x180` whatever `rdi` holds.
    let (now, before) = both("walk", &walk("ne"));
    assert!(before.contains("do {"), "{before}");
    assert!(!now.contains("do {"), "{now}");
    assert_eq!(now.matches("while (").count(), 1, "{now}");
    // `rdi + 0x80 < rdi + 0x180` depends on `rdi` (the sum may wrap).
    let (now, _) = both("ordered walk", &walk("b"));
    assert!(now.contains("do {"), "{now}");
}

/// 48 stores of `rbx` (which a call keeps) and a return: a tail far longer
/// than any that is copied, which both arms fall into.
fn long_tail() -> Vec<Effect> {
    let mut effects: Vec<Effect> = (0..48u64)
        .map(|slot| store(absolute(0xa000 + slot * 8), read("rbx")))
        .collect();
    effects.push(ret());
    effects
}

/// ```c
/// if (rdi == 0) goto out;         // 0
/// rax = f();                      // 2: a call whose result only the next test reads
/// if (rax == 0) goto out;
/// *0x2000 = 1; goto tail;         // 5
/// out: *0x3000 = 2;               // 0x10
/// tail: ...; return;              // 0x20
/// ```
/// `if (rdi == 0 || f() == 0) *0x3000 = 2; else *0x2000 = 1;`.
fn either_call() -> FunctionIr {
    function(vec![
        block(
            0,
            &[0x10, 2],
            vec![compare(read("rdi"), constant(0)), branch(0x10, Some("e"))],
        ),
        block(
            2,
            &[0x10, 5],
            vec![
                call(CallConvention::SysvAmd64, Some(3)),
                compare(read("rax"), constant(0)),
                branch(0x10, Some("e")),
            ],
        ),
        block(
            5,
            &[0x20],
            vec![store(absolute(0x2000), constant(1)), branch(0x20, None)],
        ),
        block(0x10, &[0x20], vec![store(absolute(0x3000), constant(2))]),
        block(0x20, &[], long_tail()),
    ])
}

#[test]
fn a_call_before_the_second_test_prints_in_an_or_condition() {
    let (now, before) = both("either call", &either_call());
    assert!(!before.contains("||"), "{before}");
    assert!(now.contains("||"), "{now}");
    assert_eq!(now.matches("if (").count(), 1, "{now}");
}

/// ```c
/// if (rdi == 0) goto copy;        // 0
/// if (*0x1000 != 7) goto copy;    // 2
/// *0x2000 = 1; goto tail;         // 4: the arm the tests reach when both hold
/// copy: *0x3000 = 2;              // 0x10
/// tail: ...; return;              // 0x20
/// ```
fn crossed() -> FunctionIr {
    function(vec![
        block(
            0,
            &[0x10, 2],
            vec![compare(read("rdi"), constant(0)), branch(0x10, Some("e"))],
        ),
        block(
            2,
            &[0x10, 4],
            vec![
                compare(load(absolute(0x1000)), constant(7)),
                branch(0x10, Some("ne")),
            ],
        ),
        block(
            4,
            &[0x20],
            vec![store(absolute(0x2000), constant(1)), branch(0x20, None)],
        ),
        block(0x10, &[0x20], vec![store(absolute(0x3000), constant(2))]),
        block(0x20, &[], long_tail()),
    ])
}

#[test]
fn two_tests_reaching_one_arm_print_as_one_condition() {
    let (now, _) = both("crossed", &crossed());
    assert_eq!(now.matches("if (").count(), 1, "{now}");
    assert!(now.contains("||") || now.contains("&&"), "{now}");
}

/// The sum is also stored on the unequal edge, so it needs a variable
/// of its own. With no explicit operand, compare with a second call.
fn assigned_call(other: Option<Value>) -> FunctionIr {
    let mut ir = either_call();
    let sum = if other.is_some() { "rax" } else { "r14" };
    let mut code = vec![
        call(CallConvention::SysvAmd64, Some(3)),
        write(sum, add(read("rax"), read("rbx"))),
    ];
    let operand = other.unwrap_or_else(|| {
        code.push(call(CallConvention::SysvAmd64, Some(5)));
        read("rax")
    });
    code.extend([compare(read(sum), operand), branch(0x10, Some("e"))]);
    let next = 2 + code.len() as u64;
    ir.blocks[1] = block(2, &[0x10, next], code);
    ir.blocks[2] = block(
        next,
        &[0x20],
        vec![store(absolute(0x2000), read(sum)), branch(0x20, None)],
    );
    ir
}

#[test]
fn a_call_in_an_assignment_stays_before_a_load_in_the_test() {
    for (operand, expected) in [
        (Some(load(absolute(0x1000))), "rbx, v1 == g_1000"),
        (None, "rbx, v1 == sub_9000("),
        (Some(read("r12")), "rbx) == r12"),
    ] {
        let (now, before) = both("assigned call", &assigned_call(operand));
        assert!(!before.contains("||"), "{before}");
        // The trace checker runs statements in their recorded order. The
        // text itself must sequence the call before a load or call, but
        // can fold it beside a preserved register.
        assert!(now.contains("|| (v1 = sub_9000("), "{now}");
        assert!(now.contains(expected), "{now}");
    }
}

#[test]
fn crossed_arms_that_store_different_values_stay_separate() {
    let mut ir = crossed();
    ir.blocks[1] = block(
        2,
        &[8, 4],
        vec![
            compare(load(absolute(0x1000)), constant(7)),
            branch(8, Some("ne")),
        ],
    );
    ir.blocks.insert(
        3,
        block(
            8,
            &[0x20],
            vec![store(absolute(0x3000), constant(3)), branch(0x20, None)],
        ),
    );
    let (now, _) = both("different stores", &ir);
    assert_eq!(now.matches("if (").count(), 2, "{now}");
    assert!(!now.contains("||") && !now.contains("&&"), "{now}");
    assert!(now.contains(" = 2;") && now.contains(" = 3;"), "{now}");
}
