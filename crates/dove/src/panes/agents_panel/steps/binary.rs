//! What an agent does with binaries, as the chat shows it (state 19 "Every
//! binary step", E2's work log): each call of Dove's binary analysis tools
//! (`mcp__zword_<tool>`, directly, through `mcp_call` or through the
//! engine's own `invoke_tool`) is one line with a verb, what it named in
//! mono and what came of it, muted, from the reply: "Opened notepad.exe
//! 522 functions", "Found string "does not look like" 1 user", "Decompiled
//! read_header ● complete". Only a decompile carries the reply's status, so
//! a partial function never reads as a complete one. Opened, a call shows
//! why it was partial or failed, a "Show in Binary" link to the place it
//! names, and the tool's code name.
//!
//! An agent showing you a place (`binary_show`, state 21) is a card of its
//! own: "Showed you detect_encoding line 36" over the lines around it in
//! the function's C, the agent's note under the line. The card links to
//! the place; it never moves your view.
//!
//! Other MCP servers' calls are [`super::mcp`]'s.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use dove_agent::{
    mcp::{mcp_tool_name, tool_words},
    permissions::{
        Category,
        binary::{Allowed, SERVER, target},
    },
};
use dove_agents::{McpCard, ToolCall, ToolCard, ToolStatus};
use dove_binary::{
    Client, Engine,
    wire::{
        common::{BinaryRef, Status, hex, parse_address, partial_reasons, valid_binary_id},
        decompile::{Decompilation, Decompile, PseudoLine, Step as Page, TokenKind},
        text,
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{Badge, Body, End, GroupLine, Kind, Object, Step, Tone, group_end};
use crate::kit::Control as _;
use crate::panes::agents_panel::{chat::From, task_view::TaskView};
use crate::theme::{Tokens, with_alpha};

/// Why-partial reasons an opened call lists.
const REASONS: usize = 4;
/// Characters of a binary ID a step shows.
const ID_CHARS: usize = 12;
/// Characters of a name a step shows; a longer one keeps its end
/// ("…_decrypt").
const NAME_CHARS: usize = 24;
/// The step's icon when its kind has none of its own.
const ICON_SIZE: f32 = 14.;

pub(super) struct Binary;

impl Kind for Binary {
    fn id(&self) -> &'static str {
        "binary"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        zword(call).is_some() || crate::ai::binary::shows_a_place(call)
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        let running = step.end == End::Running;
        let line = match zword(call) {
            Some(zword) => describe(&zword, reply(call).as_ref(), running),
            None => show_line(&show_request(call), None, running),
        };
        step.icon = line.icon;
        step.verb = line.verb.into();
        step.object = line.subject.map_or(Object::Nothing, |subject| Object::Code(subject.into()));
        step.detail = line.detail.map(Into::into);
        step.badge = line.status.as_ref().and_then(status_badge);
        // The design's steps say what they did, not how long it took.
        if let End::Took(_) = step.end {
            step.end = End::Took(None);
        }
        step.opens = !running && zword(call).is_some();
        step
    }

    fn icon_style(&self, step: &Step, t: &Tokens) -> Option<(Hsla, f32)> {
        let (tint, size) = icon_look(step.icon);
        Some((tint.color(t), size))
    }

    fn pill(&self, badge: &Badge, t: &Tokens) -> Option<AnyElement> {
        Some(dotted_chip(badge.label.clone(), badge.tone, t))
    }

    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let zword = zword(call)?;
        let t = body.t;
        let failed = matches!(step.end, End::Failed(_));
        let reply = reply(call);
        let notes: Vec<String> = match &reply {
            Some(reply) if failed || !Status::parse(&reply["status"]).has_answer() => {
                reply["message"].as_str().or_else(|| reply["error"].as_str()).map(text::label).into_iter().collect()
            }
            Some(reply) => partial_reasons(reply).into_iter().take(REASONS).collect(),
            None if failed => failure(&call.output).into_iter().collect(),
            None => Vec::new(),
        };
        // Where the agent ran the call: an isolated task's copy, not always
        // the project.
        let folder = body.view.source(body.at.from, cx).map(|source| source.read(cx).cwd().to_path_buf());
        let show = zword.show(reply.as_ref(), folder.as_deref());
        Some(
            v_flex()
                .w_full()
                .pl(px(body.indent))
                .gap(px(5.))
                .children(notes.into_iter().map(|note| {
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(6.))
                        .child(Icon::new(IconName::CornerDownRight).size(px(15.)).text_color(t.text_muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(11.5))
                                .line_height(px(15.))
                                .text_color(if failed { t.red } else { t.text_secondary })
                                .child(SharedString::from(note)),
                        )
                }))
                .when_some(show, |this, show| this.child(show_link(body.at.id("binary-show"), show, t)))
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.))
                        .text_color(t.text_faint)
                        .child(SharedString::from(mcp_tool_name(SERVER, &zword.tool))),
                )
                .into_any_element(),
        )
    }

    fn is_card(&self, call: &ToolCall) -> bool {
        crate::ai::binary::shows_a_place(call)
    }

    /// A log of emulator runs counts runs (C2: "Worked 4s · 3 runs").
    fn noun(&self, call: &ToolCall) -> Option<(&'static str, &'static str)> {
        zword(call).filter(|zword| matches!(zword.tool.as_str(), "emulate_function" | "emulate_until")).map(|_| ("run", "runs"))
    }

    fn card(&self, call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        Some(place_card(call, body, cx))
    }

    fn group(&self, calls: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        let mut binaries: Vec<String> = Vec::new();
        for name in calls.iter().filter_map(|call| zword(call)).filter_map(|zword| zword.binary_name()) {
            if !binaries.contains(&name) {
                binaries.push(name);
            }
        }
        let note = match binaries.as_slice() {
            [] => super::count(calls.len(), "step", "steps"),
            [one] => format!("{one} · {}", super::count(calls.len(), "step", "steps")),
            _ => format!("{} binaries · {}", binaries.len(), super::count(calls.len(), "step", "steps")),
        };
        GroupLine {
            icon: IconName::Binary,
            verb: "Worked on binaries".into(),
            object: Object::Note(note.into()),
            counts: None,
            end: group_end(steps),
        }
    }
}

/// The colour an icon is drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tint {
    Muted,
    /// What changes the analysis: names and types (the agent's pink).
    Pink,
    Green,
    Yellow,
    Blue,
    Red,
}

impl Tint {
    fn color(self, t: &Tokens) -> Hsla {
        match self {
            Tint::Muted => t.text_muted,
            Tint::Pink => t.pink,
            Tint::Green => t.green,
            Tint::Yellow => t.yellow,
            Tint::Blue => t.blue,
            Tint::Red => t.red,
        }
    }
}

/// An icon's colour and size, as state 19 draws each.
fn icon_look(icon: IconName) -> (Tint, f32) {
    match icon {
        IconName::Braces => (Tint::Muted, 11.),
        IconName::Search => (Tint::Muted, 13.),
        IconName::Pencil => (Tint::Pink, 12.),
        IconName::Type => (Tint::Pink, ICON_SIZE),
        IconName::Play => (Tint::Green, ICON_SIZE),
        IconName::Bug => (Tint::Yellow, ICON_SIZE),
        IconName::CircleDot => (Tint::Red, ICON_SIZE),
        IconName::MapPin => (Tint::Blue, ICON_SIZE),
        _ => (Tint::Muted, ICON_SIZE),
    }
}

/// A step's line: its icon, verb, what it named and what came of it.
#[derive(Clone, Debug, PartialEq)]
struct Line {
    icon: IconName,
    verb: String,
    /// In mono: a file, a function, a query.
    subject: Option<String>,
    /// Muted, after it: "522 functions", "line 10".
    detail: Option<String>,
    /// The reply's status, for a decompile's chip.
    status: Option<Status>,
}

impl Line {
    fn new(icon: IconName, verb: impl Into<String>) -> Self {
        Line { icon, verb: verb.into(), subject: None, detail: None, status: None }
    }

    fn subject(mut self, subject: Option<String>) -> Self {
        self.subject = subject;
        self
    }

    fn detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }
}

/// "1 hit", "6 hits".
fn counted(n: usize, one: &str, many: &str) -> String {
    super::count(n, one, many)
}

/// How many `value` holds: a number, or an array's length.
fn amount(value: &Value) -> Option<usize> {
    value.as_u64().map(|n| n as usize).or_else(|| value.as_array().map(Vec::len))
}

/// A name as a step shows it: escaped, a long one cut to its end.
fn short_name(name: &str) -> String {
    let name = text::label(name);
    let count = name.chars().count();
    if count <= NAME_CHARS {
        return name;
    }
    let tail: String = name.chars().skip(count - (NAME_CHARS - 1)).collect();
    format!("…{tail}")
}

/// The file name of a path, or an ID's start.
fn binary_label(binary: &str) -> String {
    if valid_binary_id(binary) {
        binary.chars().take(ID_CHARS).collect()
    } else {
        text::label(Path::new(binary).file_name().map_or(binary.into(), |name| name.to_string_lossy()).as_ref())
    }
}

/// A traced value as a step names it: `arg:2` "argument 2", `reg:rcx`
/// "rcx", `return` "the return value".
fn value_label(what: &str) -> String {
    let (kind, rest) = what.split_once(':').unwrap_or((what, ""));
    match (kind, rest) {
        ("arg", n) => format!("argument {n}"),
        ("param", n) => format!("parameter {n}"),
        ("reg", register) => text::label(register),
        ("return", _) => "the return value".to_owned(),
        ("result", _) => "the result".to_owned(),
        ("target", _) => "the call target".to_owned(),
        ("store", _) => "the stored value".to_owned(),
        ("store-address", _) => "the store address".to_owned(),
        _ => text::label(what),
    }
}

