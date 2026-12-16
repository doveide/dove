//! The card of an agent asking before it does something with a binary
//! that Settings › Binary analysis has set to Ask (E2 "An agent asks before
//! it runs a program", state 20 "Asking first"): "Worker wants to run a
//! program · needs you", what it would do in plain words, the command a
//! debug target runs, what that risks, and Deny, Allow for <program> (the
//! rest of the task, that program only: `permissions::binary::grant_key`)
//! and Allow once. The engine's tool names never show.

use dove_agent::permissions::{Category, binary};
use dove_agents::{Approval, Item, McpCard, ToolCall, ToolCard};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;
use serde_json::Value;

use super::{At, asker};
use crate::{
    agents::AgentSession,
    ai::binary::{DebugTarget, debug_targets},
    kit::Control as _,
    theme::{Tokens, tokens, with_alpha},
};

/// What a binary request says, in the design's words.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Ask {
    icon: IconName,
    /// After the agent's name: "wants to run a program".
    wants: &'static str,
    /// What it would do.
    says: String,
    /// The command a debug target runs.
    command: Option<String>,
    /// What running it risks.
    risk: Option<String>,
    /// The quiet answer that allows it for the rest of the task ("Allow for
    /// tar"), when the card has one.
    allow_for: Option<String>,
    /// The light answer that goes ahead.
    go: Go,
}

/// What the light answer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Go {
    /// Allow this call, worded so ("Allow", "Allow once").
    Once(&'static str),
    /// Allow the category in this project (`.dove/settings.json`'s setting
    /// `id`), then this call: "Allow for this project".
    Project(&'static str),
}

impl Go {
    fn label(self) -> &'static str {
        match self {
            Go::Once(label) => label,
            Go::Project(_) => "Allow for this project",
        }
    }
}

/// The file name of a binary as a call names it (a path or an ID).
fn program_name(binary: &str) -> String {
    if dove_binary::wire::common::valid_binary_id(binary) {
        return binary.chars().take(12).collect();
    }
    let name = std::path::Path::new(binary).file_name().map_or_else(|| binary.to_owned(), |name| name.to_string_lossy().into_owned());
    dove_binary::wire::text::label(&name)
}

/// Whether `target` runs its program inside WSL.
fn in_wsl(target: &DebugTarget) -> bool {
    std::path::Path::new(target.program.trim()).file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("wsl"))
}

