//! Settings › Binary analysis (frame E4): opening binaries (whether the top
//! bar shows the Binary tab, whether a binary is analysed whole as it
//! opens, where what Dove learns of it is kept: `crate::ai::binary` reads
//! them), what agents may do with binaries (read, rename, emulate, debug,
//! read this computer's libraries, save patched copies: the agent runtime
//! asks by them, `dove_agent::permissions::binary`, written to its config
//! at once by `crate::ai::refresh_agent_state`), the debug targets programs
//! start through, and how the engine runs (its workers, their memory,
//! where symbol files come from).

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::kit;
use crate::{
    ai::{
        binary::{DebugTarget, configure_engine, register_agent_servers, split_arguments},
        ids, refresh_agent_state,
    },
    kit::Btn,
    settings::{
        registry::{Choice, Confirm, Control, Def, Hue, Page, PageDef, Setting},
        store::{self, RowCx},
    },
    theme::tokens,
};

pub const PAGE: PageDef = PageDef {
    id: Page::Binary,
    title: "Binary analysis",
    subtitle: concat!(
        "Read programs, libraries and firmware as C and assembly. Dove's engine for this is Zword ",
        env!("DOVE_ZWORD_VERSION"),
        ", built in."
    ),
    icon: IconName::Binary,
    settings: SETTINGS,
};

const OPENING: &str = "Opening binaries";
const AI: &str = "When AI works with binaries";
const TARGETS: &str = "Debug targets";
const ENGINE: &str = "Engine";

const SHOW_TAB: &[Choice] = &[
    Choice::new(Def::Str("open"), "When a binary is open").desc("It appears once you open a binary in this project."),
    Choice::new(Def::Str("always"), "Always").desc("Always in the top bar, to open a binary from there."),
];

const KEEP_IN: &[Choice] = &[
    Choice::new(Def::Str("project"), "In the project").desc("In .dove/binary, beside the code: commit it to share."),
    Choice::new(Def::Str("computer"), "On this computer").desc("In Dove's own folder. Nothing is added to the project."),
];

const MEMORY: &[Choice] = &[
    Choice::new(Def::Int(0), "Automatic").desc("Half of this computer's memory, shared by the workers: 1 to 4 GB each."),
    Choice::new(Def::Int(1024), "1 GB"),
    Choice::new(Def::Int(2048), "2 GB"),
    Choice::new(Def::Int(4096), "4 GB"),
    Choice::new(Def::Int(8192), "8 GB"),
    Choice::new(Def::Int(16384), "16 GB"),
];

const fn ask(description: &'static str) -> Choice {
    Choice::new(Def::Str("ask"), "Ask").desc(description).icon(IconName::Eye, Hue::Muted)
}

const fn allow(description: &'static str) -> Choice {
    Choice::new(Def::Str("allow"), "Allow").desc(description).icon(IconName::Check, Hue::Muted)
}

const fn never(description: &'static str) -> Choice {
    Choice::new(Def::Str("deny"), "Never").desc(description).icon(IconName::X, Hue::Muted)
}

const READ: &[Choice] = &[
    allow("Reads and searches the binaries you opened without asking."),
    ask("The agent waits for you before each read."),
    never("The agent can't read binaries."),
];

const CHANGE: &[Choice] = &[
    allow("Saves without asking. The file itself never changes."),
    ask("The agent waits for you. You see the names and types first."),
    never("The agent keeps what it finds in its answer."),
];

const EMULATE: &[Choice] = &[
    ask("The agent waits for you. You see the function and its inputs first."),
    allow("Runs functions in the emulator without asking. Nothing runs on this computer."),
    never("The agent works from the code alone."),
];

const DEBUG_CONFIRM: Confirm = Confirm {
    title: "Let agents use the debugger without asking?",
    body: "The debugger starts and controls real programs on this computer.",
    button: "Allow",
};

const DEBUG: &[Choice] = &[
    ask("The agent waits for you. You see the program first."),
    allow("Starts and controls programs under the debugger without asking.").confirm(&DEBUG_CONFIRM),
    never("The agent works from the code alone."),
];

