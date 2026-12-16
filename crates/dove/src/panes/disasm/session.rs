//! The disassembly session both panes show: which binary and function,
//! its listing laid out as rows (labels, jump arrows, source bands), the
//! loop being analysed, the compiler's IR and remarks, a comparison build,
//! the profiler's samples, and the colour bands and pills it puts in the
//! source file's editor.

use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_disasm::{
    Binary, HotSamples, Listing,
    analysis::{self, Analysis, InsightKind},
    compile::{self, IrLine, Remark, RemarkKind, Source, Variant},
    isa::{self, Flow},
    mca::InsnInfo,
    objdump::{self, Insn},
    process::{self, Cancel},
    tools::{self, InstallPlan, Tool},
};
use gpui_kit::base::input::{DiagnosticSeverity, LineAnnotation, LineAnnotationCollection};
use gpui_kit::component::input::{EditorState, GutterDecoration, GutterDecorationCollection, LineBackground, RopeExt as _};
use gpui_kit::*;

use crate::{
    panes::{PaneDeps, build, file::FilePanel, line_fade::LineFade},
    theme::{Tokens, tokens},
};

/// What the assembly pane shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    Asm,
    Ir,
    Remarks,
}

/// Work done in the background, and where it got.
#[derive(Clone, Debug)]
pub(crate) enum Lazy<T> {
    Idle,
    Loading,
    Ready(T),
    Failed(SharedString),
}

impl<T> Lazy<T> {
    pub(crate) fn ready(&self) -> Option<&T> {
        match self {
            Lazy::Ready(value) => Some(value),
            _ => None,
        }
    }

    fn is_idle(&self) -> bool {
        matches!(self, Lazy::Idle)
    }
}

/// What the session is doing, for the panes' empty states.
#[derive(Clone, Debug)]
pub(crate) enum Status {
    /// Nothing asked yet.
    Empty,
    Loading(SharedString),
    Ready,
    Error(SharedString),
    /// The disassembler is not installed.
    MissingTools,
}

/// One row of the machine code: an instruction (E3's rows: address,
/// mnemonic, operands, `line N`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    /// Instruction `insn` of the listing.
    pub insn: usize,
    /// (file index, line) of the code.
    pub line: Option<(u32, u32)>,
    /// Which band colour its source line has.
    pub band: Option<usize>,
    /// "line 15", or "queue.h:21" for another file.
    pub line_label: Option<SharedString>,
    /// "140412a38": the address without its `0x`.
    pub address: SharedString,
    pub mnemonic: SharedString,
    /// The operands as the design writes them ("rax, [rcx+0x48]"), without
    /// a jump's or call's target.
    pub operands: SharedString,
    /// Where a direct jump or call goes: an address in this function
    /// ("0x140412a9e"), or the function called, by its short name
    /// ("Timer::reset", `true`).
    pub target: Option<(SharedString, bool)>,
    /// A jump, branch, call or return: its mnemonic in the branch colour.
    pub branch: bool,
}

impl Row {
    /// The operands with the target, as text ("rdx, 0x140001004").
    pub(crate) fn operand_text(&self) -> String {
        match (&self.target, self.operands.is_empty()) {
            (Some((target, _)), true) => target.to_string(),
            (Some((target, _)), false) => format!("{}, {target}", self.operands),
            (None, _) => self.operands.to_string(),
        }
    }
}

/// An IR line with its band.
#[derive(Clone, Debug)]
pub(crate) struct IrRow {
    pub text: SharedString,
    pub line: Option<u32>,
    pub band: Option<usize>,
}

/// A build compared against this one.
#[derive(Clone, Debug)]
pub(crate) struct Compared {
    pub label: SharedString,
    pub analysis: Option<Arc<Analysis>>,
    /// Why the comparison has no matching loop.
    pub note: Option<SharedString>,
}

/// LLVM's installation, in progress.
#[derive(Clone)]
pub(crate) struct Install {
    pub plan: InstallPlan,
    pub cancel: Cancel,
    pub started: Instant,
    pub error: Option<SharedString>,
}

/// The source file's editor, decorated with the bands and pills.
struct EditorLink {
    file: WeakEntity<FilePanel>,
    path: PathBuf,
    editor: WeakEntity<EditorState>,
    backgrounds: LineFade,
    /// The bands' 3px bars in the gutter, after the line numbers.
    bars: GutterDecorationCollection,
    annotations: LineAnnotationCollection,
    _observe: Subscription,
}

/// How many band colours cycle.
pub(crate) const BANDS: usize = 4;

/// A band's own colour, for the 3px bars beside the source line and its
/// instructions: blue, green, yellow, purple in turn (E3).
pub(crate) fn band_solid(band: usize, t: &Tokens) -> Hsla {
    match band % BANDS {
        0 => t.blue,
        1 => t.green,
        2 => t.yellow,
        _ => t.purple,
    }
}

/// The band's fill behind its source line and instructions (9%).
pub(crate) fn band_color(band: usize, t: &Tokens) -> Hsla {
    band_solid(band, t).opacity(0.09)
}

/// The same band, emphasised (its source line is the one in focus).
pub(crate) fn band_emphasis(band: usize, t: &Tokens) -> Hsla {
    band_solid(band, t).opacity(0.18)
}