/// What the Zword tool `tool`, called with `args` and judged `category`,
/// asks, in the design's words (the agent's own are the message above the
/// card). `None`: no binary request (reading, or a tool the table doesn't
/// know: the plain card).
fn ask(category: Category, tool: &str, args: &Value, targets: &[DebugTarget]) -> Option<Ask> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
    let binary = text("path").or_else(|| text("binary_id")).map(program_name);
    let the_binary = binary.clone().unwrap_or_else(|| "the binary".to_owned());
    let function =
        text("name").or_else(|| text("function")).map(dove_binary::wire::text::label).or_else(|| text("address").map(str::to_owned));
    Some(match category {
        Category::BinaryDebug => {
            let target =
                text("profile").and_then(|profile| targets.iter().find(|target| target.profile() == profile || target.name == profile));
            let command = target.map(DebugTarget::command_line);
            let inside_wsl = target.is_some_and(in_wsl);
            // Resuming, reading, breakpoints and closing don't ask: they are
            // steps of the run you allowed (`permissions::binary`).
            let doing = match tool {
                "debug_open" => format!("Start {the_binary} under the debugger."),
                "debug_write" => format!("Write into {the_binary}'s memory while it is stopped."),
                "debug_call" => format!("Call {} inside {the_binary}.", function.as_deref().unwrap_or("a function")),
                _ => format!("Use the debugger on {the_binary}."),
            };
            let risk = if inside_wsl {
                format!("This runs {the_binary} for real, as you, inside WSL. It can read and change your files there.")
            } else {
                format!("This runs {the_binary} for real, as you, on this computer. It can read and change your files.")
            };
            Ask {
                icon: IconName::Bug,
                wants: "wants to run a program",
                says: doing,
                command,
                risk: Some(risk),
                allow_for: Some(format!("Allow for {the_binary}")),
                go: Go::Once("Allow once"),
            }
        }
        Category::BinaryEmulate => {
            let inputs = ["inputs", "args", "arguments"].iter().find_map(|key| args.get(*key).and_then(Value::as_array)).map(Vec::len);
            let what = function.unwrap_or_else(|| "a function".to_owned());
            let run = match inputs {
                Some(1) => format!("Run {what} on 1 input."),
                Some(n) if n > 1 => format!("Run {what} on {n} inputs."),
                _ => format!("Run {what}."),
            };
            Ask {
                icon: IconName::Play,
                wants: "wants to use the emulator",
                says: format!("{run} It runs inside Dove, not on your computer."),
                command: None,
                risk: None,
                allow_for: None,
                go: Go::Once("Allow"),
            }
        }
        Category::BinaryLibraries => Ask {
            icon: IconName::Library,
            wants: "wants to read library files",
            says: "The static libraries installed on this computer, to name library functions.".to_owned(),
            command: None,
            risk: None,
            allow_for: None,
            go: Go::Project(crate::ai::ids::BINARY_LIBRARIES),
        },
        Category::BinaryWrite => {
            let says = match text("out") {
                Some(out) => format!("{}. It's a new file; nothing is replaced.", dove_binary::wire::text::label(out)),
                None => format!("The names and types of {the_binary}, for another tool. It's a new file; nothing is replaced."),
            };
            Ask {
                icon: IconName::Save,
                wants: "wants to save a file",
                says,
                command: None,
                risk: None,
                allow_for: None,
                go: Go::Once("Allow once"),
            }
        }
        Category::BinaryChange => {
            let edits = args.get("edits").and_then(Value::as_array).map(Vec::len);
            let says = match edits {
                Some(n) => format!(
                    "{n} {} in {the_binary}. It shows up in Changes, where you keep or undo it.",
                    if n == 1 { "change" } else { "changes" }
                ),
                None => format!("Names and types in {the_binary}. It shows up in Changes, where you keep or undo it."),
            };
            Ask {
                icon: IconName::Pencil,
                wants: "wants to change names",
                says,
                command: None,
                risk: None,
                allow_for: Some("Allow for this task".to_owned()),
                go: Go::Once("Allow once"),
            }
        }
        _ => return None,
    })
}

/// The call `approval` is about, in `session`'s transcript.
fn call_of(session: &Entity<AgentSession>, approval: &Approval, cx: &App) -> Option<ToolCall> {
    let id = approval.tool.as_ref()?;
    session.read(cx).items().iter().rev().find_map(|item| match item {
        Item::Tool(call) if &call.id == id => Some(call.clone()),
        _ => None,
    })
}

/// The dove tool `call` ran and its arguments, when it is a Zword tool's.
fn zword_call(call: &ToolCall) -> Option<(String, Value)> {
    let (name, card_args) = match &call.card {
        Some(ToolCard::Mcp(McpCard::Call { server, mcp_name, arguments, .. })) if server == binary::SERVER => {
            let args = arguments
                .iter()
                .map(|argument| {
                    (argument.name.clone(), serde_json::from_str(&argument.value).unwrap_or_else(|_| Value::String(argument.value.clone())))
                })
                .collect();
            (mcp_name.clone(), Value::Object(args))
        }
        Some(_) => return None,
        None => {
            let head = call.title.split(": ").next().unwrap_or_default().trim();
            let tool = dove_agent::mcp::mcp_tool_name(binary::SERVER, "x");
            (head.strip_prefix(tool.strip_suffix('x').unwrap_or(&tool))?.to_owned(), Value::Null)
        }
    };
    Some((name, call.input.clone().filter(Value::is_object).unwrap_or(card_args)))
}