/// The first type a C declaration defines and how many values or fields
/// it has: ("ENCODING", "5 values").
fn defined_type(c: &str) -> Option<(String, Option<String>)> {
    let words: Vec<&str> = c.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')).filter(|word| !word.is_empty()).collect();
    let at = words.iter().position(|word| matches!(*word, "enum" | "struct" | "union" | "typedef"))?;
    let kind = words[at];
    let name = match kind {
        // `typedef enum { … } NAME;`: the name ends it.
        "typedef" => {
            c.trim().trim_end_matches(';').split(|ch: char| !(ch.is_alphanumeric() || ch == '_')).rfind(|word| !word.is_empty())?
        }
        _ => words.get(at + 1)?,
    };
    let body = c.split_once('{').and_then(|(_, rest)| rest.split_once('}')).map(|(body, _)| body);
    let members = body.map(|body| {
        let separator = if c.contains("enum") { ',' } else { ';' };
        body.split(separator).filter(|member| !member.trim().is_empty()).count()
    });
    let detail = members.map(|n| if c.contains("enum") { counted(n, "value", "values") } else { counted(n, "field", "fields") });
    Some((name.to_owned(), detail))
}

/// The line of a Zword call, from what it named and its reply.
fn describe(zword: &Zword, reply: Option<&Value>, running: bool) -> Line {
    let pick = |doing: &str, done: &str| if running { doing.to_owned() } else { done.to_owned() };
    let empty = Value::Null;
    let reply = reply.unwrap_or(&empty);
    let args = &zword.args;
    let arg = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
    let binary = zword.binary_name();
    let place = zword.subject.clone().map(|subject| match subject {
        Subject::Place(place) => short_name(&place),
        Subject::Query(query) => query,
    });
    // A place given by address reads as the function the reply names.
    let place = match zword.subject {
        Some(Subject::Place(_)) if zword.function.is_none() => replied_name(reply).map(|name| short_name(&name)).or(place),
        _ => place,
    };
    let tool = zword.tool.as_str();
    match tool {
        // D2: "Listed Restore.ipsw 27 parts": a container's members.
        "inspect_artifact" if listed_parts(reply).is_some() => {
            let parts = listed_parts(reply).map(|n| counted(n, "part", "parts"));
            Line::new(IconName::PackageOpen, pick("Listing", "Listed")).subject(binary).detail(parts)
        }
        // D2: the kernelcache unpacked, then its tables read.
        "kernelcache" => {
            let what = match arg("view").unwrap_or("summary") {
                "syscalls" => Some("the system call table"),
                "mach_traps" => Some("the Mach trap table"),
                "mig" => Some("the MIG subsystems"),
                "kexts" => Some("the kexts"),
                _ => None,
            };
            match what {
                Some(what) => Line::new(IconName::ListTree, pick("Reading", "Read")).detail(Some(what.into())),
                None => {
                    let facts = dove_binary::wire::kernel::Summary::parse(reply).ok().map(|summary| summary.facts);
                    let codec = facts.as_ref().and_then(|facts| facts.codec.clone()).map(|codec| codec.to_ascii_uppercase());
                    let size = facts.and_then(|facts| facts.unpacked_size).map(megabytes);
                    let detail = [codec, size].into_iter().flatten().collect::<Vec<_>>().join(", ");
                    Line::new(IconName::Cpu, pick("Unpacking", "Unpacked"))
                        .subject(Some("kernelcache".into()))
                        .detail((!detail.is_empty()).then_some(detail))
                }
            }
        }
        // A2: "Read the import table · 412". The engine pages the table (at
        // most 64 rows) without a total: counted only when one page holds
        // the whole table.
        "read_pe_imports" | "read_pe_exports" => {
            let table = if tool == "read_pe_imports" { "the import table" } else { "the export table" };
            let whole = reply["offset"].as_u64().unwrap_or(0) == 0 && reply["next_offset"].is_null();
            let total = reply["records"].as_array().map(Vec::len).filter(|_| whole);
            let detail = match total {
                Some(total) => format!("{table} · {total}"),
                None => table.to_owned(),
            };
            Line::new(IconName::ListTree, pick("Reading", "Read")).detail(Some(detail))
        }
        // D1: "Found method onReceive in classes.dex".
        "find_dex_methods" => {
            let found = dove_binary::wire::dex::parse_found(reply).unwrap_or_default();
            let member = found.first().and_then(|found| found.member.as_ref()).map(|(_, name)| format!("in {name}"));
            let detail = match found.len() {
                0 | 1 => member,
                many => Some(format!("{many} found")),
            };
            Line::new(IconName::Search, pick("Finding method", "Found method")).subject(arg("name").map(short_name)).detail(detail)
        }
        // D1: "Linked NativeBridge.decrypt to libnotes.so": a Java native
        // method and the library export its JNI name says it is.
        "android_jni_binding" => {
            let method = &reply["evidence"]["declaration"]["method"]["method"];
            let class = method["class_descriptor"]["value"].as_str().map(|descriptor| {
                let name = descriptor.trim_start_matches('L').trim_end_matches(';');
                name.rsplit(['/', '$']).next().unwrap_or(name).to_owned()
            });
            let linked = method["name"]["value"].as_str().map(|name| match &class {
                Some(class) => short_name(&format!("{class}.{name}")),
                None => short_name(name),
            });
            let library = reply["elf_member"]["name"].as_str().map(|name| format!("to {}", binary_label(name)));
            Line::new(IconName::ArrowLeftRight, pick("Linking", "Linked")).subject(linked.or(place)).detail(library)
        }
        "import_artifact" | "prepare_binary" | "inspect_artifact" => {
            let observed = &reply["observed"];
            let facts = observed["kind"].as_str().zip(observed["architecture"].as_str()).map(|(kind, architecture)| {
                format!("{} {}", crate::binary::session::format_label(kind), crate::binary::session::architecture_label(architecture))
            });
            let functions = amount(&reply["function_index"]["functions"]).map(|n| counted(n, "function", "functions"));
            Line::new(IconName::Binary, pick("Opening", "Opened")).subject(binary).detail(functions.or(facts))
        }
        _ if tool.starts_with("decompile") || tool == "read_decompilation" => {
            let named = zword.function.is_none().then(|| replied_name(reply)).flatten().map(|name| short_name(&name));
            Line {
                status: (!running).then(|| Status::parse(&reply["status"])),
                ..Line::new(IconName::Braces, pick("Decompiling", "Decompiled")).subject(named.or(place))
            }
        }
        "search_strings" => {
            let quoted = arg("query").map(|text| format!("\"{}\"", text::label(text)));
            let matches = amount(&reply["total"]).or_else(|| amount(&reply["strings"]));
            let detail = match matches {
                Some(0) => Some("no match".to_owned()),
                matches => matches.map(|n| counted(n, "match", "matches")),
            };
            Line::new(IconName::Quote, pick("Searching strings", "Searched strings")).subject(quoted).detail(detail)
        }
        "find_string" | "find_string_references" => {
            let strings = reply["strings"].as_array().map(Vec::as_slice).unwrap_or_default();
            let mut users: Vec<&Value> = Vec::new();
            for function in strings.iter().flat_map(|string| string["functions"].as_array().map(Vec::as_slice).unwrap_or_default()) {
                if !users.contains(&&function["address"]) {
                    users.push(&function["address"]);
                }
            }
            let quoted = arg("text").or_else(|| arg("query")).map(|text| format!("\"{}\"", text::label(text)));
            let line = match (running, strings.is_empty() && reply.is_object()) {
                (true, _) => Line::new(IconName::Quote, "Searching strings"),
                (false, true) => Line::new(IconName::Quote, "Searched strings").detail(Some("no match".into())),
                (false, false) => {
                    Line::new(IconName::Quote, "Found string").detail(reply.is_object().then(|| counted(users.len(), "user", "users")))
                }
            };
            line.subject(quoted)
        }
        "find_function" | "find_functions" => {
            let matches = amount(&reply["matches"]).filter(|n| *n > 1).map(|n| counted(n, "match", "matches"));
            Line::new(IconName::Search, pick("Finding", "Found")).subject(place).detail(matches)
        }
        "callers" | "xrefs" | "callees" => {
            let (key, one, many) = match tool {
                "callers" => ("callers", "caller", "callers"),
                "callees" => ("callees", "call", "calls"),
                _ => ("references", "reference", "references"),
            };
            Line::new(IconName::Search, pick("Finding", "Found")).subject(place).detail(amount(&reply[key]).map(|n| counted(n, one, many)))
        }
        "caller_args" => {
            let sites = amount(&reply["total"]).or_else(|| amount(&reply["call_sites"])).map(|n| counted(n, "site", "sites"));
            Line::new(IconName::Import, pick("Checking values passed by callers", "Checked values passed by callers")).detail(sites)
        }
        "value_origin" | "value_uses" => {
            let verb = if tool == "value_origin" { pick("Tracing", "Traced") } else { pick("Following", "Followed") };
            let within = replied_name(reply).or_else(|| reply["function"]["address"].as_str().map(str::to_owned));
            Line::new(IconName::CornerUpLeft, verb)
                .subject(arg("what").map(value_label))
                .detail(within.map(|function| format!("in {}", short_name(&function))))
        }
        "search_constants" | "search_bytes" | "search_instructions" => {
            let (icon, what) = match tool {
                "search_constants" => (IconName::Hash, "constants"),
                "search_bytes" => (IconName::Search, "bytes"),
                _ => (IconName::Search, "instructions"),
            };
            // A page cut short (its time budget, the sweep still running)
            // has a lower bound, not a count: "0 hits" would be wrong.
            let hits = match amount(&reply["total"]) {
                Some(total) => Some(counted(total, "hit", "hits")),
                None => match amount(&reply["total_at_least"]) {
                    Some(0) => Some("none found yet".to_owned()),
                    Some(least) => Some(format!("at least {}", counted(least, "hit", "hits"))),
                    None => amount(&reply["hits"]).map(|n| counted(n, "hit", "hits")),
                },
            };
            Line::new(icon, format!("{} {what}", pick("Searching", "Searched"))).subject(place).detail(hits)
        }
        "list_classes" => {
            let classes = amount(&reply["classes_with_rtti"]).or_else(|| amount(&reply["total"]));
            Line::new(IconName::Box, pick("Listing classes", "Listed classes"))
                .detail(classes.map(|n| format!("{n} from type information")))
        }
        "read_class" => {
            Line::new(IconName::Box, pick("Reading class", "Read class")).subject(arg("class").or_else(|| arg("name")).map(text::label))
        }
        "list_functions" => {
            let total = amount(&reply["total"]).or_else(|| amount(&reply["functions"])).map(|n| counted(n, "function", "functions"));
            Line::new(IconName::List, pick("Listing functions", "Listed functions")).subject(binary).detail(total)
        }
        "annotate" => {
            let edits = args["edits"].as_array().map(Vec::as_slice).unwrap_or_default();
            let names = edits.iter().filter(|edit| edit["kind"].as_str().is_some_and(|kind| kind.ends_with("_name"))).count();
            let comments = edits.iter().filter(|edit| edit["kind"].as_str().is_some_and(|kind| kind.ends_with("_comment"))).count();
            match (names, comments) {
                (n, 0) if n > 0 => Line::new(IconName::Pencil, pick("Renaming", "Renamed")).detail(Some(counted(n, "name", "names"))),
                (0, n) if n > 0 => {
                    Line::new(IconName::Pencil, pick("Commenting", "Commented")).detail(Some(counted(n, "comment", "comments")))
                }
                _ => Line::new(IconName::Pencil, pick("Annotating", "Annotated")).detail(Some(counted(edits.len(), "change", "changes"))),
            }
        }
        "define_function" => {
            let functions = amount(&args["functions"]).map(|n| counted(n, "function", "functions"));
            Line::new(IconName::Pencil, pick("Defining", "Defined")).detail(functions)
        }
        "define_types" | "apply_type" | "remove_types" => {
            let (name, detail) =
                arg("c").and_then(defined_type).map_or((arg("name").map(text::label), None), |(name, detail)| (Some(name), detail));
            let verb = match tool {
                "remove_types" => pick("Removing", "Removed"),
                "apply_type" => pick("Typing", "Typed"),
                _ => pick("Defining", "Defined"),
            };
            Line::new(IconName::Type, verb).subject(name.or(place)).detail(detail)
        }
        // C5: "Built signatures from 214 .lib files" when the sets were made
        // from the libraries on this computer, else what it named.
        "apply_signatures" => match reply["generated"].as_array().filter(|built| !built.is_empty()) {
            Some(built) => {
                let mut sources: Vec<&str> = built.iter().filter_map(|row| row["source"].as_str()).collect();
                sources.sort_unstable();
                sources.dedup();
                let lib = !sources.is_empty() && sources.iter().all(|source| source.to_ascii_lowercase().ends_with(".lib"));
                let (one, many) = if lib { (".lib file", ".lib files") } else { ("library", "libraries") };
                Line::new(IconName::Library, pick("Building signatures", "Built signatures"))
                    .detail(Some(format!("from {}", counted(sources.len().max(built.len()), one, many))))
            }
            None => {
                let named = amount(&reply["shown_total"]).or_else(|| amount(&reply["counts"]["shown"]));
                Line::new(IconName::Library, pick("Naming", "Named"))
                    .detail(named.map(|n| counted(n, "library function", "library functions")))
            }
        },
        // C5: "Matched 46 functions".
        "signature_matches" => {
            let matched = amount(&reply["total"]);
            Line::new(IconName::FingerprintPattern, pick("Matching", "Matched"))
                .detail(matched.map(|n| counted(n, "function", "functions")))
        }
        "load_debug_info" => Line::new(IconName::FileCode, pick("Loading symbols", "Loaded symbols")).subject(binary),
        "diff_binaries" => {
            let side = |keys: &[&str]| keys.iter().find_map(|key| arg(key)).map(binary_label);
            let pair = side(&["old", "a", "base", "path_a", "left"]).zip(side(&["new", "b", "other", "path_b", "right"]));
            let changed = amount(&reply["changed"]).or_else(|| amount(&reply["summary"]["changed"])).map(|n| format!("{n} changed"));
            Line::new(IconName::ArrowLeftRight, pick("Comparing", "Compared"))
                .subject(pair.map(|(a, b)| format!("{a} ↔ {b}")))
                .detail(changed)
        }
        "emulate_function" | "emulate_until" => {
            let returned = &reply["return"];
            let value = returned["signed"]
                .as_i64()
                .map(|n| n.to_string())
                .or_else(|| ["rax", "x0"].iter().find_map(|key| returned[*key].as_str().and_then(parse_hex)).map(|n| n.to_string()));
            let detail = value.filter(|_| reply["stop"]["reason"] == "returned").map(|value| format!("returned {value}"));
            // What it ran on (C2: "hello é", ff fe 68 00), else the function.
            let input = args["args"].as_array().and_then(|values| values.iter().find_map(emulated_input));
            Line::new(IconName::Play, pick("Emulating", "Emulated")).subject(input.or(place)).detail(detail)
        }
        "debug_open" => Line::new(IconName::Bug, pick("Starting", "Started")).subject(binary).detail(Some("under the debugger".into())),
        "debug_close" => Line::new(IconName::Bug, pick("Stopping", "Stopped")).subject(binary),
        "debug_run" => {
            let mapping = &reply["mapping"];
            // A function without a name reads as the C names it.
            let function = mapping["function"]["name"]
                .as_str()
                .or_else(|| mapping["function"].as_str())
                .map(short_name)
                .or_else(|| dove_binary::wire::parse_address(&mapping["function"]["address"]).map(|entry| format!("sub_{entry:x}")));
            // The engine counts lines from 0; the C view from 1 ("line 7").
            let line = mapping["line"]["index"].as_u64().map(|index| format!("line {}", index + 1));
            match function {
                Some(function) if !running => Line::new(IconName::CircleDot, "Stopped at").subject(Some(function)).detail(line),
                _ => Line::new(IconName::Bug, pick("Running", "Ran")).subject(binary),
            }
        }
        "debug_breakpoint" => {
            let at = arg("function").map(short_name).or_else(|| arg("static_address").or_else(|| arg("address")).map(text::label));
            Line::new(IconName::CircleDot, pick("Setting a breakpoint", "Set a breakpoint")).subject(at)
        }
        "debug_read" | "debug_write" => {
            let what = arg("what").unwrap_or("memory");
            let (doing, done) = if tool == "debug_write" { ("Writing", "Wrote") } else { ("Reading", "Read") };
            let at = arg("function").map(short_name).or_else(|| arg("static_address").or_else(|| arg("address")).map(text::label));
            let bytes = args["length"].as_u64().map(|n| counted(n as usize, "byte", "bytes"));
            Line::new(IconName::MemoryStick, format!("{} {what}", pick(doing, done))).subject(at).detail(bytes)
        }
        "patch" => {
            let changes = amount(&args["ops"]).map(|n| counted(n, "change", "changes"));
            Line::new(IconName::Pencil, pick("Drafting patch", "Drafted patch")).subject(arg("set").map(text::label)).detail(changes)
        }
        // C4: the C and the assembly before and after the patch.
        "patch_preview" => Line::new(IconName::Diff, pick("Previewing", "Previewed")).detail(Some("C and assembly".into())),
        // C4: "Read 0x14000ca34", the instruction (or how many) beside it.
        "instructions_at" => {
            let rows = dove_binary::wire::instructions::InstructionPage::parse(reply).instructions;
            let detail = match rows.as_slice() {
                [] => None,
                [one] => Some(one.text.clone()),
                many => Some(counted(many.len(), "instruction", "instructions")),
            };
            let at = arg("address").map(text::label).or(place);
            Line::new(IconName::Cpu, pick("Reading", "Read")).subject(at).detail(detail)
        }
        "patch_write" => {
            Line::new(IconName::Save, pick("Saving", "Saved")).subject(arg("out").map(text::label)).detail(Some("a patched copy".into()))
        }
        "export_annotations" | "interop_export" => Line::new(IconName::Save, pick("Exporting", "Exported")).subject(binary),
        _ => Line::new(IconName::Binary, pick("Using", "Used"))
            .subject(Some(tool_words(tool)))
            .detail(binary.map(|name| format!("in {name}"))),
    }
}

