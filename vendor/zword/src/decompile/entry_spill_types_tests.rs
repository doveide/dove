//! The entry-spill-types layer (`PassSet::ENTRY_SPILL_TYPES`, profile bit
//! 46): each case is an ELF x86-64 function given by its instruction bytes,
//! calling libc functions through their PLT entries (whose prototypes are
//! the embedded database's rows), printed under the dispatcher before the
//! layer and under `current()`. The expected text is worked out from the
//! listing beside the case.

use super::calls::{Callee, CalleeSource, Prototype};
use super::pipeline::{GraphSideInfo, Output, native};
use super::profile::{self, SemanticProfile};
use super::protos;
use super::ssa_build::BuildOptions;
use crate::analysis::{AnalysisStatus, Block, FunctionGraph};
use crate::ir::lift_function_for_schema;

const ENTRY: u64 = 0x1000;
const STRLEN: u64 = 0x9000;
const PRINTF: u64 = 0x9010;
const FORMAT_STRING: u64 = 0x2000;
const FORMAT_INTEGER: u64 = 0x2010;

/// PLT entries of libc functions and the strings of the image, by address.
struct Plt;

impl Plt {
    fn named(address: u64) -> Option<&'static str> {
        match address {
            STRLEN => Some("strlen"),
            PRINTF => Some("printf"),
            _ => None,
        }
    }
}

impl CalleeSource for Plt {
    fn name(&self, address: u64) -> Option<String> {
        Self::named(address).map(str::to_owned)
    }

    fn prototype(&self, callee: &Callee<'_>) -> Option<Prototype> {
        let Callee::Address(address) = *callee else {
            return None;
        };
        let family = protos::Family::for_format("elf")?;
        let found = protos::lookup(family, None, Self::named(address)?)?;
        super::callees::convert(found.prototype, "elf", "x86_64")
    }

    fn string_at(&self, address: u64) -> Option<(String, bool)> {
        match address {
            FORMAT_STRING => Some(("name: %s\n".to_owned(), false)),
            FORMAT_INTEGER => Some(("count: %lu\n".to_owned(), false)),
            _ => None,
        }
    }
}

/// One instruction: its bytes, or a `call rel32` to a target.
enum Insn<'a> {
    Bytes(&'a [u8]),
    Call(u64),
}

