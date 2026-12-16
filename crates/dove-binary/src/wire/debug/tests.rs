use serde_json::Value;

use super::*;

fn recorded(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn at_breakpoint() -> Stop {
    Stop::parse(&recorded(include_str!("../../../tests/fixtures/debug-continue-breakpoint.json")))
}

#[test]
fn a_breakpoint_stop_reads_the_pc_the_registers_and_the_line() {
    let stop = at_breakpoint();
    assert_eq!(stop.state, RunState::Stopped);
    assert_eq!(stop.reason, Some(StopReason::Breakpoint));
    assert!(stop.is_paused());
    assert_eq!(stop.pc, Some(0x7ff7_04aa_1440));
    assert_eq!(stop.instruction.as_deref(), Some("push rsi"));
    assert_eq!(stop.instruction_length, Some(1));
    assert_eq!(stop.mapping.status, "mapped");
    assert_eq!(stop.mapping.slide, Some(0x7ff5_c4aa_0000));
    assert_eq!(stop.mapping.static_address, Some(0x1_4000_1440));
    assert_eq!(stop.mapping.function, Some((0x1_4000_1440, "sub_140001440".to_owned())));
    let line = stop.mapping.line.clone().unwrap();
    assert_eq!((line.index, line.exact, line.source_address), (2, false, Some(0x1_4000_1449)));
    assert!(line.text.contains("v1 = sub_1400014a0(rcx)"));
    assert_eq!(stop.sp(), stop.register("rsp"));
    // The frame's order: rax first, rip twelfth.
    let names: Vec<&str> = stop.registers.iter().map(|register| register.name.as_str()).collect();
    assert_eq!(&names[..12], ["rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "r8", "r9", "r12", "rip"]);
}

#[test]
fn a_run_that_ends_the_process_is_no_pause() {
    let stop = Stop::parse(&recorded(include_str!("../../../tests/fixtures/debug-continue-exited.json")));
    assert_eq!(stop.state, RunState::Exited);
    assert_eq!(stop.reason, Some(StopReason::Exited));
    assert_eq!(stop.exit_code, Some(2));
    assert!(!stop.is_paused());
    assert_eq!(stop.pc, None);
}

#[test]
fn a_target_still_running_is_said_so() {
    let stop = Stop::parse(
        &serde_json::json!({"status": "running", "connection": {"state": "running"}, "message": "The target is still running"}),
    );
    assert_eq!(stop.state, RunState::Running);
    assert!(!stop.is_paused());
    assert_eq!(stop.message.as_deref(), Some("The target is still running"));
}

#[test]
fn registers_changed_since_the_last_stop_are_marked() {
    let before = at_breakpoint().registers;
    let step = Stop::parse(&recorded(include_str!("../../../tests/fixtures/debug-step.json")));
    let shown = diff_registers(&step.registers, Some(&before));
    let changed: Vec<&str> = shown.iter().filter(|register| register.changed).map(|register| register.name.as_str()).collect();
    // `push rsi` moved the stack pointer and the pc, nothing else.
    assert_eq!(changed, ["rsp", "rip"]);
    // The first stop has nothing to compare with.
    assert!(diff_registers(&before, None).iter().all(|register| !register.changed));
    // A register the earlier stop did not have is new.
    let more = [Register { name: "r16".into(), value: Some(1) }];
    assert!(diff_registers(&more, Some(&before))[0].changed);
}

#[test]
fn register_values_print_as_the_frame_writes_them() {
    assert_eq!(register_text(Some(5)), "0x0000000000000005");
    assert_eq!(register_text(Some(0)), "0x0000000000000000");
    assert_eq!(register_text(Some(0x55d0_c8a3_e200)), "0x55d0c8a3e200");
    assert_eq!(register_text(None), "unavailable");
}

#[test]
fn memory_rows_have_eight_bytes_their_text_and_the_highlight() {
    let memory = Memory { address: 0x55d0_c8a3_e300, bytes: b"\0ustar  \0root\0\0\0\0".to_vec(), requested: 17, static_address: None };
    let hits = find_all(&memory.bytes, b"ustar");
    assert_eq!((hits.len(), hits[0].clone()), (1, 1..6));
    let rows = memory_rows(&memory, &hits);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].address, 0x55d0_c8a3_e300);
    assert_eq!(rows[1].address, 0x55d0_c8a3_e308);
    assert_eq!(rows[0].text, ".ustar  ");
    assert_eq!(rows[1].text, ".root...");
    let lit: Vec<&str> = rows[0].bytes.iter().filter(|(_, lit)| *lit).map(|(byte, _)| byte.as_str()).collect();
    assert_eq!(lit, ["75", "73", "74", "61", "72"]);
    assert!(rows[1].bytes.iter().all(|(_, lit)| !lit));
    // A short last row keeps only what was read.
    assert_eq!(rows[2].bytes.len(), 1);
    assert!(find_all(&memory.bytes, b"").is_empty());
}

#[test]
fn a_memory_answer_decodes_its_bytes() {
    let memory = Memory::parse(&recorded(include_str!("../../../tests/fixtures/debug-memory-stack.json"))).unwrap();
    assert_eq!(memory.address, 0x65_7dcf_f938);
    assert_eq!(memory.bytes.len(), 128);
    assert_eq!(memory.word(0, 8), Some(0x7ff7_04aa_15bf));
    assert_eq!(memory.word(124, 8), None);
    assert!(Memory::parse(&serde_json::json!({"status": "failed", "message": "unreadable"})).is_err());
}

#[test]
fn stack_words_pointing_into_code_are_named() {
    let memory = Memory::parse(&recorded(include_str!("../../../tests/fixtures/debug-memory-stack.json"))).unwrap();
    let slide = at_breakpoint().mapping.slide;
    let functions = [
        Extent { start: 0x1_4000_1440, end: 0x1_4000_14a0, name: "read_header".into() },
        Extent { start: 0x1_4000_14f0, end: 0x1_4000_1640, name: "main".into() },
    ];
    let words = stack_words(&memory, 8, slide, &functions);
    assert_eq!(words.len(), 16);
    assert_eq!(words[0].address, 0x65_7dcf_f938);
    // The return address into main (at 0x1400014f0): 0x7ff704aa15bf - slide = 0x1400015bf.
    assert_eq!(words[0].symbol.as_deref(), Some("main+0xcf"));
    // A heap pointer is no code.
    assert_eq!(words[3].symbol, None);
    assert_eq!(symbolize(0x7ff7_04aa_1440, slide.unwrap(), &functions).as_deref(), Some("read_header"));
    // Between functions, and without a slide, nothing is named.
    assert_eq!(symbolize(0x7ff7_04aa_14b0, slide.unwrap(), &functions), None);
    assert!(stack_words(&memory, 8, None, &functions).iter().all(|word| word.symbol.is_none()));
}

#[test]
fn breakpoints_read_back_with_their_static_address() {
    let breakpoints = parse_breakpoints(&recorded(include_str!("../../../tests/fixtures/debug-breakpoints.json"))).unwrap();
    assert_eq!(
        breakpoints,
        [Breakpoint { address: 0x7ff7_04aa_1440, static_address: Some(0x1_4000_1440), function: None, hardware: false }]
    );
    let registers = parse_registers_reply(&recorded(include_str!("../../../tests/fixtures/debug-registers.json"))).unwrap();
    assert_eq!(registers.iter().find(|register| register.name == "rip").and_then(|register| register.value), Some(0x7ff7_04aa_1440));
}

#[test]
fn memory_expressions_read_a_base_and_an_offset() {
    let registers = |name: &str| match name {
        "rsp" => Some(0x1000),
        "v1" => Some(0x55d0_c8a3_e200),
        _ => None,
    };
    let at = |text: &str| Expression::parse(text).and_then(|expression| expression.address(registers));
    assert_eq!(at("v1 + 0x100"), Some(0x55d0_c8a3_e300));
    assert_eq!(at("RSP-16"), Some(0xff0));
    assert_eq!(at("0x10"), Some(0x10));
    assert_eq!(at("rbx"), None, "a name with no value");
    assert_eq!(at("rsp - 0x2000"), None, "below zero");
    assert_eq!(Expression::parse("v1 + "), None);
    assert_eq!(Expression::parse("*v1"), None);
}

#[test]
fn requests_name_the_binary_and_the_place() {
    let binary = BinaryRef::Id("ab".into());
    assert_eq!(open(&binary, "WSL-gdbserver"), serde_json::json!({"binary_id": "ab", "profile": "WSL-gdbserver"}));
    assert_eq!(
        breakpoint(&binary, false, &Location::Static(0x1_4000_1440)),
        serde_json::json!({"binary_id": "ab", "action": "clear", "static_address": "0x140001440"})
    );
    assert_eq!(read_memory(&binary, &Location::Runtime(16), 1 << 20)["length"], MAX_READ);
    assert_eq!(write_memory(&binary, 0x10, &[0x90, 0xc3])["hex"], "90c3");
    assert_eq!(run(&binary, Run::Step)["action"], "step");
}