/// The card of `approval` when it is a binary request, drawn `at` a place.
pub(super) fn card(session: &Entity<AgentSession>, approval: &Approval, at: At, cx: &mut App) -> Option<AnyElement> {
    approval.request.as_ref()?;
    let call = call_of(session, approval, cx)?;
    let (name, args) = zword_call(&call)?;
    let category = binary::category(&dove_agent::mcp::mcp_tool_name(binary::SERVER, &name), &args)?;
    let (tool, args) = binary::target(&name, &args);
    let ask = ask(category, &tool, &args, &debug_targets())?;
    let t = tokens(cx);
    let (_, who) = asker(session, approval, cx);
    let id = format!("{}-{}", session.entity_id(), approval.id);
    let board = matches!(at, At::Board);
    let header = h_flex()
        .w_full()
        .gap(px(7.))
        .child(Icon::new(ask.icon).size(px(14.)).text_color(t.yellow))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(format!("{who} {}", ask.wants)),
        )
        .child(div().flex_1())
        .child(
            h_flex()
                .flex_none()
                .gap(px(7.))
                .child(div().size(px(6.)).rounded_full().bg(t.yellow))
                .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.yellow).child("needs you")),
        );
    let command = ask.command.clone().map(|command| {
        div()
            .w_full()
            .py(px(6.))
            .px(px(9.))
            .rounded(px(6.))
            .bg(t.shade(0x4d))
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .line_height(px(15.))
            .text_color(t.text)
            .child(command)
    });
    let risk = ask.risk.clone().map(|risk| {
        h_flex()
            .w_full()
            .gap(px(6.))
            .child(Icon::new(IconName::TriangleAlert).size(px(10.)).text_color(t.yellow))
            .child(div().flex_1().min_w_0().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(risk))
    });
    let card = v_flex()
        .id(SharedString::from(format!("request-{id}")))
        .key_context(crate::actions::REQUEST_CONTEXT)
        .on_action({
            let (session, approval) = (session.clone(), approval.id.clone());
            move |_: &crate::actions::AllowRequest, _, cx| {
                if !crate::tasks::answer(&session, &approval, crate::tasks::Answer::Allow, cx) {
                    cx.propagate();
                }
            }
        })
        .on_action({
            let (session, approval) = (session.clone(), approval.id.clone());
            move |_: &crate::actions::DenyRequest, _, cx| {
                if !crate::tasks::answer(&session, &approval, crate::tasks::Answer::Deny, cx) {
                    cx.propagate();
                }
            }
        })
        .on_action({
            let (session, approval) = (session.clone(), approval.id.clone());
            move |_: &crate::actions::AlwaysAllowRequest, _, cx| {
                if !crate::tasks::answer(&session, &approval, crate::tasks::Answer::AlwaysAllow, cx) {
                    cx.propagate();
                }
            }
        })
        .w_full()
        .gap(px(8.))
        .pt(px(10.))
        .px(px(12.))
        .pb(px(12.))
        .rounded(px(10.))
        .bg(with_alpha(t.yellow, 0x0f))
        .border_1()
        .border_color(with_alpha(t.yellow, 0x73))
        .child(header)
        .child(div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.text_secondary).child(ask.says.clone()))
        .children(command)
        .children(risk)
        .child(answers(session, approval, &ask, board, &t));
    Some(crate::motion::pop_in(SharedString::from(format!("request-in-{id}")), card, 5., cx))
}