/// How many members a container's listing holds (`inspect_artifact` of an
/// APK, an IPSW, a disc).
fn listed_parts(reply: &Value) -> Option<usize> {
    let observed = &reply["observed"];
    ["archive", "disc", "iso9660", "xdvdfs", "pkg", "members"]
        .iter()
        .map(|key| &observed[*key])
        .find(|list| list["entries"].is_array() || list["members"].is_array())
        .and_then(|list| amount(&list["total_entries"]).or_else(|| amount(&list["total"])).or_else(|| amount(&list["entries"])))
}

/// `62 MB`, as the designs write sizes in steps.
fn megabytes(bytes: u64) -> String {
    const MB: f64 = 1024. * 1024.;
    match bytes as f64 / MB {
        mb if mb >= 10. => format!("{mb:.0} MB"),
        mb if mb >= 1. => format!("{mb:.1} MB"),
        _ => format!("{} KB", bytes.div_ceil(1024)),
    }
}

/// An emulator argument that is bytes or text, as a step shows it: text
/// in quotes (bytes that read as UTF-8 too), other bytes in hex.
fn emulated_input(value: &Value) -> Option<String> {
    const SHOWN: usize = 8;
    let value = value.as_str()?;
    if let Some(text) = value.strip_prefix("str:").or_else(|| value.strip_prefix("wstr:")) {
        return Some(format!("\"{}\"", text::label(text)));
    }
    let digits = value.strip_prefix("hex:")?;
    let bytes: Vec<u8> = (0..digits.len() / 2).map_while(|at| u8::from_str_radix(digits.get(at * 2..at * 2 + 2)?, 16).ok()).collect();
    match std::str::from_utf8(&bytes) {
        Ok(text) if !text.is_empty() && !text.chars().any(char::is_control) => Some(format!("\"{}\"", text::label(text))),
        _ => {
            let shown: Vec<String> = bytes.iter().take(SHOWN).map(|byte| format!("{byte:02x}")).collect();
            Some(format!("{}{}", shown.join(" "), if bytes.len() > SHOWN { " …" } else { "" }))
        }
    }
}