/// One block of instructions from `ENTRY`.
fn block(instructions: &[Insn<'_>]) -> FunctionGraph {
    let mut graph = super::macho_cleanup::tests::fixture();
    graph.architecture = "x86_64".to_owned();
    graph.format = "elf".to_owned();
    graph.exception_cleanup = None;
    graph.status = AnalysisStatus::Complete;
    graph.entry = ENTRY;
    graph.warnings.clear();
    graph.call_targets.clear();
    let template = graph.blocks[0].instructions[0].clone();
    let mut records = Vec::new();
    let mut address = ENTRY;
    for instruction in instructions {
        let (bytes, call) = match *instruction {
            Insn::Bytes(bytes) => (bytes.to_vec(), false),
            Insn::Call(target) => {
                let rel = (target as i64 - (address as i64 + 5)) as i32;
                let mut bytes = vec![0xe8];
                bytes.extend_from_slice(&rel.to_le_bytes());
                if !graph.call_targets.contains(&target) {
                    graph.call_targets.push(target);
                }
                (bytes, true)
            }
        };
        let mut record = template.clone();
        record.address = address;
        record.size = bytes.len() as u32;
        record.bytes = crate::analysis::RecordBytes::new(&bytes);
        record.flow = if call { "call" } else { "next" }.into();
        record.text = String::new();
        record.successors.clear();
        address += bytes.len() as u64;
        records.push(record);
    }
    graph.instruction_count = records.len();
    graph.blocks = vec![Block {
        start: ENTRY,
        instructions: records,
        successors: smallvec::SmallVec::new(),
    }];
    graph.limits.max_instructions = 4096;
    graph.limits.max_blocks = 256;
    graph
}

fn run_with(graph: &FunctionGraph, dispatcher: &'static SemanticProfile) -> Output {
    let selected = profile::for_graph(dispatcher, graph);
    let options = BuildOptions {
        call_results: true,
        ..BuildOptions::default()
    };
    let ir = lift_function_for_schema(graph, selected.ir_schema);
    let side = GraphSideInfo::for_semantics(graph, selected, &Plt);
    native(ir, side, selected, &options, &Plt)
}

/// The text before the layer and with it.
fn texts(instructions: &[Insn<'_>]) -> (String, String) {
    let graph = block(instructions);
    let before = run_with(&graph, profile::before_entry_spill_types());
    // The dispatcher with the layer and none after it (the
    // source-expressions layer, bit 50, comes later).
    let after = run_with(&graph, profile::before_source_expressions());
    assert!(after.profile.has_entry_spill_types());
    assert!(!before.profile.has_entry_spill_types());
    assert_eq!(
        profile::without_entry_spill_types(after.profile),
        before.profile
    );
    assert_eq!(after.decompilation.status, before.decompilation.status);
    (before.decompilation.text(), after.decompilation.text())
}

fn header(text: &str) -> &str {
    text.lines()
        .find(|line| line.contains("sub_1000("))
        .unwrap_or_else(|| panic!("no definition in:\n{text}"))
}

fn has(text: &str, line: &str) {
    assert!(
        text.lines().any(|candidate| candidate.trim() == line),
        "missing `{line}` in:\n{text}"
    );
}

const PROLOGUE: [Insn<'static>; 3] = [
    Insn::Bytes(&[0x55]),                   // push rbp
    Insn::Bytes(&[0x48, 0x89, 0xe5]),       // mov rbp, rsp
    Insn::Bytes(&[0x48, 0x83, 0xec, 0x20]), // sub rsp, 0x20
];
const SPILL_RDI: Insn<'static> = Insn::Bytes(&[0x48, 0x89, 0x7d, 0xf8]); // mov [rbp-8], rdi
const RELOAD_RDI: [Insn<'static>; 2] = [
    Insn::Bytes(&[0x48, 0x8b, 0x45, 0xf8]), // mov rax, [rbp-8]
    Insn::Bytes(&[0x48, 0x89, 0xc7]),       // mov rdi, rax
];
const EPILOGUE: [Insn<'static>; 2] = [
    Insn::Bytes(&[0xc9]), // leave
    Insn::Bytes(&[0xc3]), // ret
];

fn function(parts: &[&[Insn<'static>]]) -> Vec<Insn<'static>> {
    let mut out = Vec::new();
    for part in parts {
        for insn in *part {
            out.push(match insn {
                Insn::Bytes(bytes) => Insn::Bytes(bytes),
                Insn::Call(target) => Insn::Call(*target),
            });
        }
    }
    out
}

/// Bit 48, over called starts (bit 47) and explicit operands (bit 46),
/// which apply before it.
#[test]
fn the_layer_is_bit_48_over_called_starts() {
    let before = profile::before_entry_spill_types();
    let now = profile::with_entry_spill_types(before);
    assert_eq!(now, profile::before_source_expressions());
    assert_eq!(profile::without_entry_spill_types(now), before);
    assert_eq!(now.id, before.id | (1 << 48));
    assert!(now.has_entry_spill_types() && now.has_called_starts());
    assert!(now.has_explicit_operands() && now.has_loads_read_once());
    assert!(!before.has_entry_spill_types() && before.has_called_starts());
}

/// `push rbp; mov rbp, rsp; sub rsp, 0x20; mov [rbp-8], rdi;
/// mov rax, [rbp-8]; mov rdi, rax; call strlen; leave; ret`: the spill slot
/// only holds the entry rdi, so the reload passed to `strlen` is rdi and the
/// parameter takes strlen's `const char *`. The text still reads `rdi` there.
#[test]
fn a_parameter_reloaded_from_its_spill_slot_takes_the_prototype_type() {
    let insns = function(&[
        &PROLOGUE,
        &[SPILL_RDI],
        &RELOAD_RDI,
        &[Insn::Call(STRLEN)],
        &EPILOGUE,
    ]);
    let (before, after) = texts(&insns);
    assert!(header(&before).contains("uint64_t rdi"), "{before}");
    assert!(header(&after).contains("const char *rdi"), "{after}");
    has(&after, "return strlen(rdi);");
    assert!(!after.contains("local_"), "{after}");
}

/// The slot is written again after the call (`mov [rbp-8], rax`): a reload
/// may read a value other than the entry rdi, so nothing is joined.
#[test]
fn a_slot_written_again_joins_nothing() {
    let insns = function(&[
        &PROLOGUE,
        &[SPILL_RDI],
        &RELOAD_RDI,
        &[
            Insn::Call(STRLEN),
            Insn::Bytes(&[0x48, 0x89, 0x45, 0xf8]), // mov [rbp-8], rax
            Insn::Bytes(&[0x48, 0x8b, 0x45, 0xf8]), // mov rax, [rbp-8]
        ],
        &EPILOGUE,
    ]);
    let (before, after) = texts(&insns);
    assert_eq!(before, after);
    assert!(!header(&after).contains("char *rdi"), "{after}");
}

/// A frame address below the slot is passed to a call (`lea rdi,
/// [rbp-0x18]; call strlen`): the object there may reach the slot, so
/// nothing is joined.
#[test]
fn a_frame_address_let_go_of_below_the_slot_joins_nothing() {
    let insns = function(&[
        &PROLOGUE,
        &[
            SPILL_RDI,
            Insn::Bytes(&[0x48, 0x8d, 0x7d, 0xe8]), // lea rdi, [rbp-0x18]
            Insn::Call(STRLEN),
        ],
        &RELOAD_RDI,
        &[Insn::Call(STRLEN)],
        &EPILOGUE,
    ]);
    let (before, after) = texts(&insns);
    assert_eq!(before, after);
    assert!(!header(&after).contains("char *rdi"), "{after}");
}

/// `mov rsi, rdi; mov edi, "name: %s\n"; xor eax, eax; call printf; ret`:
/// the format's `%s` takes a `char *`, so rdi, which nothing else types, is
/// one.
#[test]
fn a_format_strings_percent_s_argument_is_a_char_pointer() {
    let insns = [
        Insn::Bytes(&[0x48, 0x89, 0xfe]),             // mov rsi, rdi
        Insn::Bytes(&[0xbf, 0x00, 0x20, 0x00, 0x00]), // mov edi, 0x2000
        Insn::Bytes(&[0x31, 0xc0]),                   // xor eax, eax
        Insn::Call(PRINTF),
        Insn::Bytes(&[0xc3]), // ret
    ];
    let (before, after) = texts(&insns);
    assert!(!header(&before).contains("char *rdi"), "{before}");
    assert!(header(&after).contains("char *rdi"), "{after}");
    assert!(after.contains("printf(\"name: %s"), "{after}");
}

/// The same call with `%lu`: nothing says the argument is a pointer.
#[test]
fn an_integer_conversion_types_nothing() {
    let insns = [
        Insn::Bytes(&[0x48, 0x89, 0xfe]),             // mov rsi, rdi
        Insn::Bytes(&[0xbf, 0x10, 0x20, 0x00, 0x00]), // mov edi, 0x2010
        Insn::Bytes(&[0x31, 0xc0]),                   // xor eax, eax
        Insn::Call(PRINTF),
        Insn::Bytes(&[0xc3]), // ret
    ];
    let (before, after) = texts(&insns);
    assert_eq!(before, after);
}

#[test]
fn printf_string_arguments_follow_the_conversions() {
    use super::calls::printf_string_arguments;
    assert_eq!(
        printf_string_arguments("printf", "%s=%d %*s %ls %%s %p\n"),
        Some(vec![true, false, false, true, false, false])
    );
    assert_eq!(
        printf_string_arguments("__fprintf_chk", "%.*s: %s"),
        Some(vec![false, true, true])
    );
    // Positions, scanf and unknown names are not followed.
    assert_eq!(printf_string_arguments("printf", "%1$s"), None);
    assert_eq!(printf_string_arguments("scanf", "%s"), None);
    assert_eq!(printf_string_arguments("puts", "%s"), None);
}
