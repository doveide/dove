use super::emit::tests::{check_traces, run_profile, side, text};
use super::profile;
use super::ssa_build::tests::{absolute, block, function, memory, read_bits};
use super::structure_check::{TextCheck, check};
use crate::ir::{Arm32Condition, BinaryOp, Effect, FunctionIr, Value};

fn guarded_return(shared: bool) -> FunctionIr {
    let guard_exit = if shared { 3 } else { 4 };
    let store = |address, register| Effect::Write {
        destination: memory(absolute(address), 32),
        value: read_bits(register, 32),
        zero_extend_upper: false,
    };
    let ret = || Effect::Arm32Return {
        target: read_bits("arm_r14", 32),
    };
    let mut blocks = vec![
        block(
            0,
            &[1, guard_exit],
            vec![Effect::Arm32Branch {
                target: guard_exit,
                condition: Arm32Condition::Zero {
                    // The trace seeds exercise both arms.
                    value: Value::Binary {
                        op: BinaryOp::And,
                        left: Box::new(read_bits("arm_r0", 32)),
                        right: Box::new(Value::Constant { value: 1, bits: 32 }),
                        bits: 32,
                    },
                    negate: false,
                },
            }],
        ),
        // Separate blocks keep this from being the simple diamond the
        // existing emitter already prints with one exit.
        block(1, &[2], vec![store(0x9000, "arm_r1")]),
        block(2, &[3], vec![store(0xa000, "arm_r2")]),
        block(3, &[], vec![ret()]),
    ];
    if !shared {
        blocks.push(block(4, &[], vec![ret()]));
    }
    let mut ir = function(blocks);
    ir.schema_version = crate::ir::ARM32_INDIRECT_IR_SCHEMA_VERSION;
    ir
}

#[test]
fn arm_shared_void_exit_folds_only_a_shared_return() {
    let legacy = profile::before_arm_shared_void_exit();
    let updated = profile::current();
    let checked = |ir: &FunctionIr, selected| {
        let mut graph = side("elf", "arm");
        graph.arm_mode = Some(crate::arm32::ArmMode::Thumb);
        let output = run_profile(ir, Some(graph), selected);
        assert!(check_traces("ARM32 shared return", ir, &output) > 0);
        match check(ir, &output, 1..9) {
            TextCheck::Passed { compared } => assert!(compared > 0),
            other => panic!("{other:?}\n{}", text(&output)),
        }
        text(&output)
    };
    let shared = guarded_return(true);
    let before = checked(&shared, legacy);
    let after = checked(&shared, updated);
    assert!(before.contains("return;"), "{before}");
    assert!(!after.contains("return;"), "{after}");
    assert!(
        after.contains("g_9000 =") && after.contains("g_a000 ="),
        "{after}"
    );

    let distinct = guarded_return(false);
    assert_eq!(checked(&distinct, legacy), checked(&distinct, updated));
}