pub(crate) struct Disasm {
    deps: PaneDeps,
    pub status: Status,
    pub binary: Option<Arc<Binary>>,
    pub listing: Option<Arc<Listing>>,
    pub rows: Vec<Row>,
    /// The calls inlined into the function: (line of the call, the
    /// function inlined), for the footnote.
    inlined: Vec<(u32, String)>,
    /// The function's main source file (index into the listing's files).
    pub main_file: Option<u32>,
    pub selected: Option<usize>,
    pub hovered: Option<usize>,
    /// The register family under the pointer, highlighted everywhere.
    pub hovered_register: Option<String>,
    /// The source line the editor's cursor is on.
    pub editor_line: Option<u32>,
    pub view: View,
    pub source: Option<Source>,
    /// The optimisation flags the code was built with ("-O2 -march=znver4").
    pub flags: String,
    pub ir: Lazy<Vec<IrRow>>,
    pub remarks: Lazy<Vec<Remark>>,
    /// The loop the analysis pane shows.
    pub loop_ix: Option<usize>,
    pub analyses: HashMap<usize, Lazy<Arc<Analysis>>>,
    pub compare: Option<(Variant, Lazy<Compared>)>,
    timings: HashMap<usize, Lazy<InsnInfo>>,
    pub install: Option<Install>,
    /// Profile samples per instruction: share of the profile.
    pub hot: Vec<f32>,
    pub hot_label: Option<SharedString>,
    /// The assembly pane in a dock, showing this: only then do the bands
    /// show.
    attached: Option<EntityId>,
    link: Option<EditorLink>,
    load_cancel: Option<Cancel>,
    /// Loads for the current listing (IR, remarks, timings, comparisons);
    /// dropped, so cancelled, when another function loads.
    tasks: Vec<Task<()>>,
    install_tasks: Vec<Task<()>>,
    load_task: Option<Task<()>>,
    analysis_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// Everything a request needs to find the code.
#[derive(Clone, Debug, Default)]
pub(crate) struct Request {
    /// A binary to read; else the project's build outputs are searched.
    pub binary: Option<PathBuf>,
    /// The source line whose function to show.
    pub source: Option<(PathBuf, u32)>,
    /// A function by name (restoring a pane, or the function picker).
    pub function: Option<String>,
}

impl Disasm {
    pub(crate) fn new(deps: PaneDeps, cx: &mut Context<Self>) -> Self {
        let hot = super::hot_store(cx);
        let subscriptions = vec![cx.observe(&hot, |this, _, cx| this.refresh_hot(cx))];
        Self {
            deps,
            status: Status::Empty,
            binary: None,
            listing: None,
            rows: Vec::new(),
            inlined: Vec::new(),
            main_file: None,
            selected: None,
            hovered: None,
            hovered_register: None,
            editor_line: None,
            view: View::Asm,
            source: None,
            flags: String::new(),
            ir: Lazy::Idle,
            remarks: Lazy::Idle,
            loop_ix: None,
            analyses: HashMap::new(),
            compare: None,
            timings: HashMap::new(),
            install: None,
            hot: Vec::new(),
            hot_label: None,
            attached: None,
            link: None,
            load_cancel: None,
            tasks: Vec::new(),
            install_tasks: Vec::new(),
            load_task: None,
            analysis_task: None,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn root(&self, cx: &App) -> PathBuf {
        self.deps.project.read(cx).root().to_path_buf()
    }

    pub(crate) fn workspace(&self) -> WeakEntity<crate::workspace::Workspace> {
        self.deps.workspace.clone()
    }

    /// Load what `request` names.
    pub(crate) fn show(&mut self, request: Request, cx: &mut Context<Self>) {
        if let Some(cancel) = self.load_cancel.take() {
            cancel.cancel();
        }
        let Some(objdump) = tools::find(Tool::Objdump) else {
            self.status = Status::MissingTools;
            cx.notify();
            return;
        };
        let root = self.root(cx);
        // The run target the build pane has selected is the likeliest home.
        let selected = build::run_command(cx).ok().map(|command| command.program);
        let reuse = self.binary.clone();
        let cancel = Cancel::new();
        self.load_cancel = Some(cancel.clone());
        self.status = Status::Loading(match &request.source {
            Some((path, line)) => {
                format!("Finding line {line} of {} in the build…", path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default())
                    .into()
            }
            None => "Reading the binary…".into(),
        });
        cx.notify();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { resolve(&root, &request, selected, reuse, &objdump, &cancel) }).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok((binary, listing)) => this.set_listing(binary, listing, cx),
                Err(message) => {
                    this.status = Status::Error(message.into());
                    cx.notify();
                }
            });
        }));
    }

    /// Show function `index` of the current binary.
    pub(crate) fn show_function(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(binary) = self.binary.clone() else {
            return;
        };
        let Some(function) = binary.functions.get(index) else {
            return;
        };
        self.show(Request { binary: Some(binary.path.clone()), source: None, function: Some(function.name.clone()) }, cx);
    }

    /// Read the binary again (after a rebuild).
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let request = Request {
            binary: self.binary.as_ref().map(|binary| binary.path.clone()),
            source: None,
            function: self.listing.as_ref().map(|listing| listing.function.name.clone()),
        };
        self.binary = None;
        self.show(request, cx);
    }

    fn set_listing(&mut self, binary: Arc<Binary>, listing: Arc<Listing>, cx: &mut Context<Self>) {
        let same_function = self
            .listing
            .as_ref()
            .is_some_and(|old| old.function.name == listing.function.name && old.function.addr == listing.function.addr);
        self.binary = Some(binary);
        self.listing = Some(listing.clone());
        self.status = Status::Ready;
        self.main_file = listing.main_file().map(|(ix, _)| ix);
        if !same_function {
            self.selected = None;
            self.hovered = None;
            self.compare = None;
        }
        self.analyses.clear();
        self.tasks.clear();
        self.timings.clear();
        self.ir = Lazy::Idle;
        self.remarks = Lazy::Idle;
        self.build_rows(cx);
        self.read_inlined(cx);
        self.refresh_hot(cx);
        self.resolve_source(cx);
        self.link_editor(cx);
        self.loop_ix = listing.loop_for(self.selected_insn());
        self.analyze_current(cx);
        if self.view != View::Asm {
            self.load_view(cx);
        }
        cx.notify();
    }

    /// The instruction of the selected row.
    pub(crate) fn selected_insn(&self) -> Option<usize> {
        self.selected.and_then(|row| self.insn_of(row))
    }

    pub(crate) fn insn_of(&self, row: usize) -> Option<usize> {
        Some(self.rows.get(row)?.insn)
    }

    /// The build's profile for the header's tag: "release" or "debug" from
    /// where cargo put it, else what the compile command says.
    pub(crate) fn profile(&self) -> Option<SharedString> {
        let binary = self.binary.as_ref()?;
        let from_path = binary.path.parent().and_then(|dir| dir.file_name()).and_then(|name| name.to_str()).and_then(|name| match name {
            "release" => Some("release"),
            "debug" => Some("debug"),
            _ => None,
        });
        if let Some(profile) = from_path {
            return Some(profile.into());
        }
        match &self.source {
            Some(Source::Cargo { profile, .. }) if matches!(profile.as_str(), "dev" | "test") => Some("debug".into()),
            Some(Source::Cargo { profile, .. }) => Some(profile.clone().into()),
            _ => None,
        }
    }

    /// The note under the instructions (243109).
    pub(crate) fn footnote(&self) -> SharedString {
        footnote_text(&self.inlined).into()
    }

    /// Read which calls the compiler inlined into the function, for the
    /// footnote, as (line of the call, the function's own name).
    fn read_inlined(&mut self, cx: &mut Context<Self>) {
        self.inlined.clear();
        let (Some(binary), Some(listing)) = (self.binary.clone(), self.listing.clone()) else {
            return;
        };
        let main_file = self.main_file;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let inlined = cx
                .background_executor()
                .spawn(async move {
                    let mut calls: Vec<(u32, String)> = Vec::new();
                    for call in binary.inlined(&listing.function) {
                        let Some(ix) = listing.insns.partition_point(|insn| insn.addr <= call.addr).checked_sub(1) else {
                            continue;
                        };
                        if let Some((file, line)) = listing.lines[ix]
                            && Some(file) == main_file
                        {
                            let call = (line, last_name(&call.name));
                            if !calls.contains(&call) {
                                calls.push(call);
                            }
                        }
                    }
                    calls.sort();
                    calls
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.inlined = inlined;
                cx.notify();
            });
        }));
    }

    /// Lay the listing out as rows (see [`layout_rows`]).
    fn build_rows(&mut self, cx: &mut Context<Self>) {
        let Some(listing) = self.listing.clone() else {
            return;
        };
        self.rows = layout_rows(&listing, self.binary.as_deref(), self.main_file);
        cx.notify();
    }
}