/// `0x1f` as a number.
fn parse_hex(value: &str) -> Option<u64> {
    u64::from_str_radix(value.trim_start_matches("0x"), 16).ok()
}

/// The function a reply names: the engine's (annotated) name for it, else
/// the one its pseudocode's signature gives ("uint64_t sub_140005384(…)
/// {" in a brief reply).
fn replied_name(reply: &Value) -> Option<String> {
    let named =
        [&reply["annotations"]["function"]["name"], &reply["function"]["name"], &reply["subject"]["function"]["name"], &reply["name"]]
            .into_iter()
            .find_map(|name| name.as_str().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned));
    named.or_else(|| {
        let signature = reply["pseudocode"].as_str()?.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with("//"))?;
        let head = signature.split_once('(')?.0;
        let name = head.rsplit(|c: char| c.is_whitespace() || c == '*').next()?;
        (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '$' | '@' | '?' | '.')))
            .then(|| name.to_owned())
    })
}

/// The pill of a reply's status.
fn status_badge(status: &Status) -> Option<Badge> {
    let tone = match status {
        Status::Complete => Tone::Good,
        Status::Partial | Status::Busy => Tone::Needs,
        Status::Failed => Tone::Bad,
        Status::NotFound | Status::Unsupported | Status::Preparing | Status::Other(_) => Tone::Quiet,
        Status::Missing => return None,
    };
    Some(Badge::pill(status.label().to_owned(), tone))
}

/// State 19's chip: a dot and the word, on the tone's tint.
fn dotted_chip(label: SharedString, tone: Tone, t: &Tokens) -> AnyElement {
    let color = match tone {
        Tone::Good => t.green,
        Tone::Bad => t.red,
        Tone::Needs => t.yellow,
        Tone::Quiet => t.text_muted,
    };
    h_flex()
        .flex_none()
        .gap(px(5.))
        .pl(px(6.))
        .pr(px(7.))
        .py(px(1.))
        .rounded(px(8.))
        .bg(with_alpha(color, 0x24))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
        .child(
            div()
                .text_size(px(11.))
                .line_height(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .whitespace_nowrap()
                .child(label),
        )
        .into_any_element()
}

/// "Show in Binary": the place, in the Binary view.
fn show_link(id: SharedString, show: crate::binary::ShowInBinary, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .control(accesskit::Role::Link, "Show in Binary", t)
        .flex_none()
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(t.blue)
        .cursor_pointer()
        .hover(|this| this.underline())
        .child("Show in Binary")
        .on_click(move |_, window, cx| window.dispatch_action(Box::new(show.clone()), cx))
}

/// What a Zword call names.
#[derive(Clone, Debug, PartialEq)]
enum Subject {
    /// A function's name or an address, in the binary.
    Place(String),
    /// What it searched for.
    Query(String),
}

/// A call of Zword's tool `tool` (a gateway call as the tool it runs) and
/// what its arguments name.
#[derive(Debug, PartialEq)]
struct Zword {
    tool: String,
    /// The tool's arguments.
    args: Value,
    /// A path or a binary ID.
    binary: Option<String>,
    subject: Option<Subject>,
    /// The function's name as the call sent it (not escaped for display).
    function: Option<String>,
    address: Option<u64>,
}

impl Zword {
    /// The binary as a step shows it: a path's file name, an ID's start.
    fn binary_name(&self) -> Option<String> {
        self.binary.as_deref().map(binary_label)
    }

    /// The place to show in the Binary view: the binary the call named (a
    /// relative path against `folder`, where the agent ran it), or the one
    /// its reply did, and its function (as the call spelled it) or address.
    fn show(&self, reply: Option<&Value>, folder: Option<&Path>) -> Option<crate::binary::ShowInBinary> {
        let binary = match self.binary.as_deref() {
            Some(binary) => in_folder(binary, folder),
            None => reply?["binary_id"].as_str()?.to_owned(),
        };
        Some(crate::binary::ShowInBinary { binary, function: self.function.clone(), address: self.address })
    }
}

/// `binary` as the Binary view takes it: an ID as it is, a relative path
/// against `folder` (where the agent ran).
fn in_folder(binary: &str, folder: Option<&Path>) -> String {
    match folder {
        Some(folder) if !valid_binary_id(binary) && Path::new(binary).is_relative() => folder.join(binary).to_string_lossy().into_owned(),
        _ => binary.to_owned(),
    }
}

/// Tools whose `name` is a function's.
const FUNCTION_NAMED: &[&str] = &[
    "decompile",
    "find_function",
    "callers",
    "callees",
    "caller_args",
    "xrefs",
    "emulate_function",
    "emulate_until",
    "analyze_function",
    "decompile_function",
    "define_function",
];

/// The Zword call `call` is, when it is one: by its card (direct or through
/// `mcp_call`), else by its title.
fn zword(call: &ToolCall) -> Option<Zword> {
    let (mcp_name, card_args) = match &call.card {
        Some(ToolCard::Mcp(McpCard::Call { server, mcp_name, arguments, .. })) => {
            if server != SERVER {
                return None;
            }
            let args = arguments.iter().map(|argument| (argument.name.clone(), card_value(&argument.value))).collect();
            (mcp_name.clone(), Value::Object(args))
        }
        Some(_) => return None,
        None => {
            let head = call.title.split(": ").next().unwrap_or_default().trim();
            let prefix = mcp_tool_name(SERVER, "x");
            let own = head.strip_prefix(prefix.strip_suffix('x').unwrap_or(&prefix))?;
            (own.to_owned(), Value::Null)
        }
    };
    let args = call.input.clone().filter(Value::is_object).unwrap_or(card_args);
    let (tool, args) = target(&mcp_name, &args);
    let raw = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
    let arg = |key: &str| raw(key).map(text::label);
    let binary =
        args.get("binary_id").or_else(|| args.get("path")).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
    let address = args.get("address").and_then(parse_address);
    let function = if FUNCTION_NAMED.contains(&tool.as_str()) { raw("name").map(str::to_owned) } else { None };
    let query = match tool.as_str() {
        "find_string" | "find_string_references" => arg("text"),
        "search_strings" => arg("query"),
        "search_bytes" | "search_instructions" => arg("pattern"),
        "search_constants" => arg("value").or_else(|| arg("name")),
        "discover_tools" => arg("query").or_else(|| arg("name")),
        _ => None,
    };
    let subject = query
        .map(Subject::Query)
        .or_else(|| function.as_deref().map(|function| Subject::Place(text::label(function))))
        .or_else(|| address.map(|address| Subject::Place(hex(address))));
    Some(Zword { binary: binary.map(str::to_owned), tool, args, subject, function, address })
}

/// A card's argument (text, JSON as text) as JSON again.
fn card_value(value: &str) -> Value {
    match serde_json::from_str::<Value>(value) {
        Ok(parsed) if parsed.is_object() || parsed.is_array() || parsed.is_number() => parsed,
        _ => Value::String(value.to_owned()),
    }
}

/// The reply document in a call's output: the JSON as Zword sent it, or
/// inside the fence dove puts around structured content.
fn reply(call: &ToolCall) -> Option<Value> {
    let output = call.output.trim();
    let body = match output.strip_prefix("```") {
        Some(fenced) => {
            let inner = fenced.split_once('\n').map_or("", |(_, rest)| rest);
            inner.split_once("\n```").map_or(inner, |(json, _)| json)
        }
        None => output,
    };
    serde_json::from_str::<Value>(body.trim()).ok().filter(Value::is_object)
}

/// Why a call failed, from dove's failure text ("MCP tool `x` on `zword`
/// failed:" and Zword's words).
fn failure(output: &str) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find(|line| !(line.starts_with("MCP tool `") && line.ends_with("failed:")))
        .map(|line| line.strip_prefix("MCP tool `").and_then(|rest| rest.split_once("`: ")).map_or(line, |(_, why)| why))
        .map(text::label)
}

/// What a `binary_show` call asked to show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct ShowRequest {
    binary: String,
    function: Option<String>,
    address: Option<u64>,
    note: Option<String>,
}

fn show_request(call: &ToolCall) -> ShowRequest {
    let args = call.input.as_ref().unwrap_or(&Value::Null);
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
    ShowRequest {
        binary: text("binary").unwrap_or_default(),
        function: text("function"),
        address: args.get("address").and_then(parse_address),
        note: text("note"),
    }
}