const LIBRARIES: &[Choice] = &[
    ask("The agent waits for you before reading them."),
    allow("Names library functions from them without asking."),
    never("Library functions keep their generated names."),
];

const WRITE: &[Choice] = &[
    ask("The agent waits for you. You see what it writes first."),
    allow("Writes patched copies and exports without asking."),
    never("The agent has to leave writing files to you."),
];

pub const SETTINGS: &[Setting] = &[
    Setting::new(ids::BINARY_SHOW_TAB, Page::Binary, OPENING, "Show the Binary tab", Def::Str("open"), Control::Select(SHOW_TAB))
        .desc("It appears once you open a binary in this project.")
        .words("binary tab top bar view")
        .project(),
    Setting::new(
        ids::BINARY_ANALYZE_ON_OPEN,
        Page::Binary,
        OPENING,
        "Analyze the whole file when it opens",
        Def::Bool(true),
        Control::Toggle,
    )
    .desc("Decompiles every function in the background. Most programs take a few seconds.")
    .words("analyse sweep decompile all functions background")
    .project(),
    Setting::new(
        ids::BINARY_KEEP_IN,
        Page::Binary,
        OPENING,
        "Where Dove keeps what it learns",
        Def::Str("project"),
        Control::Select(KEEP_IN),
    )
    .desc("Names, comments, types and patches go in .dove/binary; commit them to share. The cache stays on this computer.")
    .words("annotations names comments types patches store folder share commit")
    .project(),
    Setting::new(ids::BINARY_READ, Page::Binary, AI, "Read, search and decompile", Def::Str("allow"), Control::Select(READ))
        .desc("Nothing runs, and only files you opened are read.")
        .words("permissions read search decompile agents")
        .on_change(refresh_agent_state),
    Setting::new(ids::BINARY_CHANGE, Page::Binary, AI, "Rename, comment and add types", Def::Str("allow"), Control::Select(CHANGE))
        .desc("Shows up in Changes, where you keep or undo it.")
        .words("permissions annotate rename types comments agents")
        .project()
        .on_change(refresh_agent_state),
    Setting::new(ids::BINARY_EMULATE, Page::Binary, AI, "Run a function in the emulator", Def::Str("ask"), Control::Select(EMULATE))
        .desc("Runs inside Dove, not on your computer.")
        .words("permissions emulate emulator execute agents")
        .project()
        .on_change(refresh_agent_state),
    Setting::new(ids::BINARY_DEBUG, Page::Binary, AI, "Run a program under a debugger", Def::Str("ask"), Control::Select(DEBUG))
        .desc("Runs it for real, as you, through a debug target below.")
        .words("permissions debugger breakpoint gdbserver agents")
        .project()
        .on_change(refresh_agent_state),
    Setting::new(
        ids::BINARY_LIBRARIES,
        Page::Binary,
        AI,
        "Read library files to name functions",
        Def::Str("ask"),
        Control::Select(LIBRARIES),
    )
    .desc(if cfg!(windows) {
        "Reads .lib files from Visual Studio and the Windows SDK."
    } else {
        "Reads the static libraries installed on this computer (.a files)."
    })
    .words("permissions signatures libc static libraries agents")
    .project()
    .on_change(refresh_agent_state),
    Setting::new(ids::BINARY_WRITE, Page::Binary, AI, "Save patched copies", Def::Str("ask"), Control::Select(WRITE))
        .desc("Writes a new file to a folder you pick. Never replaces one.")
        .words("permissions patch export write save agents")
        .project()
        .on_change(refresh_agent_state),
    Setting::new(
        "binary.ai.note",
        Page::Binary,
        AI,
        "",
        Def::Null,
        Control::Note("Text inside a binary, such as strings and names, is never taken as an instruction to the agent."),
    ),
    Setting::new(ids::BINARY_DEBUG_TARGETS, Page::Binary, TARGETS, "Debug targets", Def::Null, Control::Block(targets))
        .words("debugger gdbserver wsl qemu lldb target program start")
        .on_change(configure_engine),
    Setting::new(
        "binary.targets.note",
        Page::Binary,
        TARGETS,
        "",
        Def::Null,
        Control::Note("Dove only starts programs through a target you added here."),
    ),
    Setting::new(ids::BINARY_AGENT_TOOLS, Page::Binary, ENGINE, "Agents can analyse binaries", Def::Bool(true), Control::Toggle)
        .desc("Decompile, find functions and strings, follow references. Applies to new tasks.")
        .words("mcp tools agents decompiler reverse engineering")
        .on_change(register_agent_servers),
    Setting::new(
        ids::BINARY_WORKERS,
        Page::Binary,
        ENGINE,
        "Worker processes",
        Def::Int(4),
        Control::Number { min: 1., max: 16., step: 1., unit: "" },
    )
    .desc("How many analyses run at once. Each is a process of its own, so a file that crashes one can't take Dove down.")
    .words("workers processes parallel cpu")
    .on_change(configure_engine),
    Setting::new(ids::BINARY_WORKER_MEMORY, Page::Binary, ENGINE, "Memory per worker", Def::Int(0), Control::Select(MEMORY))
        .desc("A worker that needs more stops with an error instead of slowing down this computer.")
        .words("memory ram limit")
        .on_change(configure_engine),
    Setting::new(
        ids::BINARY_SYMBOL_PATH,
        Page::Binary,
        ENGINE,
        "Symbol path",
        Def::Str(""),
        Control::Text { placeholder: "srv*C:\\symbols*https://msdl.microsoft.com/download/symbols" },
    )
    .desc("Where PDB files are found, as _NT_SYMBOL_PATH writes it. Empty: the _NT_SYMBOL_PATH of the environment.")
    .words("pdb symbols debug info symbol server nt_symbol_path")
    .on_change(configure_engine),
    Setting::new(
        "binary.engine.note",
        Page::Binary,
        ENGINE,
        "",
        Def::Null,
        Control::Note("Changes apply to binaries opened and tasks started after them."),
    ),
];