/// The listing laid out as rows: each instruction with its address, its
/// operands as the design writes them, its jump or call target named, and
/// its source line's band.
pub(crate) fn layout_rows(listing: &Listing, binary: Option<&Binary>, main_file: Option<u32>) -> Vec<Row> {
    let mut bands: HashMap<(u32, u32), usize> = HashMap::new();
    listing
        .insns
        .iter()
        .enumerate()
        .map(|(ix, insn)| {
            let line = listing.lines[ix];
            let band = line.map(|key| {
                let next = bands.len();
                *bands.entry(key).or_insert(next) % BANDS
            });
            let line_label = line.map(|(file, number)| {
                if Some(file) == main_file {
                    SharedString::from(format!("line {number}"))
                } else {
                    let name = listing.files[file as usize].file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    SharedString::from(format!("{name}:{number}"))
                }
            });
            let flow = isa::flow(listing.arch, &insn.mnemonic, &insn.operands);
            Row {
                insn: ix,
                line,
                band,
                line_label,
                address: format!("{:x}", insn.addr).into(),
                mnemonic: insn.mnemonic.clone().into(),
                operands: compact_operands(&insn.operands).into(),
                target: target_label(insn, listing, binary),
                branch: matches!(flow, Flow::Jump | Flow::Branch | Flow::Call | Flow::Return),
            }
        })
        .collect()
}

/// The footnote: what the colours mean, then the calls inlined ("The push
/// on line 43 is inlined.").
pub(crate) fn footnote_text(inlined: &[(u32, String)]) -> String {
    const SHOWN: usize = 3;
    let mut text = "Colors pair each source line with the instructions built from it.".to_owned();
    if inlined.is_empty() {
        return text;
    }
    let mut parts: Vec<String> = inlined.iter().take(SHOWN).map(|(line, name)| format!("the {name} on line {line}")).collect();
    if inlined.len() > SHOWN {
        let more = inlined.len() - SHOWN;
        parts.push(if more == 1 { "1 more call".to_owned() } else { format!("{more} more calls") });
    }
    let listed = match parts.as_slice() {
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        [] => unreachable!("inlined is not empty"),
    };
    let verb = if inlined.len() == 1 { "is" } else { "are" };
    let mut sentence = format!("{listed} {verb} inlined.");
    sentence[..1].make_ascii_uppercase();
    text.push(' ');
    text.push_str(&sentence);
    text
}

/// Each source line's band and the band's lines, in the order the
/// instructions first reach them: the pairs the colours make.
pub(crate) fn line_bands(rows: &[Row], file: u32) -> Vec<(u32, usize)> {
    let mut seen: Vec<(u32, usize)> = Vec::new();
    for row in rows {
        if let (Some((f, line)), Some(band)) = (row.line, row.band)
            && f == file
            && !seen.iter().any(|(known, _)| *known == line)
        {
            seen.push((line, band));
        }
    }
    seen
}