/// "Showed you detect_encoding line 36": the function the excerpt found
/// (else the one asked for, else the address) and its line.
fn show_line(request: &ShowRequest, excerpt: Option<&Excerpt>, running: bool) -> Line {
    let name = excerpt
        .and_then(|excerpt| excerpt.function.clone())
        .or_else(|| request.function.clone())
        .map(|name| short_name(&name))
        .or_else(|| request.address.map(hex))
        .or_else(|| (!request.binary.is_empty()).then(|| binary_label(&request.binary)));
    let line = excerpt.map(|excerpt| format!("line {}", excerpt.line + 1));
    Line::new(IconName::MapPin, if running { "Showing you" } else { "Showed you" }).subject(name).detail(line)
}

/// The lines around a place in its function's C.
#[derive(Clone, Debug, PartialEq)]
struct Excerpt {
    function: Option<String>,
    /// The place's line, 0-based in the function's C.
    line: usize,
    /// From the line before it to the line after it, with their indices.
    lines: Vec<(usize, PseudoLine)>,
}

/// The lines of `decompiled` around line `line`: the one before, it, and
/// the one after.
fn around(decompiled: &Decompilation, line: usize) -> Excerpt {
    let first = line.saturating_sub(1);
    let lines = decompiled.lines.iter().enumerate().skip(first).take(line - first + 2).map(|(ix, line)| (ix, line.clone())).collect();
    Excerpt { function: decompiled.annotated_name.clone().or_else(|| decompiled.name.clone()), line, lines }
}

/// The line a place is on: the first citing its address, else (a function
/// shown whole) the one citing its start, else its first statement after
/// the signature.
fn place_line(decompiled: &Decompilation, address: Option<u64>) -> usize {
    // The engine's `// assumes: …` head cites the start too: the code is
    // what is shown.
    let code = |address: u64| decompiled.lines.iter().position(|line| !line.shown().trim_start().starts_with("//") && line.cites(address));
    address
        .and_then(|address| {
            decompiled
                .line_citing(address)
                .filter(|at| !decompiled.lines[*at].shown().trim_start().starts_with("//"))
                .or_else(|| code(address))
        })
        .or_else(|| decompiled.address.and_then(code))
        .unwrap_or(0)
        .min(decompiled.lines.len().saturating_sub(1))
}

/// A card's excerpt as it loads.
#[derive(Clone)]
enum Loaded {
    Loading,
    Ready(Excerpt),
    Failed(String),
}

/// The excerpts of the places agents showed, by what they asked and where.
#[derive(Default)]
struct Excerpts(HashMap<(ShowRequest, PathBuf), Loaded>);

impl Global for Excerpts {}

/// The excerpt of `request` (run in `folder`), loading it the first time.
fn excerpt(request: &ShowRequest, folder: &Path, cx: &mut App) -> Loaded {
    let key = (request.clone(), folder.to_path_buf());
    if let Some(loaded) = cx.default_global::<Excerpts>().0.get(&key) {
        return loaded.clone();
    }
    cx.default_global::<Excerpts>().0.insert(key.clone(), Loaded::Loading);
    let (request, folder) = (request.clone(), folder.to_path_buf());
    let task = cx.background_executor().spawn(async move { load(&request, &folder).await });
    cx.spawn(async move |cx| {
        let loaded = match task.await {
            Ok(excerpt) => Loaded::Ready(excerpt),
            Err(message) => Loaded::Failed(message),
        };
        cx.update(|cx| {
            cx.default_global::<Excerpts>().0.insert(key, loaded);
            cx.refresh_windows();
        });
    })
    .detach();
    Loaded::Loading
}

/// The C around the place `request` names, read from the engine: the
/// binary imported (it is, once the agent read it), its function found and
/// decompiled up to the place's line.
async fn load(request: &ShowRequest, folder: &Path) -> Result<Excerpt, String> {
    let message = |error: dove_binary::CallError| text::label(&error.message());
    let client = Client::connect(Engine::global(), Some(folder)).await.map_err(|error| format!("{error:#}"))?;
    let id = if valid_binary_id(&request.binary.to_ascii_lowercase()) {
        request.binary.to_ascii_lowercase()
    } else {
        let path = in_folder(&request.binary, Some(folder));
        let reply = client.call("import_artifact", json!({ "path": path })).await.map_err(message)?;
        reply["binary_id"]
            .as_str()
            .filter(|id| valid_binary_id(id))
            .map(str::to_owned)
            .ok_or_else(|| dove_binary::wire::common::reply_message(&reply, "The binary could not be read."))?
    };
    let place = match (&request.function, request.address) {
        (Some(name), address) => {
            let reply = client.call("find_function", json!({ "binary_id": id, "name": name })).await.map_err(message)?;
            crate::binary::session::place_from_find(&reply, name, address)?
        }
        (None, Some(address)) => {
            let reply = client.call("function_at", json!({ "binary_id": id, "address": hex(address) })).await.map_err(message)?;
            crate::binary::session::place_from_function_at(&reply, address)
        }
        (None, None) => return Err("No function was named.".to_owned()),
    };
    let start = place.function.ok_or("The place is outside any function.")?;
    let address = place.address.filter(|address| *address != start);
    let decompiled = decompile(&client, &id, start, address).await?;
    if decompiled.lines.is_empty() {
        return Err("The function has no C yet.".to_owned());
    }
    let mut excerpt = around(&decompiled, place_line(&decompiled, address));
    excerpt.function = excerpt.function.or(place.name.map(|name| name.to_string()));
    Ok(excerpt)
}

/// The C of the function at `start`, page by page until the line citing
/// `address` is in.
async fn decompile(client: &Client, id: &str, start: u64, address: Option<u64>) -> Result<Decompilation, String> {
    /// How many times a function being prepared is asked for again.
    const TRIES: usize = 60;
    let mut request = Decompile::new(BinaryRef::Id(id.to_owned()), start);
    let mut whole: Option<Decompilation> = None;
    let mut tries = 0;
    loop {
        match request.read(client.call("decompile", request.arguments()).await) {
            Page::Page(page) => {
                let next = request.next_page(&page);
                let joined = match whole.take() {
                    Some(mut joined) => {
                        joined.append(*page)?;
                        joined
                    }
                    None => *page,
                };
                let found = address.is_none_or(|address| joined.line_citing(address).is_some());
                match next {
                    Some(next) if !found => {
                        request = next;
                        whole = Some(joined);
                    }
                    _ => return Ok(joined),
                }
            }
            Page::Again { after_ms, .. } => {
                tries += 1;
                if tries > TRIES {
                    return Err("The function is still being prepared.".to_owned());
                }
                smol::Timer::after(Duration::from_millis(after_ms.clamp(100, 2000))).await;
            }
            Page::Failed(message) => return Err(message),
        }
    }
}

/// The colour of a token, as the C view draws it.
fn token_color(kind: TokenKind, t: &Tokens) -> Hsla {
    match kind {
        TokenKind::Keyword => t.syntax.keyword,
        TokenKind::Type => t.syntax.type_,
        TokenKind::Function | TokenKind::Import | TokenKind::Intrinsic => t.syntax.function,
        TokenKind::Global => t.syntax.constant,
        TokenKind::Local | TokenKind::Param => t.text,
        TokenKind::Literal => t.syntax.number,
        TokenKind::String => t.syntax.string,
        TokenKind::Field => t.syntax.attribute,
        TokenKind::Label => t.syntax.tag,
        TokenKind::Operator | TokenKind::Punct => t.syntax.punctuation,
        TokenKind::Unknown => t.text_muted,
    }
}