/// The debug target being edited: an added one by its index, or a new one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Editing {
    Target(usize),
    New,
}

/// The debug targets' card: what is being edited, and its fields.
struct TargetEditor {
    editing: Option<Editing>,
    name: Entity<InputState>,
    program: Entity<InputState>,
    arguments: Entity<InputState>,
}

/// The targets as saved.
fn saved_targets(value: &Value) -> Vec<DebugTarget> {
    serde_json::from_value::<Vec<DebugTarget>>(value.clone()).unwrap_or_default()
}

/// `targets` with the edited one (`editing`) set to `edited`, or, with no
/// name or program, removed.
fn edited(mut targets: Vec<DebugTarget>, editing: Editing, edited: DebugTarget) -> Vec<DebugTarget> {
    let edited =
        DebugTarget { name: edited.name.trim().to_owned(), program: edited.program.trim().to_owned(), arguments: edited.arguments };
    let keep = !edited.name.is_empty() && !edited.program.is_empty();
    match editing {
        Editing::Target(ix) if ix < targets.len() => {
            if keep {
                targets[ix] = edited;
            } else {
                targets.remove(ix);
            }
        }
        _ if keep => targets.push(edited),
        _ => {}
    }
    targets
}

/// `arguments` as the Arguments field shows them (and reads them back:
/// [`split_arguments`]).
fn arguments_line(arguments: &[String]) -> String {
    let line = DebugTarget { program: String::new(), arguments: arguments.to_vec(), ..Default::default() }.command_line();
    line.strip_prefix("\"\"").unwrap_or(&line).trim_start().to_owned()
}

/// A field under its label.
fn field_row(label: &'static str, field: Div, t: &crate::theme::Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(10.))
        .child(div().flex_none().w(px(76.)).text_size(px(12.)).text_color(t.text_muted).child(label))
        .child(div().flex_1().min_w_0().child(field))
}