impl Disasm {
    /// Find how to compile the function's code, for IR, remarks and
    /// comparisons (in the background: it may ask cargo).
    fn resolve_source(&mut self, cx: &mut Context<Self>) {
        let (Some(binary), Some(listing)) = (self.binary.clone(), self.listing.clone()) else {
            return;
        };
        let Some(main_file) = listing.main_file().map(|(_, path)| path.to_path_buf()) else {
            self.source = None;
            return;
        };
        let root = self.root(cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let source =
                cx.background_executor().spawn(async move { compile::source_for(&root, &binary, &listing.function, &main_file) }).await;
            let _ = this.update(cx, |this, cx| {
                this.flags = match &source {
                    Some(Source::C { command, .. }) => compile::c_flags(command),
                    Some(Source::Cargo { profile, .. }) => match profile.as_str() {
                        "dev" | "test" => "opt-level=0".to_owned(),
                        _ => "opt-level=3".to_owned(),
                    },
                    _ => String::new(),
                };
                this.source = source;
                // Remarks of one C/C++ file are quick: fetch them for the
                // editor's pills. Rust and Go build whole crates: on demand.
                if matches!(this.source, Some(Source::C { .. })) && this.remarks.is_idle() {
                    this.load_remarks(cx);
                }
                cx.notify();
            });
        }));
    }

    pub(crate) fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        if self.view == view {
            return;
        }
        self.view = view;
        self.load_view(cx);
        cx.notify();
    }

    fn load_view(&mut self, cx: &mut Context<Self>) {
        match self.view {
            View::Asm => {}
            View::Ir if self.ir.is_idle() => self.load_ir(cx),
            View::Remarks if self.remarks.is_idle() => self.load_remarks(cx),
            _ => {}
        }
    }

    fn load_ir(&mut self, cx: &mut Context<Self>) {
        let (Some(source), Some(listing)) = (self.source.clone(), self.listing.clone()) else {
            self.ir = Lazy::Failed(self.no_source_reason());
            return;
        };
        self.ir = Lazy::Loading;
        let cancel = self.load_cancel.clone().unwrap_or_default();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let function = listing.function.clone();
            let result = cx.background_executor().spawn(async move { compile::llvm_ir(&source, &function, &cancel) }).await;
            let _ = this.update(cx, |this, cx| {
                this.ir = match result {
                    Ok(lines) => Lazy::Ready(this.ir_rows(lines)),
                    Err(message) => Lazy::Failed(message.into()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// IR lines with the same bands as the assembly's source lines.
    fn ir_rows(&self, lines: Vec<IrLine>) -> Vec<IrRow> {
        let band_of: HashMap<u32, usize> = self
            .rows
            .iter()
            .filter_map(|row| {
                let (file, line) = row.line?;
                (Some(file) == self.main_file).then_some((line, row.band?))
            })
            .collect();
        lines
            .into_iter()
            .map(|line| IrRow { band: line.line.and_then(|number| band_of.get(&number).copied()), text: line.text.into(), line: line.line })
            .collect()
    }

    fn load_remarks(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else {
            self.remarks = Lazy::Failed(self.no_source_reason());
            return;
        };
        self.remarks = Lazy::Loading;
        let cancel = self.load_cancel.clone().unwrap_or_default();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { compile::remarks(&source, &cancel) }).await;
            let _ = this.update(cx, |this, cx| {
                this.remarks = match result {
                    Ok(remarks) => Lazy::Ready(remarks),
                    Err(message) => Lazy::Failed(message.into()),
                };
                this.decorate_editor(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn no_source_reason(&self) -> SharedString {
        let Some(listing) = &self.listing else {
            return "Nothing disassembled".into();
        };
        match listing.main_file() {
            Some((_, path)) => format!(
                "No compile command for {} (C/C++ need compile_commands.json; Rust a cargo project; Go a module)",
                path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
            )
            .into(),
            None => "The binary has no source lines for this function".into(),
        }
    }

    /// The remarks about the function's own lines, sorted by line.
    pub(crate) fn function_remarks(&self) -> Vec<&Remark> {
        let (Some(listing), Some(remarks)) = (&self.listing, self.remarks.ready()) else {
            return Vec::new();
        };
        let Some((file, path)) = listing.main_file() else {
            return Vec::new();
        };
        let span = self.line_span(file);
        let mut out: Vec<&Remark> =
            remarks.iter().filter(|remark| remark.is_for(path) && span.as_ref().is_some_and(|span| span.contains(&remark.line))).collect();
        out.sort_by_key(|remark| (remark.line, remark.col));
        out.dedup_by(|a, b| a.line == b.line && a.message == b.message);
        out
    }

    /// The lines of `file` the function's code comes from, first to last.
    fn line_span(&self, file: u32) -> Option<std::ops::RangeInclusive<u32>> {
        let listing = self.listing.as_ref()?;
        let lines = listing.lines.iter().flatten().filter(|(f, _)| *f == file).map(|(_, line)| *line);
        let (min, max) = lines.fold((u32::MAX, 0), |(min, max), line| (min.min(line), max.max(line)));
        // The signature sits a little above the first line of code.
        (max > 0).then(|| min.saturating_sub(3)..=max + 1)
    }

    pub(crate) fn select(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        if self.selected == row {
            return;
        }
        self.selected = row;
        if let Some(listing) = self.listing.clone() {
            let lp = listing.loop_for(self.selected_insn());
            if lp != self.loop_ix {
                self.loop_ix = lp;
                self.analyze_current(cx);
            }
        }
        self.decorate_editor(cx);
        cx.notify();
    }

    pub(crate) fn hover(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        if self.hovered != row {
            self.hovered = row;
            self.decorate_editor(cx);
            cx.notify();
        }
    }

    pub(crate) fn hover_register(&mut self, family: Option<String>, cx: &mut Context<Self>) {
        if self.hovered_register != family {
            self.hovered_register = family;
            cx.notify();
        }
    }

    /// Analyse the current loop (once per loop and listing).
    fn analyze_current(&mut self, cx: &mut Context<Self>) {
        let (Some(listing), Some(lp)) = (self.listing.clone(), self.loop_ix) else {
            return;
        };
        if self.analyses.contains_key(&lp) {
            return;
        }
        self.analyses.insert(lp, Lazy::Loading);
        let cancel = self.load_cancel.clone().unwrap_or_default();
        self.analysis_task = Some(cx.spawn(async move |this, cx| {
            let mca = tools::find(Tool::Mca);
            let analysis = cx.background_executor().spawn(async move { analysis::analyze(&listing, lp, mca.as_deref(), &cancel) }).await;
            let _ = this.update(cx, |this, cx| {
                this.analyses.insert(lp, Lazy::Ready(Arc::new(analysis)));
                this.decorate_editor(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The analysis of the current loop, once ready.
    pub(crate) fn analysis(&self) -> Option<&Arc<Analysis>> {
        self.loop_ix.and_then(|lp| self.analyses.get(&lp)).and_then(Lazy::ready)
    }

    pub(crate) fn analysis_loading(&self) -> bool {
        self.loop_ix.and_then(|lp| self.analyses.get(&lp)).is_some_and(|state| matches!(state, Lazy::Loading))
    }

    /// The current loop's instructions and the label of its header.
    pub(crate) fn loop_insns(&self) -> Option<(Vec<usize>, SharedString)> {
        let listing = self.listing.as_ref()?;
        let lp = self.loop_ix?;
        let (body, _) = listing.loop_body(lp);
        let header = listing.cfg.loops.get(lp)?.header;
        let label = listing
            .labels
            .get(header)
            .cloned()
            .flatten()
            .unwrap_or_else(|| format!("0x{:x}", listing.insns[listing.cfg.blocks[header].start].addr));
        Some((body, label.into()))
    }

    /// The insight about instruction `insn` in its loop, for the tooltip.
    pub(crate) fn insight(&self, insn: usize, cx: &App) -> Option<(String, InsightKind)> {
        let listing = self.listing.as_ref()?;
        let lp = listing.cfg.innermost_loop(insn)?;
        let analysis = self.analyses.get(&lp)?.ready()?;
        let (body, _) = listing.loop_body(lp);
        let position = body.iter().position(|&ix| ix == insn)?;
        let insns: Vec<&Insn> = body.iter().map(|&ix| &listing.insns[ix]).collect();
        let condition = analysis
            .facts
            .inner_branch
            .and_then(|branch| listing.lines[body[branch]])
            .and_then(|(file, line)| self.source_text(file, line, cx))
            .and_then(|text| analysis::branch_condition(&text));
        analysis::insight(listing.arch, analysis, &insns, position, condition.as_deref())
    }

    /// Line `line` of the listing's file `file`, from the linked editor or
    /// the disk.
    pub(crate) fn source_text(&self, file: u32, line: u32, cx: &App) -> Option<String> {
        let listing = self.listing.as_ref()?;
        let path = listing.files.get(file as usize)?;
        if let Some(link) = &self.link
            && same_path(&link.path, path)
            && let Some(editor) = link.editor.upgrade()
        {
            let rope = editor.read(cx).text();
            let row = line.checked_sub(1)? as usize;
            if row >= rope.lines_len() {
                return None;
            }
            return Some(rope.slice_line(row).to_string().trim_end_matches(['\n', '\r']).to_owned());
        }
        std::fs::read_to_string(path).ok()?.lines().nth(line.checked_sub(1)? as usize).map(str::to_owned)
    }

    /// The timing of instruction `insn`: from the loop's simulation when it
    /// has one, else llvm-mca on the instruction alone (fetched on demand).
    pub(crate) fn timing(&mut self, insn: usize, cx: &mut Context<Self>) -> Option<InsnInfo> {
        let listing = self.listing.clone()?;
        if let Some(lp) = listing.cfg.innermost_loop(insn)
            && let Some(analysis) = self.analyses.get(&lp).and_then(Lazy::ready)
            && let Some(report) = &analysis.mca
        {
            let (body, _) = listing.loop_body(lp);
            if let Some(position) = body.iter().position(|&ix| ix == insn)
                && let Some(info) = report.insns.get(position)
            {
                return Some(info.clone());
            }
        }
        match self.timings.get(&insn) {
            Some(Lazy::Ready(info)) => return Some(info.clone()),
            Some(_) => return None,
            None => {}
        }
        let mca = tools::find(Tool::Mca)?;
        self.timings.insert(insn, Lazy::Loading);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let arch = listing.arch;
            let result = cx
                .background_executor()
                .spawn(async move {
                    let one = [&listing.insns[insn]];
                    let asm = dove_disasm::mca::assembly(arch, &one);
                    dove_disasm::mca::run(&mca, arch, dove_disasm::mca::cpu_for(arch), &asm, 1, &Cancel::new())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let state = match result.ok().and_then(|report| report.insns.into_iter().next()) {
                    Some(info) => Lazy::Ready(info),
                    None => Lazy::Failed("llvm-mca could not time it".into()),
                };
                this.timings.insert(insn, state);
                cx.notify();
            });
        }));
        None
    }

    /// The CPU llvm-mca models ("Alder Lake").
    pub(crate) fn cpu_label(&self) -> Option<String> {
        if let Some(analysis) = self.analysis()
            && let Some(cpu) = &analysis.cpu
        {
            return Some(cpu.clone());
        }
        let arch = self.listing.as_ref()?.arch;
        let mca = tools::find(Tool::Mca)?;
        Some(match dove_disasm::mca::cpu_for(arch) {
            "native" => tools::host_cpu(&mca).map_or_else(|| "this CPU".to_owned(), |cpu| tools::cpu_label(&cpu)),
            other => tools::cpu_label(other),
        })
    }

    /// Build the code as `variant` and analyse the same loop there.
    pub(crate) fn compare(&mut self, variant: Variant, cx: &mut Context<Self>) {
        let (Some(source), Some(listing)) = (self.source.clone(), self.listing.clone()) else {
            return;
        };
        let rust = matches!(source, Source::Cargo { .. });
        let label: SharedString = variant.label(rust).into();
        // The loop to look for: its header's source line.
        let header_line = self.loop_ix.and_then(|lp| {
            let header = listing.cfg.loops.get(lp)?.header;
            listing.lines[listing.cfg.blocks[header].start]
        });
        let header_line = header_line.map(|(file, line)| (listing.files[file as usize].clone(), line));
        self.compare = Some((variant, Lazy::Loading));
        let cancel = self.load_cancel.clone().unwrap_or_default();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result =
                cx.background_executor().spawn(async move { compare_build(&source, variant, &listing, header_line, &cancel) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.compare.as_ref().is_some_and(|(current, _)| *current == variant) {
                    this.compare = Some((
                        variant,
                        match result {
                            Ok((analysis, note)) => {
                                Lazy::Ready(Compared { label: label.clone(), analysis: analysis.map(Arc::new), note: note.map(Into::into) })
                            }
                            Err(message) => Lazy::Failed(message.into()),
                        },
                    ));
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// The comparison builds offered, the button's first.
    pub(crate) fn variants(&self) -> Vec<Variant> {
        self.source.as_ref().map(|source| source.variants(&self.flags)).unwrap_or_default()
    }

    pub(crate) fn is_rust(&self) -> bool {
        matches!(self.source, Some(Source::Cargo { .. }))
    }

    /// Which tools are missing for the full view.
    pub(crate) fn missing_tools(&self) -> Vec<Tool> {
        [Tool::Objdump, Tool::Mca].into_iter().filter(|tool| tools::find(*tool).is_none()).collect()
    }

    /// Install the missing LLVM tools, visibly and stoppably.
    pub(crate) fn install_tools(&mut self, cx: &mut Context<Self>) {
        if self.install.as_ref().is_some_and(|install| install.error.is_none()) {
            return;
        }
        let Some(plan) = tools::install_plan(&self.missing_tools()) else {
            return;
        };
        let cancel = Cancel::new();
        self.install = Some(Install { plan: plan.clone(), cancel: cancel.clone(), started: Instant::now(), error: None });
        // A ticker redraws the elapsed time.
        self.install_tasks.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.install.as_ref().is_some_and(|install| install.error.is_none())
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
        self.install_tasks.push(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut command = process::hidden(&plan.program);
                    command.args(&plan.args);
                    process::run(&mut command, None, &cancel)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(output) if output.success => {
                        tools::rescan();
                        this.install = None;
                        if this.missing_tools().is_empty() || tools::find(Tool::Objdump).is_some() {
                            this.reload_after_install(cx);
                        }
                    }
                    Ok(output) => {
                        let message = objdump_first_line(&output.stderr, &output.stdout);
                        if let Some(install) = &mut this.install {
                            install.error = Some(message.into());
                        }
                    }
                    Err(process::RunError::Cancelled) => this.install = None,
                    Err(process::RunError::Spawn(message)) => {
                        if let Some(install) = &mut this.install {
                            install.error = Some(message.into());
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn cancel_install(&mut self, cx: &mut Context<Self>) {
        if let Some(install) = self.install.take() {
            install.cancel.cancel();
        }
        cx.notify();
    }

    fn reload_after_install(&mut self, cx: &mut Context<Self>) {
        self.analyses.clear();
        if self.listing.is_some() {
            self.reload(cx);
        } else if matches!(self.status, Status::MissingTools) {
            self.status = Status::Empty;
        }
    }

    /// Map the profile's samples onto the instructions.
    fn refresh_hot(&mut self, cx: &mut Context<Self>) {
        let samples: Option<Arc<HotSamples>> = super::hot_store(cx).read(cx).samples.clone();
        let (Some(binary), Some(listing), Some(samples)) = (self.binary.as_ref(), self.listing.as_ref(), samples) else {
            if !self.hot.is_empty() || self.hot_label.is_some() {
                self.hot.clear();
                self.hot_label = None;
                cx.notify();
            }
            return;
        };
        let Some(module) = samples.module(&binary.path) else {
            self.hot.clear();
            self.hot_label = None;
            cx.notify();
            return;
        };
        self.hot = listing.insns.iter().map(|insn| module.share(module.at(insn.addr.saturating_sub(binary.image_base)))).collect();
        if self.hot.iter().all(|share| *share == 0.) {
            self.hot.clear();
        }
        self.hot_label = Some(samples.label.clone().into());
        cx.notify();
    }

    /// Put the bands (and pills) in the source file's editor, while an
    /// assembly pane shows them.
    fn link_editor(&mut self, cx: &mut Context<Self>) {
        let (Some(_), Some(listing)) = (self.attached, self.listing.clone()) else {
            self.unlink_editor(cx);
            return;
        };
        let Some((_, path)) = listing.main_file() else {
            self.unlink_editor(cx);
            return;
        };
        let path = path.to_path_buf();
        if self.link.as_ref().is_some_and(|link| same_path(&link.path, &path) && link.file.upgrade().is_some()) {
            self.decorate_editor(cx);
            return;
        }
        self.unlink_editor(cx);
        let Some(workspace) = self.deps.workspace.upgrade() else {
            return;
        };
        let Some(file) = workspace.read(cx).file_panel(&path, cx) else {
            return;
        };
        let editor = file.read(cx).editor().clone();
        let (backgrounds, bars, annotations) = editor.update(cx, |editor, cx| {
            (
                editor.create_line_backgrounds_collection(Vec::new(), cx),
                editor.create_gutter_decorations_collection(Vec::new(), cx),
                editor.create_line_annotations_collection(Vec::new(), cx),
            )
        });
        let observe = cx.observe(&editor, |this, editor, cx| {
            let line = editor.read(cx).cursor_position().line + 1;
            if this.editor_line != Some(line) {
                this.editor_line = Some(line);
                cx.notify();
            }
        });
        self.link = Some(EditorLink {
            file: file.downgrade(),
            path,
            editor: editor.downgrade(),
            backgrounds: LineFade::new(backgrounds),
            bars,
            annotations,
            _observe: observe,
        });
        self.decorate_editor(cx);
    }

    /// Link the source file's editor again (a file pane just opened, or
    /// reopened, may show the function's source).
    pub(crate) fn relink(&mut self, cx: &mut Context<Self>) {
        self.link_editor(cx);
    }

    /// The bands fade out, then go; the pills go.
    fn unlink_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(link) = self.link.take() {
            link.backgrounds.dispose(cx);
            link.bars.dispose(cx);
            link.annotations.dispose(cx);
        }
    }

    /// Assembly pane `pane` went into a dock: the bands may show (once
    /// linked; see [`super::relink_later`]).
    pub(crate) fn attach(&mut self, pane: EntityId) {
        self.attached = Some(pane);
    }

    /// Assembly pane `pane` left: take the editor's bands and pills away
    /// and stop loading. Nothing links again until a pane is back. A pane
    /// other than the one showing the session changes nothing.
    pub(crate) fn detach(&mut self, pane: EntityId, cx: &mut Context<Self>) {
        if self.attached != Some(pane) {
            return;
        }
        self.attached = None;
        self.unlink_editor(cx);
        if let Some(cancel) = self.load_cancel.take() {
            cancel.cancel();
        }
    }

    /// The editor's bands (the focused line's stronger) and its pills: the
    /// compiler's missed vectorizations, else what the loop analysis found.
    fn decorate_editor(&mut self, cx: &mut Context<Self>) {
        let (Some(link), Some(listing)) = (&self.link, self.listing.clone()) else {
            return;
        };
        let Some(editor) = link.editor.upgrade() else {
            return;
        };
        let Some(file) = listing.files.iter().position(|path| same_path(path, &link.path)) else {
            return;
        };
        let file = file as u32;
        let t = tokens(cx);
        let focus_line = self
            .hovered
            .or(self.selected)
            .and_then(|row| self.rows.get(row))
            .and_then(|row| row.line)
            .filter(|(f, _)| *f == file)
            .map(|(_, line)| line);
        let rope = editor.read(cx).text().clone();
        let range_of = |line: u32| -> Option<Range<usize>> {
            let row = line.checked_sub(1)? as usize;
            (row < rope.lines_len()).then(|| rope.line_start_offset(row)..rope.line_end_offset(row))
        };
        let pairs = line_bands(&self.rows, file);
        let mut backgrounds: Vec<LineBackground> = pairs
            .iter()
            .filter_map(|(line, band)| {
                let color = if Some(*line) == focus_line { band_emphasis(*band, &t) } else { band_color(*band, &t) };
                Some(LineBackground::new(range_of(*line)?, color))
            })
            .collect();
        backgrounds.sort_by_key(|background| background.range().start);
        // The matching bar in the gutter, as the instructions have it.
        let mut bars: Vec<GutterDecoration> = pairs
            .iter()
            .filter_map(|(line, band)| Some(GutterDecoration::new(range_of(*line)?).with_color(band_solid(*band, &t))))
            .collect();
        bars.sort_by_key(|bar| bar.range().start);
        // Pills: missed vectorization remarks on the function's lines.
        let mut pills: Vec<(u32, String)> = self
            .function_remarks()
            .into_iter()
            .filter(|remark| remark.kind != RemarkKind::Passed)
            .filter_map(|remark| Some((remark.line, compile::short_remark(remark)?)))
            .collect();
        if pills.is_empty() {
            // From the instructions: a scalar loop kept so by a branch.
            for (lp, state) in &self.analyses {
                let Some(analysis) = state.ready() else {
                    continue;
                };
                let (body, _) = listing.loop_body(*lp);
                let insns: Vec<&Insn> = body.iter().map(|&ix| &listing.insns[ix]).collect();
                for (position, &insn) in body.iter().enumerate() {
                    if let Some((_, InsightKind::BranchKeepsScalar)) = analysis::insight(listing.arch, analysis, &insns, position, None)
                        && let Some((f, line)) = listing.lines[insn]
                        && f == file
                    {
                        pills.push((line, "not vectorized: branch".to_owned()));
                        break;
                    }
                }
            }
        }
        pills.sort();
        pills.dedup_by_key(|(line, _)| *line);
        let annotations: Vec<LineAnnotation> = pills
            .into_iter()
            .filter_map(|(line, text)| Some(LineAnnotation::new(range_of(line)?, DiagnosticSeverity::Warning, text)))
            .collect();
        link.backgrounds.set(backgrounds, cx);
        link.bars.set(bars, cx);
        link.annotations.set(annotations, cx);
    }

    /// Put the editor's cursor on the source line of `row`.
    pub(crate) fn reveal_source(&self, row: usize, window: &mut Window, cx: &mut App) {
        let Some((file, line)) = self.rows.get(row).and_then(|row| row.line) else {
            return;
        };
        let Some(path) = self.listing.as_ref().and_then(|listing| listing.files.get(file as usize)).cloned() else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx));
        });
    }

    /// The function's source and assembly, for the agent.
    pub(crate) fn agent_prompt(&self, ask: &str, cx: &App) -> Option<String> {
        let listing = self.listing.as_ref()?;
        let (file, path) = listing.main_file()?;
        let span = self.line_span(file)?;
        let mut source = String::new();
        for line in span.clone() {
            if let Some(text) = self.source_text(file, line, cx) {
                source.push_str(&text);
                source.push('\n');
            }
        }
        let mut asm = String::new();
        for row in &self.rows {
            asm.push_str(&row.address);
            asm.push_str("  ");
            asm.push_str(&row.mnemonic);
            asm.push(' ');
            asm.push_str(&row.operand_text());
            if let Some(label) = &row.line_label {
                asm.push_str("    ; ");
                asm.push_str(label);
            }
            asm.push('\n');
        }
        let analysis = self.analysis().map(|analysis| {
            let facts = &analysis.facts;
            let mut text = format!("{} instructions, {} branches, {} loads", facts.instructions, facts.branches, facts.loads);
            if let Some(cycles) = analysis.cycles_per_iteration() {
                text.push_str(&format!(", {cycles:.2} cycles/iteration"));
            }
            if let Some(cpu) = &analysis.cpu {
                text.push_str(&format!(" on {cpu}"));
            }
            text
        });
        let place = self.deps.project.read(cx).relative(path).unwrap_or_else(|| path.to_string_lossy().into_owned());
        let lang = crate::panes::language_for(path);
        let mut prompt = format!(
            "{ask}\n\n`{}` in `{place}:{}-{}`, built with `{}`:\n\n```{lang}\n{source}```\n\nIts assembly ({}):\n\n```asm\n{asm}```\n",
            listing.function.name,
            span.start(),
            span.end(),
            if self.flags.is_empty() { "the project's flags" } else { &self.flags },
            listing.arch.label(),
        );
        if let Some(analysis) = analysis {
            prompt.push_str(&format!("\nThe hot loop: {analysis}.\n"));
        }
        Some(prompt)
    }
}

fn objdump_first_line(stderr: &str, stdout: &str) -> String {
    let text = if stderr.trim().is_empty() { stdout } else { stderr };
    text.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("The installer failed").to_owned()
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    dove_disasm::binary::normalize(a) == dove_disasm::binary::normalize(b)
}

/// Where a direct jump or call goes: an address inside this function, else
/// the function called by its short name ("Timer::reset", or
/// "Timer::reset+0x10" inside it), else the address.
fn target_label(insn: &Insn, listing: &Listing, binary: Option<&Binary>) -> Option<(SharedString, bool)> {
    let target = insn.target?;
    if listing.function.range().contains(&target) {
        return Some((format!("0x{target:x}").into(), false));
    }
    let named = binary.and_then(|binary| binary.function_at(target).map(|ix| &binary.functions[ix])).map(|function| {
        let name = short_name(&function.name);
        if function.addr == target { name } else { format!("{name}+0x{:x}", target - function.addr) }
    });
    Some(match named {
        Some(name) => (name.into(), true),
        None => (format!("0x{target:x}").into(), false),
    })
}

/// A function's name as the pane's header and call targets show it: the
/// type and the function ("GutterWatcher::schedule" for
/// "dove_git::gutter::GutterWatcher::schedule", "Queue::submit" for
/// "render::Queue::submit(render::Cmd)"), without generic arguments or
/// parameters.
pub(crate) fn short_name(name: &str) -> String {
    // Generic arguments and the parameter list, at any depth, go.
    let mut plain = String::with_capacity(name.len());
    let mut depth = 0usize;
    for ch in name.chars() {
        match ch {
            '<' | '(' => depth += 1,
            '>' | ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => plain.push(ch),
            _ => {}
        }
    }
    let parts: Vec<&str> = plain.split("::").map(str::trim).filter(|part| !part.is_empty()).collect();
    match parts.as_slice() {
        [] => name.to_owned(),
        [one] => (*one).to_owned(),
        [.., owner, function] => format!("{owner}::{function}"),
    }
}

/// The function's own name, for the tab ("schedule").
pub(crate) fn last_name(name: &str) -> String {
    let short = short_name(name);
    short.rsplit("::").next().unwrap_or(&short).to_owned()
}

/// Operand sizes llvm-objdump spells out ("qword ptr").
const SIZES: [&str; 10] = ["byte", "word", "dword", "qword", "tbyte", "fword", "oword", "xmmword", "ymmword", "zmmword"];

/// Operands as the design writes them: "rax, [rcx+0x48]" for llvm-objdump's
/// "rax, qword ptr [rcx + 0x48]", "[rdx+rax*8]" for "[rdx + 8*rax]". A
/// size stays where nothing else gives it (a memory operand with an
/// immediate, or alone).
pub(crate) fn compact_operands(operands: &str) -> String {
    let parts = split_top(operands);
    // A register operand gives the access's size.
    let sized_by_register = parts.len() > 1 && parts.iter().any(|part| !part.contains('[') && !is_number(part));
    let parts: Vec<String> = parts
        .into_iter()
        .map(|part| {
            let mut part = part.trim().to_owned();
            if sized_by_register
                && let Some(rest) = SIZES.iter().find_map(|size| part.strip_prefix(size).and_then(|rest| rest.strip_prefix(" ptr ")))
            {
                part = rest.to_owned();
            }
            compact_memory(&part)
        })
        .collect();
    parts.join(", ")
}

/// Operands split at the commas outside brackets.
fn split_top(operands: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    for (at, ch) in operands.char_indices() {
        match ch {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&operands[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    if !operands[start..].trim().is_empty() {
        parts.push(&operands[start..]);
    }
    parts
}

fn is_number(text: &str) -> bool {
    let text = text.trim().trim_start_matches('-');
    text.strip_prefix("0x").map_or_else(
        || !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()),
        |hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()),
    )
}

/// "[rdx + 8*rax - 0x10]" as "[rdx+rax*8-0x10]".
fn compact_memory(operand: &str) -> String {
    let Some(open) = operand.find('[') else {
        return operand.to_owned();
    };
    let Some(close) = operand[open..].find(']').map(|at| open + at) else {
        return operand.to_owned();
    };
    let inside: String = operand[open + 1..close].split_whitespace().collect();
    // Terms keep their signs: "rdx", "+8*rax", "-0x10".
    let mut terms: Vec<String> = Vec::new();
    for ch in inside.chars() {
        if (ch == '+' || ch == '-') && !terms.is_empty() {
            terms.push(ch.to_string());
        } else if let Some(last) = terms.last_mut() {
            last.push(ch);
        } else {
            terms.push(ch.to_string());
        }
    }
    let terms: Vec<String> = terms
        .into_iter()
        .map(|term| {
            let (sign, body) = match term.strip_prefix(['+', '-']) {
                Some(body) => (&term[..1], body),
                None => ("", term.as_str()),
            };
            match body.split_once('*') {
                // The scale after the register, as the design writes it.
                Some((scale, register)) if is_number(scale) && !is_number(register) => format!("{sign}{register}*{scale}"),
                _ => format!("{sign}{body}"),
            }
        })
        .collect();
    format!("{}[{}]{}", &operand[..open], terms.concat(), &operand[close + 1..])
}

/// Find the binary and function `request` names, and disassemble it.
fn resolve(
    root: &Path,
    request: &Request,
    selected: Option<PathBuf>,
    reuse: Option<Arc<Binary>>,
    objdump: &Path,
    cancel: &Cancel,
) -> Result<(Arc<Binary>, Arc<Listing>), String> {
    let open = |path: &Path| -> Option<Arc<Binary>> {
        if let Some(binary) = &reuse
            && same_path(&binary.path, path)
            && !binary.is_stale()
        {
            return Some(binary.clone());
        }
        Binary::open(path).ok().map(Arc::new)
    };
    let candidates: Vec<PathBuf> = match &request.binary {
        Some(binary) => vec![binary.clone()],
        None => build_outputs(root, request.source.as_ref().map(|(path, _)| path.as_path()), selected, cancel),
    };
    if candidates.is_empty() {
        return Err("No build of this code yet. Build it to see its machine code.".to_owned());
    }
    let mut first_binary = None;
    for path in &candidates {
        if cancel.is_cancelled() {
            return Err("Cancelled".to_owned());
        }
        let Some(binary) = open(path) else {
            continue;
        };
        let index = match (&request.function, &request.source) {
            (Some(name), _) => binary.functions.iter().position(|function| &function.name == name),
            (None, Some((source, line))) => binary.function_for_line(source, *line),
            (None, None) => None,
        };
        let Some(index) = index else {
            first_binary.get_or_insert(binary);
            continue;
        };
        let listing = Listing::load(&binary, index, objdump, cancel)?;
        return Ok((binary, Arc::new(listing)));
    }
    match (&request.source, first_binary) {
        (Some((source, line)), Some(binary)) => Err(match binary.debug {
            dove_disasm::binary::DebugInfo::None => format!(
                "{} has no debug info: build with -g (or debug = true) to map line {line} to code",
                binary.path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
            ),
            _ => format!(
                "No code for line {line} of {} in {} (inlined away, or not built into it)",
                source.file_name().map(|name| name.to_string_lossy()).unwrap_or_default(),
                binary.path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
            ),
        }),
        (None, Some(binary)) => Err(format!("{} has no function {}", binary.path.display(), request.function.as_deref().unwrap_or(""))),
        _ => Err(format!(
            "None of the build outputs is a native binary ({})",
            candidates
                .iter()
                .filter_map(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The executables the project builds, the selected run target first, then
/// the most recently built; for Go code, a build of the source's package.
fn build_outputs(root: &Path, source: Option<&Path>, selected: Option<PathBuf>, cancel: &Cancel) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if path.is_file() && !found.iter().any(|known| same_path(known, &path)) {
            found.push(path);
        }
    };
    if let Some(selected) = selected {
        push(selected);
    }
    if let Some(source) = source
        && source.extension().is_some_and(|ext| ext == "go")
        && let Some(binary) = go_build(root, source, cancel)
    {
        push(binary);
    }
    // The source's own build (the crate it is in), else the project's.
    let nearest = source
        .and_then(|source| source.ancestors().skip(1).take_while(|dir| dir.starts_with(root) && *dir != root).find_map(dove_build::detect));
    if let Some(project) = nearest.or_else(|| dove_build::detect(root)) {
        let options = project.run_options();
        let configs: Vec<Option<String>> =
            if options.configs.is_empty() { vec![None] } else { options.configs.iter().map(|config| Some(config.name.clone())).collect() };
        let mut outputs: Vec<PathBuf> = Vec::new();
        for target in &options.targets {
            for config in &configs {
                let selection = dove_build::Selection { target: Some(target.name.clone()), config: config.clone() };
                if let Ok(command) = options.run_command(&project, &selection)
                    && command.program.is_absolute()
                {
                    outputs.push(command.program);
                }
            }
        }
        // cargo builds both profiles' outputs in the same place.
        if matches!(project.system, dove_build::System::Cargo)
            && let Some(first) = outputs.first().cloned()
            && let (Some(dir), Some(name)) = (first.parent().and_then(Path::parent), first.file_name())
        {
            for profile in ["debug", "release"] {
                outputs.push(dir.join(profile).join(name));
            }
        }
        outputs.sort_by_key(|path| std::cmp::Reverse(std::fs::metadata(path).and_then(|meta| meta.modified()).ok()));
        for output in outputs {
            push(output);
        }
    }
    found
}

/// `go build` the package of `source` into dove's scratch folder (Go keeps
/// no binary after `go run`).
fn go_build(root: &Path, source: &Path, cancel: &Cancel) -> Option<PathBuf> {
    let go = dove_os::paths::find_program("go")?;
    let dir = source.parent()?;
    let relative = dir.strip_prefix(root).ok()?;
    let package =
        if relative.as_os_str().is_empty() { ".".to_owned() } else { format!("./{}", relative.to_string_lossy().replace('\\', "/")) };
    let out_dir = std::env::temp_dir().join("dove-disasm");
    std::fs::create_dir_all(&out_dir).ok()?;
    let name = format!(
        "{}{}",
        dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "main".into()),
        std::env::consts::EXE_SUFFIX
    );
    let out = out_dir.join(name);
    let mut command = process::hidden(go);
    command.args(["build", "-o"]).arg(&out).arg(&package).current_dir(root);
    let output = process::run(&mut command, None, cancel).ok()?;
    output.success.then_some(out)
}

/// Build `source` as `variant`, find the same function and the loop whose
/// header comes from `header_line`, and analyse it.
fn compare_build(
    source: &Source,
    variant: Variant,
    listing: &Listing,
    header_line: Option<(PathBuf, u32)>,
    cancel: &Cancel,
) -> Result<(Option<Analysis>, Option<String>), String> {
    let objdump = tools::find(Tool::Objdump).ok_or("llvm-objdump is not installed")?;
    let object = compile::compare_object(source, variant, cancel)?;
    let other = Binary::open(&object)?;
    let wanted = dove_disasm::binary::strip_rust_hash(&listing.function.name);
    let function = other
        .functions
        .iter()
        .find(|function| dove_disasm::binary::strip_rust_hash(&function.name) == wanted)
        .ok_or_else(|| format!("{wanted} is not in the comparison build (inlined?)"))?
        .clone();
    let symbol = function.symbol.clone().ok_or("The comparison build has no symbol for it")?;
    let insns = objdump::disassemble_symbol(&objdump, &object, other.arch, &symbol, cancel)?;
    let compared = Listing::from_objdump(function, other.arch, insns);
    if compared.cfg.loops.is_empty() {
        return Ok((None, Some("no loop left: unrolled or vectorized away entirely".to_owned())));
    }
    // The loop whose header has the same source line, else the innermost.
    let lp = header_line
        .and_then(|(path, line)| {
            compared.cfg.loops.iter().position(|lp| {
                let start = compared.cfg.blocks[lp.header].start;
                compared.lines[start].is_some_and(|(file, number)| {
                    number == line && compared.files.get(file as usize).is_some_and(|other| other.file_name() == path.file_name())
                })
            })
        })
        .or_else(|| compared.loop_for(None));
    let Some(lp) = lp else {
        return Ok((None, Some("no matching loop".to_owned())));
    };
    let mca = tools::find(Tool::Mca);
    Ok((Some(analysis::analyze(&compared, lp, mca.as_deref(), cancel)), None))
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use core::prelude::v1::test;

    use dove_disasm::{Arch, binary::Function};

    /// `for (i = 0; i < n; i++) s += a[i];`, as llvm-objdump -l prints it.
    const LOOP: &str = "
0000000140001000 <sum(int const*, int)>:
; C:/p/sum.cpp:3
140001000:     \txor\teax, eax
140001002:     \txor\tecx, ecx
; C:/p/sum.cpp:4
140001004:     \tcmp\tecx, edx
140001006:     \tjge\t0x14000100f <sum(int const*, int)+0xf>
; C:/p/sum.cpp:5
140001008:     \tadd\teax, dword ptr [rdi + 4*rcx]
14000100b:     \tinc\tecx
14000100d:     \tjmp\t0x140001004 <sum(int const*, int)+0x4>
; C:/p/sum.cpp:6
14000100f:     \tret
";

    #[test]
    fn rows_pair_lines_with_bands_and_show_targets_as_the_design_does() {
        let function = Function { name: "sum(int const*, int)".to_owned(), symbol: None, addr: 0x140001000, size: 0x10 };
        let listing = Listing::from_objdump(function, Arch::X86_64, objdump::parse(LOOP, Arch::X86_64));
        assert_eq!(listing.insns.len(), 8);
        let main_file = listing.main_file().map(|(ix, _)| ix);
        let rows = layout_rows(&listing, None, main_file);
        assert_eq!(rows.len(), 8);

        // One band per source line, in the order the code reaches them.
        assert_eq!(rows[0].line_label.as_deref(), Some("line 3"));
        assert_eq!(rows[0].band, rows[1].band);
        assert_ne!(rows[1].band, rows[2].band);
        assert_eq!(rows[4].line_label.as_deref(), Some("line 5"));
        let pairs = line_bands(&rows, main_file.unwrap());
        assert_eq!(pairs, [(3, 0), (4, 1), (5, 2), (6, 3)]);

        // Address without 0x; the mnemonic alone; jumps inside the
        // function go to an address, in the branch colour.
        assert_eq!(rows[0].address.as_ref(), "140001000");
        assert_eq!(rows[0].mnemonic.as_ref(), "xor");
        assert!(!rows[0].branch);
        assert!(rows[3].branch && rows[7].branch);
        assert_eq!(rows[3].target, Some(("0x14000100f".into(), false)));
        assert_eq!(rows[4].operands.as_ref(), "eax, [rdi+rcx*4]");
    }

    #[test]
    fn operands_read_as_the_design_writes_them() {
        assert_eq!(compact_operands("rax, qword ptr [rcx + 0x48]"), "rax, [rcx+0x48]");
        assert_eq!(compact_operands("xmmword ptr [rdx + 8*rax], xmm0"), "[rdx+rax*8], xmm0");
        assert_eq!(compact_operands("rcx, [rbx + 0x58]"), "rcx, [rbx+0x58]");
        assert_eq!(compact_operands("qword ptr [rsp - 0x10], 0x0"), "qword ptr [rsp-0x10], 0x0");
        assert_eq!(compact_operands("dword ptr [rax]"), "dword ptr [rax]");
        assert_eq!(compact_operands("rsp, 0x30"), "rsp, 0x30");
        assert_eq!(compact_operands(""), "");
    }

    #[test]
    fn names_show_the_type_and_the_function() {
        assert_eq!(short_name("dove_git::gutter::GutterWatcher::schedule"), "GutterWatcher::schedule");
        assert_eq!(short_name("render::Queue::submit(render::Cmd)"), "Queue::submit");
        assert_eq!(short_name("<alloc::vec::Vec<T> as core::clone::Clone>::clone"), "clone");
        assert_eq!(short_name("core::ptr::drop_in_place<dove::App>"), "ptr::drop_in_place");
        assert_eq!(short_name("main"), "main");
        assert_eq!(last_name("dove_git::gutter::GutterWatcher::schedule"), "schedule");
    }
}