/// One line of the excerpt: its number, the mark of the place's line, its
/// C in the code's colours.
fn excerpt_row(number: usize, line: &PseudoLine, marked: bool, t: &Tokens) -> Div {
    let shown = SharedString::from(line.shown().to_owned());
    let highlights: Vec<_> = line
        .shown_tokens()
        .iter()
        .filter(|token| token.range.end <= shown.len())
        .map(|token| (token.range.clone(), HighlightStyle { color: Some(token_color(token.kind, t)), ..Default::default() }))
        .collect();
    h_flex()
        .w_full()
        .h(px(20.))
        .when(marked, |this| this.bg(with_alpha(t.blue, 0x1a)))
        .child(
            div()
                .flex_none()
                .w(px(30.))
                .pr(px(8.))
                .flex()
                .justify_end()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .line_height(px(15.))
                .text_color(t.text_faint)
                .child(SharedString::from(format!("{number:02}"))),
        )
        .child(div().flex_none().w(px(3.)).h_full().when(marked, |this| this.bg(t.pink)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pl(px(8.))
                .overflow_hidden()
                .whitespace_nowrap()
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(t.text)
                .child(StyledText::new(shown).with_highlights(highlights)),
        )
}

/// Who left a note: the agent whose transcript the call is in.
fn note_author(from: From, view: &TaskView, cx: &App) -> String {
    match from {
        From::Agent(ix) => view.session.read(cx).subagents().get(ix).map(|agent| agent.name.clone()),
        From::Shown => view.agent.as_deref().map(str::to_owned),
    }
    .unwrap_or_else(|| "AI".to_owned())
}

/// State 21's card: "Showed you detect_encoding line 36" (a link to the
/// place) over the lines around it, the agent's note under its line.
fn place_card(call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> AnyElement {
    let t = body.t;
    let request = show_request(call);
    let folder = body.view.source(body.at.from, cx).map(|source| source.read(cx).cwd().to_path_buf());
    let running = matches!(call.status, ToolStatus::Pending | ToolStatus::Running);
    let shown = call.status == ToolStatus::Done && !request.binary.is_empty();
    let loaded = match &folder {
        Some(folder) if shown => Some(excerpt(&request, folder, cx)),
        _ => None,
    };
    let ready = match &loaded {
        Some(Loaded::Ready(excerpt)) => Some(excerpt),
        _ => None,
    };
    let line = show_line(&request, ready, running);
    let (tint, size) = icon_look(line.icon);
    let show = crate::binary::ShowInBinary {
        binary: in_folder(&request.binary, folder.as_deref()),
        function: request.function.clone(),
        address: request.address,
    };
    let label = [Some(line.verb.clone()), line.subject.clone(), line.detail.clone()].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let head = h_flex()
        .id(body.at.id("binary-place"))
        .w_full()
        .gap(px(7.))
        .py(px(4.))
        .rounded(px(4.))
        .child(Icon::new(line.icon).size(px(size)).text_color(tint.color(t)))
        .child(
            div()
                .flex_none()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_secondary)
                .child(SharedString::from(line.verb.clone())),
        )
        .children(line.subject.clone().map(|subject| {
            div()
                .min_w_0()
                .truncate()
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.text_secondary)
                .child(SharedString::from(subject))
        }))
        .children(
            line.detail
                .clone()
                .map(|detail| div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(detail))),
        )
        .when(shown, |this| {
            let hover = t.veil(0x0d);
            this.control(accesskit::Role::Link, label, t)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(move |_, window, cx| window.dispatch_action(Box::new(show.clone()), cx))
        });
    let note = request.note.as_deref().map(|note| format!("{}: {}", note_author(body.at.from, body.view, cx), text::label(note)));
    let code = ready.map(|excerpt| {
        let mut rows: Vec<AnyElement> = Vec::new();
        for (ix, pseudo) in &excerpt.lines {
            let marked = *ix == excerpt.line;
            rows.push(excerpt_row(ix + 1, pseudo, marked, t).into_any_element());
            if marked && let Some(note) = &note {
                rows.push(
                    h_flex()
                        .w_full()
                        .py(px(4.))
                        .pl(px(49.))
                        .pr(px(10.))
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap(px(6.))
                                .py(px(3.))
                                .pl(px(7.))
                                .pr(px(8.))
                                .rounded(px(6.))
                                .bg(with_alpha(t.pink, 0x1f))
                                .child(Icon::new(IconName::Bot).size(px(15.)).text_color(t.pink))
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(11.5))
                                        .line_height(px(14.))
                                        .text_color(t.text)
                                        .child(SharedString::from(note.clone())),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }
        v_flex().w_full().py(px(6.)).rounded(px(8.)).bg(t.panel_bg).border_1().border_color(t.veil(0x12)).overflow_hidden().children(rows)
    });
    let why = match &loaded {
        Some(Loaded::Failed(message)) => Some(message.clone()),
        _ if call.status == ToolStatus::Failed => Some(text::label(call.output.trim())),
        _ => None,
    };
    v_flex()
        .w_full()
        .gap(px(10.))
        .child(head)
        .children(code)
        .children(
            why.map(|why| div().w_full().text_size(px(11.5)).line_height(px(15.)).text_color(t.text_muted).child(SharedString::from(why))),
        )
        .into_any_element()
}

/// The record card's words: "You let AI run findstr.exe once" and what ran
/// ("tar -tf sample.tar, in WSL, through gdbserver"), from the record and
/// the call it allowed (`args`, its tool's arguments).
fn allowed_words(
    allowed: &Allowed,
    args: Option<&Value>,
    who: &str,
    targets: &[crate::ai::binary::DebugTarget],
) -> (String, Option<String>) {
    let program = allowed.binary.as_deref().map(binary_label).unwrap_or_else(|| "the binary".to_owned());
    let when = if allowed.for_task { "for this task" } else { "once" };
    let did = match dove_agent::permissions::binary::of(&allowed.tool) {
        Category::BinaryDebug => format!("run {program}"),
        Category::BinaryEmulate => "use the emulator".to_owned(),
        Category::BinaryLibraries => "read library files".to_owned(),
        Category::BinaryWrite => "save a file".to_owned(),
        _ => "change names".to_owned(),
    };
    let profile = args.and_then(|args| args.get("profile")).and_then(Value::as_str);
    let target = profile.and_then(|profile| targets.iter().find(|target| target.profile() == profile || target.name == profile));
    // As the debug bar says it: "tar -tf sample.tar, in WSL, through gdbserver".
    let ran = target.map(|target| target.runs(&program)).map(|runs| format!("{}, {}, through {}", runs.line, runs.host, runs.server));
    let ran = ran.or_else(|| match dove_agent::permissions::binary::of(&allowed.tool) {
        Category::BinaryEmulate => Some("Inside Dove, not on your computer".to_owned()),
        // Signatures are built from these: Visual Studio's and the SDK's on
        // Windows (`dove_binary::libsets`), the system's elsewhere.
        Category::BinaryLibraries => Some(
            if cfg!(windows) { "Visual Studio and Windows SDK .lib files" } else { "The static libraries installed on this computer" }
                .to_owned(),
        ),
        _ => None,
    });
    (format!("You let {who} {did} {when}"), ran)
}