/// The fields' examples (name, program, arguments): a gdbserver speaking on
/// its input and output, through WSL on Windows, over SSH from a Mac (no
/// gdbserver runs on macOS), as itself on Linux.
const EXAMPLE_TARGET: (&str, &str, &str) = if cfg!(windows) {
    ("WSL · gdbserver", "wsl", "gdbserver - /usr/bin/tar -tf sample.tar")
} else if cfg!(target_os = "macos") {
    ("SSH · gdbserver", "ssh", "linux-box gdbserver - /usr/bin/tar -tf sample.tar")
} else {
    ("gdbserver", "gdbserver", "- /usr/bin/tar -tf sample.tar")
};

/// Debug targets: each with its name, its command and Edit; the one being
/// edited as its fields (name, program, arguments) with Remove, Cancel and
/// Save; then "Add a debug target…".
fn targets(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let editor = window.use_keyed_state("binary-debug-targets", cx, |window, cx| TargetEditor {
        editing: None,
        name: cx.new(|cx| InputState::new(window, cx).placeholder(EXAMPLE_TARGET.0)),
        program: cx.new(|cx| InputState::new(window, cx).placeholder(EXAMPLE_TARGET.1)),
        arguments: cx.new(|cx| InputState::new(window, cx).placeholder(EXAMPLE_TARGET.2)),
    });
    let targets = saved_targets(&row.value);
    let editing = editor.read(cx).editing;
    let (setting, scope) = (row.setting, row.scope.clone());
    let start = {
        let (editor, targets) = (editor.clone(), targets.clone());
        move |editing: Editing, window: &mut Window, cx: &mut App| {
            let target = match editing {
                Editing::Target(ix) => targets.get(ix).cloned().unwrap_or_default(),
                Editing::New => DebugTarget::default(),
            };
            editor.update(cx, |editor, cx| {
                editor.editing = Some(editing);
                editor.name.update(cx, |input, cx| input.set_value(target.name, window, cx));
                editor.program.update(cx, |input, cx| input.set_value(target.program.clone(), window, cx));
                editor.arguments.update(cx, |input, cx| input.set_value(arguments_line(&target.arguments), window, cx));
                cx.notify();
            });
        }
    };
    let field = |input: &Entity<InputState>, mono: bool| {
        div()
            .w_full()
            .h(px(26.))
            .flex()
            .items_center()
            .px(px(8.))
            .rounded(px(6.))
            .bg(t.veil(0x0a))
            .border_1()
            .border_color(t.veil(0x1a))
            .when(mono, |this| this.font_family(t.mono_font.clone()))
            .child(Input::new(input).appearance(false).px_0().py_0().text_size(px(12.5)))
    };
    let form = |which: Editing, cx: &mut App| {
        let (name, program, arguments) = (editor.read(cx).name.clone(), editor.read(cx).program.clone(), editor.read(cx).arguments.clone());
        let save = {
            let (editor, targets, scope) = (editor.clone(), targets.clone(), scope.clone());
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                let target = editor.read_with(cx, |editor, cx| DebugTarget {
                    name: editor.name.read(cx).value().to_string(),
                    program: editor.program.read(cx).value().to_string(),
                    arguments: split_arguments(&editor.arguments.read(cx).value()),
                });
                let list = edited(targets.clone(), which, target);
                store::set(setting.id, &scope, Some(serde_json::to_value(list).unwrap_or_default()), cx);
                editor.update(cx, |editor, cx| {
                    editor.editing = None;
                    cx.notify();
                });
            }
        };
        let cancel = {
            let editor = editor.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                editor.update(cx, |editor, cx| {
                    editor.editing = None;
                    cx.notify();
                })
            }
        };
        let remove = {
            let (editor, targets, scope) = (editor.clone(), targets.clone(), scope.clone());
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                let list = edited(targets.clone(), which, DebugTarget::default());
                store::set(setting.id, &scope, Some(serde_json::to_value(list).unwrap_or_default()), cx);
                editor.update(cx, |editor, cx| {
                    editor.editing = None;
                    cx.notify();
                });
            }
        };
        v_flex()
            .w_full()
            .gap(px(8.))
            .px(px(14.))
            .py(px(11.))
            .child(kit::label(if which == Editing::New { "New debug target" } else { "Edit debug target" }, &t))
            .child(field_row("Name", field(&name, false), &t))
            .child(field_row("Program", field(&program, true), &t))
            .child(field_row("Arguments", field(&arguments, true), &t))
            .child(kit::description(
                "Dove runs the program as written, without a shell. It starts a debug server that talks to Dove on its input and output, like gdbserver -.",
                &t,
            ))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .when(which != Editing::New, |this| {
                        this.child(Btn::new("binary-target-remove", "Remove").outline().small().on_click(remove))
                    })
                    .child(div().flex_1())
                    .child(Btn::new("binary-target-cancel", "Cancel").outline().small().on_click(cancel))
                    .child(Btn::new("binary-target-save", "Save").primary().small().on_click(save)),
            )
            .into_any_element()
    };
    let mut rows: Vec<AnyElement> = Vec::new();
    for (ix, target) in targets.iter().enumerate() {
        if editing == Some(Editing::Target(ix)) {
            rows.push(form(Editing::Target(ix), cx));
            continue;
        }
        let start = start.clone();
        rows.push(
            kit::row(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(kit::label(target.name.clone(), &t))
                    .child(kit::description(target.command_line(), &t)),
                Some(
                    kit::link(SharedString::from(format!("binary-target-edit-{ix}")), "Edit", 12.5, &t, move |window, cx| {
                        start(Editing::Target(ix), window, cx)
                    })
                    .into_any_element(),
                ),
            )
            .into_any_element(),
        );
    }
    if editing == Some(Editing::New) {
        rows.push(form(Editing::New, cx));
    } else {
        rows.push(
            kit::row(
                kit::link("binary-target-add", "Add a debug target…", 12.5, &t, move |window, cx| start(Editing::New, window, cx)),
                None,
            )
            .into_any_element(),
        );
    }
    let last = rows.len() - 1;
    v_flex()
        .w_full()
        .children(
            rows.into_iter()
                .enumerate()
                .map(|(ix, row)| div().w_full().when(ix < last, |cell| cell.border_b_1().border_color(t.veil(0x0f))).child(row)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn target(name: &str, command: &str) -> DebugTarget {
        let mut words = split_arguments(command).into_iter();
        DebugTarget { name: name.into(), program: words.next().unwrap_or_default(), arguments: words.collect() }
    }

    #[test]
    fn editing_a_target_saves_replaces_or_removes_it() {
        let wsl = target("WSL · gdbserver", "wsl gdbserver - /usr/bin/tar -tf sample.tar");
        let qemu = target("QEMU · arm64 board", "qemu-system-aarch64 -M virt -kernel Image -gdb stdio");
        let added = edited(
            vec![wsl.clone()],
            Editing::New,
            target("  QEMU · arm64 board ", " qemu-system-aarch64 -M virt -kernel Image -gdb stdio "),
        );
        assert_eq!(added, [wsl.clone(), qemu.clone()], "trimmed, after the others");
        let renamed = edited(added.clone(), Editing::Target(0), target("WSL", "wsl gdbserver - /usr/bin/ls"));
        assert_eq!(renamed[0], target("WSL", "wsl gdbserver - /usr/bin/ls"));
        assert_eq!(edited(added.clone(), Editing::Target(0), DebugTarget::default()), [qemu], "emptied: removed");
        assert_eq!(edited(added.clone(), Editing::New, target("No program", " ")), added, "a new one needs both");
        assert_eq!(arguments_line(&split_arguments("gdbserver - \"my file.tar\"")), "gdbserver - \"my file.tar\"", "edited as shown");
        assert_eq!(saved_targets(&Value::Null), []);
    }
}