/// Deny on the left; Allow for <program> and Allow once on the right.
fn answers(session: &Entity<AgentSession>, approval: &Approval, ask: &Ask, board: bool, t: &Tokens) -> Div {
    let id = format!("{}-{}{}", session.entity_id(), approval.id, if board { "-board" } else { "" });
    let deny = {
        let (session, approval) = (session.clone(), approval.clone());
        div()
            .id(SharedString::from(format!("deny-{id}")))
            .control(accesskit::Role::Button, "Deny", t)
            .flex_none()
            .py(px(4.))
            .px(px(12.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.veil(0x26))
            .text_size(px(12.))
            .line_height(px(15.))
            .text_color(t.text)
            .cursor_pointer()
            .hover(|this| this.bg(t.veil(0x0d)))
            .child("Deny")
            .on_click(move |event, _, cx| {
                cx.stop_propagation();
                if event.click_count() == 1 {
                    super::deny(&session, &approval, None, cx);
                }
            })
    };
    let allow_for = ask.allow_for.clone().map(|label| {
        let (session, approval) = (session.clone(), approval.clone());
        div()
            .id(SharedString::from(format!("allow-for-{id}")))
            .control(accesskit::Role::Button, label.clone(), t)
            .flex_none()
            .py(px(4.))
            .text_size(px(12.))
            .line_height(px(15.))
            .text_color(t.text_secondary)
            .cursor_pointer()
            .hover(|this| this.text_color(t.text))
            .child(label)
            .on_click(move |event, _, cx| {
                cx.stop_propagation();
                if event.click_count() == 1 {
                    super::allow_for_task(&session, &approval, cx);
                }
            })
    });
    let go = ask.go;
    let allow = {
        let (session, approval) = (session.clone(), approval.clone());
        div()
            .id(SharedString::from(format!("allow-{id}")))
            .control(accesskit::Role::Button, go.label(), t)
            .flex_none()
            .py(px(4.))
            .px(px(12.))
            .rounded(px(6.))
            .bg(t.primary)
            .text_size(px(12.))
            .line_height(px(15.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.on_primary)
            .cursor_pointer()
            .hover(|this| this.opacity(0.88))
            .child(go.label())
            .on_click(move |event, _, cx| {
                cx.stop_propagation();
                if event.click_count() != 1 {
                    return;
                }
                if let Go::Project(id) = go {
                    let root = session.read(cx).cwd().to_path_buf();
                    crate::settings::store::set(id, &crate::settings::store::Scope::Project(root), Some(serde_json::json!("allow")), cx);
                }
                super::allow(&session, &approval, cx);
            })
    };
    h_flex().w_full().gap(px(8.)).pt(px(2.)).child(deny).child(div().flex_1()).children(allow_for).child(allow)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    #[test]
    fn a_debugger_request_names_the_program_its_target_runs_and_where() {
        let targets = [DebugTarget {
            name: "WSL · gdbserver".into(),
            program: "wsl".into(),
            arguments: crate::ai::binary::split_arguments("gdbserver - tar -tf sample.tar"),
        }];
        let args = json!({ "path": "bin/tar", "profile": "WSL-gdbserver" });
        let asked = ask(Category::BinaryDebug, "debug_open", &args, &targets).unwrap();
        assert_eq!(asked.wants, "wants to run a program");
        assert_eq!(asked.says, "Start tar under the debugger.");
        assert_eq!(asked.command.as_deref(), Some("wsl gdbserver - tar -tf sample.tar"), "the target the engine knows by its profile");
        assert_eq!(asked.risk.as_deref(), Some("This runs tar for real, as you, inside WSL. It can read and change your files there."));
        assert_eq!((asked.allow_for.as_deref(), asked.go.label()), (Some("Allow for tar"), "Allow once"));
        let unknown = ask(Category::BinaryDebug, "debug_open", &args, &[]).unwrap();
        assert_eq!(unknown.command, None, "no target of that name, no command");
        let said = unknown;
        assert!(said.risk.unwrap().contains("on this computer"));
    }

    #[test]
    fn each_binary_category_asks_in_plain_words() {
        let emulate =
            ask(Category::BinaryEmulate, "emulate_function", &json!({ "name": "sub_140023ae0", "args": [1, 2, 3] }), &[]).unwrap();
        assert_eq!(
            (emulate.wants, emulate.says.as_str()),
            ("wants to use the emulator", "Run sub_140023ae0 on 3 inputs. It runs inside Dove, not on your computer.")
        );
        assert_eq!((emulate.allow_for.clone(), emulate.go.label()), (None, "Allow"), "state 20: Deny and Allow");
        let libraries = ask(Category::BinaryLibraries, "apply_signatures", &json!({}), &[]).unwrap();
        assert_eq!(libraries.wants, "wants to read library files");
        assert_eq!(libraries.go, Go::Project(crate::ai::ids::BINARY_LIBRARIES), "Allow for this project writes the project's setting");
        let save = ask(Category::BinaryWrite, "patch_write", &json!({ "set": "utf8", "out": "notepad.patched.exe" }), &[]).unwrap();
        assert_eq!(
            (save.wants, save.says.as_str()),
            ("wants to save a file", "notepad.patched.exe. It's a new file; nothing is replaced.")
        );
        assert_eq!(ask(Category::McpRead, "decompile", &json!({}), &[]), None, "reading never asks with this card");
        for asked in [emulate, libraries, save] {
            assert!(!format!("{asked:?}").contains("Zword"), "the engine is never named");
        }
    }
}