/// The record of what you let an agent do with a binary (C3 "You let
/// Worker run tar once"), in place of the runtime's notice of it.
pub(in crate::panes::agents_panel) fn allowed_card(
    view: &TaskView,
    item: usize,
    t: &Tokens,
    cx: &mut Context<TaskView>,
) -> Option<AnyElement> {
    let items = view.shown().read(cx).items();
    let Some(dove_agents::Item::Notice { text, .. }) = items.get(item) else { return None };
    let allowed = dove_agent::permissions::binary::allowed(text)?;
    // The call it allowed: the nearest before it that ran this tool on
    // this binary.
    let args = items[..item].iter().rev().find_map(|earlier| match earlier {
        dove_agents::Item::Tool(call) => {
            zword(call).filter(|zword| zword.tool == allowed.tool && zword.binary == allowed.binary).map(|zword| zword.args)
        }
        _ => None,
    });
    let (title, ran) = allowed_words(&allowed, args.as_ref(), &note_author(From::Shown, view, cx), &crate::ai::binary::debug_targets());
    Some(
        h_flex()
            .w_full()
            .gap(px(8.))
            .py(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(t.veil(0x0a))
            .border_1()
            .border_color(t.veil(0x14))
            .child(Icon::new(IconName::ShieldCheck).size(px(14.)).text_color(t.green))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                    .children(ran.map(|ran| div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(ran))),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agents::{McpArgument, ToolKind, ToolStatus};
    use serde_json::json;

    use super::*;

    fn call(title: &str, card: Option<McpCard>, input: Option<Value>, output: &str) -> ToolCall {
        ToolCall {
            id: title.into(),
            kind: ToolKind::Other,
            title: title.into(),
            status: ToolStatus::Done,
            output: output.into(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: card.map(ToolCard::Mcp),
            input,
            exit: None,
        }
    }

    fn card(server: &str, tool: &str, arguments: &[(&str, &str)]) -> McpCard {
        McpCard::Call {
            server: server.into(),
            mcp_name: tool.into(),
            arguments: arguments.iter().map(|(name, value)| McpArgument { name: (*name).into(), value: (*value).into() }).collect(),
            signed_in: false,
        }
    }

    /// The line of a call of `tool` with `args` that got `reply`.
    fn line_of(tool: &str, args: Value, reply: Value) -> Line {
        let called = call(&format!("mcp__zword_{tool}"), Some(card("zword", tool, &[])), Some(args), &reply.to_string());
        describe(&zword(&called).unwrap(), super::reply(&called).as_ref(), false)
    }

    /// Replies in the engine's shape, hand-written (synthetic IDs and
    /// addresses).
    const IMPORT: &str = r#"{"binary_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","observed":{"architecture":"x86_64","entry":"0x140001300","kind":"pe"},"status":"complete"}"#;
    const FIND_STRING: &str = r#"{"status":"partial","strings":[{"address":"0x140008740","functions":[{"address":"0x140005384"}]}]}"#;
    const CALLERS: &str = r#"{"callers":[{"address":"0x140001140","call_sites":["0x14000127f"],"via":"call"}],"status":"partial"}"#;

    #[test]
    fn each_tool_reads_as_its_verb_with_what_its_reply_says() {
        let opened = line_of("import_artifact", json!({ "path": "bin/findstr.exe" }), serde_json::from_str(IMPORT).unwrap());
        assert_eq!(
            (opened.icon, opened.verb.as_str(), opened.subject.as_deref(), opened.detail.as_deref()),
            (IconName::Binary, "Opened", Some("findstr.exe"), Some("PE x64"))
        );
        let prepared = line_of("prepare_binary", json!({ "path": "bin/notepad.exe" }), json!({ "function_index": { "functions": 522 } }));
        assert_eq!(prepared.detail.as_deref(), Some("522 functions"));
        let found =
            line_of("find_string", json!({ "path": "tar", "text": "does not look like" }), serde_json::from_str(FIND_STRING).unwrap());
        assert_eq!(
            (found.icon, found.verb.as_str(), found.subject.as_deref(), found.detail.as_deref(), found.status),
            (IconName::Quote, "Found string", Some("\"does not look like\""), Some("1 user"), None),
            "only a decompile carries its status"
        );
        let callers = line_of("callers", json!({ "path": "a.exe", "name": "CreateFileW" }), serde_json::from_str(CALLERS).unwrap());
        assert_eq!(
            (callers.verb.as_str(), callers.subject.as_deref(), callers.detail.as_deref()),
            ("Found", Some("CreateFileW"), Some("1 caller"))
        );
        let renamed = line_of(
            "annotate",
            json!({ "path": "a.exe", "edits": [{ "kind": "function_name", "address": "0x1", "value": "detect_encoding" }, { "kind": "variable_name", "address": "0x1", "variable": "v1", "value": "encoding" }] }),
            json!({ "status": "applied" }),
        );
        assert_eq!(
            (renamed.icon, renamed.verb.as_str(), renamed.subject, renamed.detail.as_deref()),
            (IconName::Pencil, "Renamed", None, Some("2 names"))
        );
        let defined = line_of(
            "define_types",
            json!({ "path": "a.exe", "c": "enum ENCODING { ANSI, UTF16LE, UTF16BE, UTF8, UTF8_BOM };" }),
            json!({ "status": "applied" }),
        );
        assert_eq!(
            (defined.icon, defined.subject.as_deref(), defined.detail.as_deref()),
            (IconName::Type, Some("ENCODING"), Some("5 values"))
        );
        let constants =
            line_of("search_constants", json!({ "path": "a.exe", "value": "0xfeff" }), json!({ "hits": [1, 2, 3, 4, 5, 6], "total": 6 }));
        let cut_short = json!({ "status": "partial", "hits": [], "total_at_least": 0, "next_cursor": "c1" });
        let early = line_of("search_constants", json!({ "path": "a.exe", "value": "0xfeff" }), cut_short);
        assert_eq!(early.detail.as_deref(), Some("none found yet"));
        assert_eq!(
            (constants.verb.as_str(), constants.subject.as_deref(), constants.detail.as_deref()),
            ("Searched constants", Some("0xfeff"), Some("6 hits"))
        );
        let searched = line_of("search_strings", json!({ "path": "a.exe", "query": "UTF" }), json!({ "strings": [], "total": 5 }));
        assert_eq!(
            (searched.icon, searched.verb.as_str(), searched.subject.as_deref(), searched.detail.as_deref()),
            (IconName::Quote, "Searched strings", Some("\"UTF\""), Some("5 matches"))
        );
        let checked = line_of(
            "caller_args",
            json!({ "path": "a.exe", "name": "detect_encoding", "arg": 1 }),
            json!({ "call_sites": [{}, {}, {}], "total": 3 }),
        );
        assert_eq!(
            (checked.icon, checked.verb.as_str(), checked.subject, checked.detail.as_deref()),
            (IconName::Import, "Checked values passed by callers", None, Some("3 sites"))
        );
        let traced = line_of(
            "value_origin",
            json!({ "path": "a.exe", "at": "0x140001234", "what": "arg:1" }),
            json!({ "function": { "address": "0x140001200", "name": "sub_140001200" }, "sources": [] }),
        );
        assert_eq!(
            (traced.icon, traced.verb.as_str(), traced.subject.as_deref(), traced.detail.as_deref()),
            (IconName::CornerUpLeft, "Traced", Some("argument 1"), Some("in sub_140001200"))
        );
        let listed = line_of("list_classes", json!({ "path": "a.exe" }), json!({ "classes_with_rtti": 38, "total": 52, "classes": [] }));
        assert_eq!(
            (listed.icon, listed.verb.as_str(), listed.detail.as_deref()),
            (IconName::Box, "Listed classes", Some("38 from type information"))
        );
        let read = line_of("read_class", json!({ "path": "a.exe", "class": "wil::ResultException" }), json!({ "status": "complete" }));
        assert_eq!((read.verb.as_str(), read.subject.as_deref()), ("Read class", Some("wil::ResultException")));
        let started = line_of("debug_open", json!({ "path": "bin/tar", "profile": "wsl" }), json!({ "status": "complete" }));
        assert_eq!(
            (started.icon, started.verb.as_str(), started.subject.as_deref(), started.detail.as_deref()),
            (IconName::Bug, "Started", Some("tar"), Some("under the debugger"))
        );
        let whole = json!({ "status": "complete", "offset": 0, "limit": 32, "next_offset": null, "records": [{}, {}, {}] });
        let imports = line_of("read_pe_imports", json!({ "path": "a.exe" }), whole);
        assert_eq!((imports.verb.as_str(), imports.detail.as_deref()), ("Read", Some("the import table · 3")));
        // A first page of more says no count: 32 would read as the table's.
        let page = json!({ "status": "complete", "offset": 0, "limit": 32, "next_offset": 32, "records": vec![json!({}); 32] });
        let imports = line_of("read_pe_imports", json!({ "path": "a.exe" }), page);
        assert_eq!(imports.detail.as_deref(), Some("the import table"));
        // The engine's line index counts from 0; C3 reads "line 7".
        let stopped = line_of(
            "debug_run",
            json!({ "path": "bin/tar", "action": "continue" }),
            json!({ "status": "complete", "connection": { "state": "stopped" },
                    "mapping": { "function": { "address": "0x412cf0", "name": "read_header" }, "line": { "index": 6, "status": "exact" } } }),
        );
        assert_eq!(
            (stopped.verb.as_str(), stopped.subject.as_deref(), stopped.detail.as_deref()),
            ("Stopped at", Some("read_header"), Some("line 7"))
        );
        let patch = line_of(
            "patch",
            json!({ "path": "a.exe", "set": "default-utf8", "ops": [{ "kind": "bytes" }] }),
            json!({ "status": "applied" }),
        );
        assert_eq!(
            (patch.verb.as_str(), patch.subject.as_deref(), patch.detail.as_deref()),
            ("Drafted patch", Some("default-utf8"), Some("1 change"))
        );
        let other = line_of("frobnicate", json!({ "path": "a.exe" }), json!({}));
        assert_eq!(
            (other.verb.as_str(), other.subject.as_deref(), other.detail.as_deref()),
            ("Used", Some("frobnicate"), Some("in a.exe"))
        );
    }

    #[test]
    fn a_decompile_carries_its_status_and_never_reads_complete_when_partial() {
        let partial = r#"{"status":"partial","partial_reasons":{"function_index":{"state":"bounded"}},"binary_id":"x"}"#;
        for output in [partial.to_owned(), format!("```json\n{partial}\n```\nSummary: 3 functions")] {
            let called = call("mcp_call", Some(card("zword", "decompile", &[("path", "a.dll"), ("name", "adjust_sample")])), None, &output);
            let line = describe(&zword(&called).unwrap(), reply(&called).as_ref(), false);
            let badge = line.status.as_ref().and_then(status_badge).unwrap();
            assert_eq!(
                (line.verb.as_str(), line.subject.as_deref(), badge.label.as_ref(), badge.tone),
                ("Decompiled", Some("adjust_sample"), "partial", Tone::Needs)
            );
        }
        let brief = json!({ "status": "complete", "address": "0x180001000", "pseudocode": "// assumes: 2 calls\nuint64_t sub_180001000(uint32_t rcx) {\n}" });
        assert_eq!(
            line_of("decompile", json!({ "path": "a.dll", "address": "0x180001000" }), brief).subject.as_deref(),
            Some("sub_180001000"),
            "the reply's name, not the address"
        );
        let renamed = json!({ "status": "complete", "function": { "name": "sub_180001000" }, "annotations": { "function": { "name": "adjust_sample" } } });
        assert_eq!(
            line_of("decompile", json!({ "path": "a.dll", "address": "0x180001000" }), renamed).subject.as_deref(),
            Some("adjust_sample")
        );
        assert_eq!(
            line_of("decompile", json!({ "path": "a.dll", "address": "0x180001000" }), json!({})).subject.as_deref(),
            Some("0x180001000"),
            "no name: the address"
        );
        let long =
            line_of("decompile", json!({ "path": "a.dll", "name": "?aes_cbc_mode_with_hmac_decrypt" }), json!({ "status": "complete" }));
        assert_eq!(long.subject.as_deref(), Some("…_mode_with_hmac_decrypt"), "a long name keeps its end");
        let running =
            describe(&zword(&call("mcp__zword_decompile", None, Some(json!({ "path": "a.dll", "name": "f" })), "")).unwrap(), None, true);
        assert_eq!((running.verb.as_str(), running.status), ("Decompiling", None), "no chip before the reply");
        assert_eq!(status_badge(&Status::parse(&Value::Null)), None, "no status, no chip");
        assert_eq!(
            failure("MCP tool `decompile` on `zword` failed:\npath is outside the import roots").as_deref(),
            Some("path is outside the import roots")
        );
    }

    #[test]
    fn a_call_names_the_binary_it_reads_and_shows_it_where_the_agent_ran() {
        let decompile =
            call("mcp_call", Some(card("zword", "decompile", &[("path", "bin/switch-O0.dll"), ("name", "adjust_sample")])), None, "");
        let read = zword(&decompile).unwrap();
        assert_eq!((read.tool.as_str(), read.subject.clone()), ("decompile", Some(Subject::Place("adjust_sample".into()))));
        assert_eq!(read.binary_name().as_deref(), Some("switch-O0.dll"));
        let show = read.show(None, None).unwrap();
        assert_eq!((show.binary.as_str(), show.function.as_deref(), show.address), ("bin/switch-O0.dll", Some("adjust_sample"), None));
        // A relative path is the agent's: an isolated task's copy.
        let copy = Path::new("/worktrees/task-7");
        assert_eq!(read.show(None, Some(copy)).unwrap().binary, copy.join("bin/switch-O0.dll").to_string_lossy());
        assert!(!Binary.claims(&call("mcp__github_create_issue", Some(card("github", "create_issue", &[])), None, "")));
        assert!(Binary.claims(&call("mcp__zword_list_functions", None, None, "")), "read back without a card, by its name");
        assert!(Binary.claims(&call("binary_show", None, None, "")) && Binary.is_card(&call("binary_show", None, None, "")));
        let id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let input = json!({ "name": "instructions_at", "arguments": { "binary_id": id, "address": "0x180001000", "count": 16 } });
        let gateway = zword(&call("mcp__zword_invoke_read_tool", Some(card("zword", "invoke_read_tool", &[])), Some(input), "")).unwrap();
        assert_eq!((gateway.tool.as_str(), gateway.subject.clone()), ("instructions_at", Some(Subject::Place("0x180001000".into()))));
        assert_eq!(
            gateway.show(None, Some(copy)).map(|show| (show.binary, show.address)),
            Some((id.to_owned(), Some(0x1_8000_1000))),
            "an ID is no path"
        );
        let long = format!("{}\u{202e}tail", "?operator_new@@YAPEAX_K@Z_".repeat(30));
        let sent = zword(&call(
            "mcp_call",
            Some(card("zword", "decompile", &[])),
            Some(json!({ "path": "a.dll", "name": format!("  {long} ") })),
            "",
        ))
        .unwrap();
        assert_eq!(sent.show(None, None).unwrap().function.as_deref(), Some(long.as_str()), "Show in Binary gets the name as sent");
    }

    #[test]
    fn package_steps_read_as_d1_and_d2_say_them() {
        // Replies in the engine's shapes, hand-written and cut.
        let words = |line: Line| (line.verb, line.subject, line.detail);
        let listed = line_of(
            "inspect_artifact",
            json!({ "path": "bin/Restore.ipsw" }),
            json!({ "observed": { "archive": { "entries": [], "total_entries": 27 }, "kind": "zip" } }),
        );
        assert_eq!(words(listed), ("Listed".to_owned(), Some("Restore.ipsw".to_owned()), Some("27 parts".to_owned())));
        let unpacked = line_of(
            "kernelcache",
            json!({ "path": "bin/Restore.ipsw" }),
            json!({ "status": "complete", "img4": { "decoded": { "size": 65_011_712, "decoded": { "codec": "lzfse" } } }, "result": { "kernelcache": { "kext_count": 214 } } }),
        );
        assert_eq!(words(unpacked), ("Unpacked".to_owned(), Some("kernelcache".to_owned()), Some("LZFSE, 62 MB".to_owned())));
        let table = line_of("kernelcache", json!({ "path": "bin/Restore.ipsw", "view": "syscalls" }), json!({ "status": "complete" }));
        assert_eq!(words(table), ("Read".to_owned(), None, Some("the system call table".to_owned())));
        let method = |name: &str| json!({ "index": 249, "name": { "value": name }, "class_descriptor": { "value": "Lcom/example/notes/sync/SyncService;" } });
        let found = line_of(
            "find_dex_methods",
            json!({ "path": "bin/notes-app.apk", "name": "onReceive" }),
            json!({ "methods": [{ "binary_id": "5787d472b339515b6623f4572e8c697849babe056c151e4f1fb7597f427b581a", "class_index": 11,
                    "member": { "index": 2, "name": "classes.dex" }, "method": method("onReceive") }] }),
        );
        assert_eq!(words(found), ("Found method".to_owned(), Some("onReceive".to_owned()), Some("in classes.dex".to_owned())));
        let linked = line_of(
            "android_jni_binding",
            json!({ "path": "bin/notes-app.apk" }),
            json!({ "evidence": { "status": "complete", "declaration": { "method": { "method": {
                    "name": { "value": "decrypt" }, "class_descriptor": { "value": "Lcom/example/notes/NativeBridge;" } } } } },
                    "elf_member": { "index": 7, "name": "lib/arm64-v8a/libnotes.so" } }),
        );
        assert_eq!(words(linked), ("Linked".to_owned(), Some("NativeBridge.decrypt".to_owned()), Some("to libnotes.so".to_owned())));
    }

    #[test]
    fn an_emulator_run_reads_as_its_input_and_what_it_returned() {
        // C2's three runs; the replies in the engine's shape, cut.
        let run = |input: Value, signed: i64| {
            let args = json!({ "path": "bin/notepad.exe", "address": "0x140023ae0", "args": [input, 8] });
            let reply = json!({ "status": "complete", "stop": { "reason": "returned" }, "return": { "rax": format!("{signed:#x}"), "signed": signed } });
            let line = line_of("emulate_function", args, reply);
            (line.subject.unwrap_or_default(), line.detail.unwrap_or_default())
        };
        assert_eq!(run(json!("hex:68656c6c6f20c3a9"), 3), ("\"hello é\"".to_owned(), "returned 3".to_owned()));
        assert_eq!(run(json!("hex:fffe6800"), 1), ("ff fe 68 00".to_owned(), "returned 1".to_owned()));
        assert_eq!(run(json!("str:hello"), 0), ("\"hello\"".to_owned(), "returned 0".to_owned()));
        let numbers = line_of(
            "emulate_function",
            json!({ "path": "a.dll", "name": "adjust_sample", "args": [3, 10] }),
            json!({ "stop": { "reason": "fault" } }),
        );
        assert_eq!((numbers.subject.as_deref(), numbers.detail), (Some("adjust_sample"), None), "numbers alone: the function, no return");
    }

    #[test]
    fn a_log_of_emulator_runs_counts_runs() {
        let of = |tool: &str| call(&format!("mcp__zword_{tool}"), Some(card("zword", tool, &[])), Some(json!({ "path": "a.exe" })), "{}");
        assert_eq!(Binary.noun(&of("emulate_function")), Some(("run", "runs")));
        assert_eq!(Binary.noun(&of("emulate_until")), Some(("run", "runs")));
        assert_eq!(Binary.noun(&of("decompile")), None, "other steps count as steps");
    }

    #[test]
    fn an_allowed_call_reads_as_what_you_let_it_do_and_what_ran() {
        let wsl = crate::ai::binary::DebugTarget {
            name: "WSL · gdbserver".into(),
            program: "wsl".into(),
            arguments: crate::ai::binary::split_arguments("gdbserver - /usr/bin/tar -tf sample.tar"),
        };
        let once = dove_agent::permissions::binary::allowed("Allowed once: debug_open bin/tar").unwrap();
        let args = json!({ "path": "bin/tar", "profile": "WSL-gdbserver" });
        assert_eq!(
            allowed_words(&once, Some(&args), "Worker", std::slice::from_ref(&wsl)),
            ("You let Worker run tar once".to_owned(), Some("tar -tf sample.tar, in WSL, through gdbserver".to_owned()))
        );
        let for_task = dove_agent::permissions::binary::allowed("Allowed for this task: debug_open bin/tar").unwrap();
        assert_eq!(allowed_words(&for_task, None, "AI", &[]), ("You let AI run tar for this task".to_owned(), None), "no target: no line");
        let emulate = dove_agent::permissions::binary::allowed("Allowed once: emulate_function a.dll").unwrap();
        assert_eq!(allowed_words(&emulate, None, "AI", &[]).0, "You let AI use the emulator once");

        // Said as the debug bar says it.
        let here = crate::ai::binary::DebugTarget {
            name: "lldb-server".into(),
            program: "lldb-server".into(),
            arguments: crate::ai::binary::split_arguments(r"gdbserver 127.0.0.1:2345 -- C:\tools\tar.exe -tf sample.tar"),
        };
        let args = json!({ "path": r"C:\tools\tar.exe", "profile": "lldb-server" });
        assert_eq!(
            allowed_words(&once, Some(&args), "AI", std::slice::from_ref(&here)).1.as_deref(),
            Some("tar.exe -tf sample.tar, on this computer, through lldb-server")
        );
    }

    #[test]
    fn a_shown_place_reads_as_its_function_and_line_with_the_lines_around_it() {
        let input = json!({ "binary": "bin/notepad.exe", "function": "sub_14000ca10", "address": "0x14000ca62", "note": "ef bb is the start of the UTF-8 mark" });
        let request = show_request(&call("binary_show", None, Some(input), "The user's Binary view shows …"));
        assert_eq!((request.address, request.note.as_deref()), (Some(0x1_4000_ca62), Some("ef bb is the start of the UTF-8 mark")));
        let line = show_line(&request, None, false);
        assert_eq!(
            (line.icon, line.verb.as_str(), line.subject.as_deref(), line.detail),
            (IconName::MapPin, "Showed you", Some("sub_14000ca10"), None)
        );
        let cites = |address: u64| json!({ "address": hex(address), "size": 4 });
        let reply = json!({
            "status": "complete",
            "function": { "address": "0x14000ca10", "name": "detect_encoding" },
            "lines": [
                { "text": "int64_t detect_encoding(int64_t rcx) {", "source": cites(0x1_4000_ca10) },
                { "text": "    uint64_t v2 = CreateFileW(rcx);", "source": cites(0x1_4000_ca5b) },
                { "text": "    if (v2 == 0xffffffffffffffff) {", "source": cites(0x1_4000_ca62) },
                { "text": "        return 0;", "source": cites(0x1_4000_ca70) },
                { "text": "    }" },
            ],
        });
        let decompiled = Decompilation::parse(&reply);
        let at = place_line(&decompiled, Some(0x1_4000_ca62));
        let excerpt = around(&decompiled, at);
        assert_eq!((excerpt.line, excerpt.lines.iter().map(|(ix, _)| *ix).collect::<Vec<_>>()), (2, vec![1, 2, 3]));
        let line = show_line(&request, Some(&excerpt), false);
        assert_eq!(
            (line.subject.as_deref(), line.detail.as_deref()),
            (Some("detect_encoding"), Some("line 3")),
            "the function's own name, 1-based"
        );
        assert_eq!(
            around(&decompiled, place_line(&decompiled, None)).lines.first().map(|(ix, _)| *ix),
            Some(0),
            "a function shown whole: its start"
        );
    }
}
