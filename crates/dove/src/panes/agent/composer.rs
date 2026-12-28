//! The agent composer: the prompt input and what is docked around it.
//!
//! - Chips over the input: the current file and selection, offered by the
//!   pane and removable, then attachments: pasted images (saved to disk),
//!   files pasted from the file manager, dropped files and files picked
//!   with the paperclip, images as thumbnails.
//! - With the `voice` feature, dictation: the mic or Ctrl+Space held.
//! - Ctrl+Shift+K compacts the context.
//!
//! The agents panel's tasks use the redesign's chat box
//! ([`Composer::for_task`], [`TaskLook`], drawn in `task_look`): context
//! chips with "+ Context" and the context ring over the prompt, then Ask /
//! Always allow, the model, the mic and send (Stop while the task works),
//! and above the box the reply a message answers. It takes slash commands
//! ([`slash`]): `/resume [text]` asks for the chat history instead of
//! being sent.
//!
//! Every other place that writes to an agent (the
//! orchestration view, the desktop dock, a review thread's reply) uses the
//! composer as a [`SteerBox`] ([`Composer::steer_box`]): the chips, paste,
//! drop, the paperclip, the mic and the keys, and a send goes at once (a
//! steer while the agent works). With names given
//! ([`Composer::set_mentions`]) an `@` typed first offers them.
//!
//! The composer owns no session. It reports what the user does as
//! [`ComposerEvent`]s and is told the session's state through its setters.

mod attach;
mod keys;
mod mention;
mod slash;
mod task_look;
mod view;
#[cfg(feature = "voice")]
mod voice;

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use dove_agent::prompt::{
    CommandKind, SlashCommand, builtin_commands, discover_slash_commands_with_env, extract_inline_skills, find_command,
    format_command_prompt, format_inline_skills_prompt, parse_mcp_prompt_args,
};
use dove_agents::{Attachment, ContextBreakdown};
#[cfg(feature = "voice")]
use dove_voice::VoiceEvent;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, Paste, TextareaState};
use gpui_kit::*;

pub(crate) use self::attach::has_attachable_file;
#[cfg(feature = "voice")]
use self::voice::Dictation;
use self::{
    attach::Paste as Pasted,
    keys::{Key, KeyAction, KeyState, SendKind},
};
use super::code_context::{self, Quote};
use crate::tasks::Permission;
use crate::{project::NoticeLevel, theme::Tokens, workspace::notify};

/// The composer's key context.
const COMPOSER_CONTEXT: &str = "DoveComposer";
/// The key context of gpui-component's inputs, the prompt among them.
const INPUT_CONTEXT: &str = "Input";

/// How a steer box is drawn: chips over one row of the prompt, the
/// paperclip, the mic and send.
#[derive(Clone, Copy, Debug)]
pub struct SteerBox {
    /// The prompt grows to this many lines, then scrolls.
    pub lines: usize,
    /// Every size times this (the desktop dock's size setting); 1 elsewhere.
    pub scale: f32,
    /// In a rounded card of its own; without, bare in a row its host draws
    /// (a review thread's footer).
    pub framed: bool,
    /// Drawn before the prompt, coloured by the token it picks (the
    /// dock's sparkles in the accent, a review reply's muted arrow).
    pub icon: Option<(IconName, fn(&Tokens) -> Hsla)>,
}

/// What the redesign's chat box shows besides what every composer has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskLook {
    /// Ask or Always allow, for the task.
    pub permission: Permission,
    /// The model's name and its provider's logo ("Opus 5.5").
    pub model: Option<(SharedString, Option<&'static str>)>,
    /// The model can't be picked here (an agent's own chat shows the one
    /// the agent runs on): the pill opens nothing.
    pub model_fixed: bool,
    /// The reply the next message answers, quoted above the box: a short
    /// preview, and the whole text sent with the message.
    pub reply: Option<(SharedString, String)>,
    /// The flow the task runs ("Default team"), as a chip after the switch:
    /// the Agents tab's box only (39321).
    pub flow: Option<SharedString>,
    /// Whether `flow` represents "No flow" (renders the flow chip muted).
    pub flow_off: bool,
    /// Compact clickable "No flow" pill in the context row when flow is off
    /// (or turning off after this turn) on a composer without the bottom flow chip.
    pub flow_off_pill: Option<SharedString>,
    /// The selected/active model is an external ACP CLI agent, which enforces
    /// its own tool policy and does not run Dove's Guards or Hold.
    pub external_cli: bool,
    /// `/btw` is available (an open task chat, not the New task composer).
    pub allow_btw: bool,
    /// Showing an unpromoted `/btw` side thread: show a Promote to task action
    /// in the context row while keeping the normal Ask / Always allow switch.
    pub side_thread: bool,
}

/// What the composer needs from its pane.
#[derive(Clone)]
pub struct ComposerDeps {
    /// The session's folder: chip tooltips and selection mentions are
    /// relative to it.
    pub cwd: PathBuf,
    /// For the steer box's placeholder, "Steer Worker…".
    pub agent_name: SharedString,
}

/// A prompt waiting for the running turn to end.
#[derive(Clone, Debug, PartialEq)]
pub struct QueuedPrompt {
    pub text: String,
    pub attachments: Vec<Attachment>,
}

/// What the task box holds unsent: the text, the attachments, the lines
/// picked to ask about and the reply it answers. Each task keeps its own
/// ([`Composer::draft`], [`Composer::set_draft`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Draft {
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub quotes: Vec<Quote>,
    pub reply: Option<(SharedString, String)>,
}

impl Draft {
    /// Nothing typed, attached or quoted.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty() && self.quotes.is_empty() && self.reply.is_none()
    }
}

/// The context window as the ring shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextView {
    /// Fraction in use, 0..=1.
    pub used: f32,
    pub tokens: Option<u64>,
    pub window: Option<u64>,
    pub breakdown: Option<ContextBreakdown>,
    /// Where the session compacts itself (0..=1), when it does.
    pub compact_at: Option<f32>,
}

/// The current file, or a selection in it (1-based first and last line),
/// offered as a chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedChip {
    pub path: PathBuf,
    pub lines: Option<(u32, u32)>,
}

#[derive(Clone, Debug)]
pub enum ComposerEvent {
    /// Send `text` with `attachments`. `steer` (Ctrl+Enter while a turn
    /// runs) delivers it into the running turn; otherwise it starts a turn,
    /// or queues behind the running one.
    Submit { text: String, attachments: Vec<Attachment>, steer: bool },
    /// Stop the task (or the agent whose chat it is). `ask`: Esc asked for
    /// it, so the task asks first; Stop clicked stops at once.
    Stop { ask: bool },
    /// Open the model picker at [`Composer::model_anchor`].
    ModelPicker,
    /// Open the flow picker at [`Composer::flow_anchor`].
    FlowPicker,
    /// Compact the context now.
    Compact,
    /// The prompt (or the dictation holding the keys) took focus, or lost it.
    Focused(bool),
    /// The prompt is `/resume [text]` (`Some(text)`), or stopped being it
    /// (`None`): show the chat history filtered by `text`, or put it away.
    Resume(Option<String>),
    /// Enter on `/resume [text]`: open the chat the history highlights.
    ResumePick,
    /// The task box's Ask / Always allow was switched.
    PermissionPicked(Permission),
    /// "+ Context" was pressed: the menu of what can be attached, at
    /// [`Composer::add_anchor`].
    AddContext,
    /// The context ring was pressed: what fills the context, at
    /// [`Composer::ring_anchor`].
    ContextDetails,
    /// "Change the default" under the Ask / Always allow card.
    ChangeDefaultPermission,
    /// `/btw [text]` submitted: fork the current session into a side thread
    /// and ask `text` there without disturbing the running main task.
    Btw { text: String, attachments: Vec<Attachment> },
    /// "Promote to task" pressed in a `/btw` side thread's composer.
    PromoteSideThread,
}

/// A chip over the input.
struct Chip {
    source: ChipSource,
    name: SharedString,
    /// "L36-46" for a selection.
    lines: Option<SharedString>,
    /// Drawn as a thumbnail.
    image: Option<PathBuf>,
    /// Its mark when it is not a file's: a terminal, the problems, a
    /// symbol.
    icon: Option<IconName>,
    path: PathBuf,
    tooltip: SharedString,
    /// The hover group that shows its remove button.
    group: SharedString,
}

#[derive(Clone, Copy)]
enum ChipSource {
    Pinned(usize),
    Attached(usize),
    Quoted(usize),
}

/// The key that sends, as the keymap binds it, read when the keymap
/// changes.
#[derive(Default)]
struct KeyHints {
    /// Named in the send button's tooltip; `None` when no key sends.
    send: Option<Keystroke>,
    /// The keymap it was read from; `None` before the first reading.
    version: Option<KeymapVersion>,
    /// Read with the prompt's key contexts in the window (it had the
    /// focus), not with the composer's alone.
    exact: bool,
}

pub struct Composer {
    deps: ComposerDeps,
    /// Drawn and sent as a steer box; `None` in an agent chat.
    steer_box: Option<SteerBox>,
    /// A send can go (the dock has an agent to steer); else it waits.
    can_send: bool,
    /// Names an `@` typed first offers (the orchestration's workers).
    mentions: Vec<SharedString>,
    /// Those that match what is typed, shown over the input.
    mention_matches: Vec<SharedString>,
    /// All slash commands discovered for this composer's folder (built-ins,
    /// Dove & external tools' commands, skills, and connected MCP prompts).
    slash_catalog: Vec<SlashCommand>,
    /// Slash commands matching what is typed after `/` (the chat's composer only).
    slash_matches: Vec<SlashCommand>,
    /// Highlighted row index inside `slash_matches`.
    slash_selected: usize,
    /// Last slash query token seen by `update_slash` (used to distinguish
    /// typing changes from async catalog refreshes).
    slash_query: Option<String>,
    /// Start byte offset of the active `/` token (resetting dismissal when
    /// moving to a different `/` token in the prompt).
    slash_token_start: Option<usize>,
    /// Last input selection/caret triple observed for cursor-driven slash updates.
    slash_last_selection: Option<(usize, usize, usize)>,
    /// Whether the user explicitly moved selection in the current slash query
    /// (via Up/Down/Ctrl+P/Ctrl+N or pointer hover).
    slash_user_selected: bool,
    /// User pressed Esc to close the slash popup for the current `/` token.
    slash_dismissed: bool,
    /// Whether `/` was open on the previous edit (to rescan each time `/` opens).
    slash_was_open: bool,
    /// Scroll handle for the slash popup list.
    slash_scroll: ScrollHandle,
    /// Measured width of the composer container, written at layout so the
    /// slash popup switches cleanly between side-by-side and stacked detail.
    composer_width: std::rc::Rc<std::cell::Cell<Pixels>>,
    /// Background slash command scan.
    _slash_scan: Option<Task<()>>,
    /// In-flight MCP prompt fetch after submitting an MCP slash command.
    _mcp_prompt: Option<Task<()>>,
    /// The `/resume` filter last reported.
    resume_query: Option<String>,
    /// Prompt currently starts with `/btw` in a task chat: show fork-intent cue.
    btw_active: bool,
    input: Entity<TextareaState>,
    /// Holds focus while dictating, when the input isn't drawn, so Esc,
    /// Enter and the Ctrl+Space release still arrive.
    #[cfg(feature = "voice")]
    focus: FocusHandle,
    empty: bool,
    /// The send key, read from the keymap.
    key_hints: KeyHints,
    busy: bool,
    /// Since when the context is being compacted.
    compacting: Option<Instant>,
    context: Option<ContextView>,
    attachments: Vec<Attachment>,
    /// Lines picked in a diff, sent under the text ([`Self::attach_lines`]).
    quotes: Vec<Quote>,
    pinned: Vec<PinnedChip>,
    /// Offered chips the user removed; they stay hidden while offered.
    dismissed: Vec<PinnedChip>,
    chips: Vec<Chip>,
    #[cfg(feature = "voice")]
    dictation: Option<Dictation>,
    /// The model's window bounds, written at layout.
    model_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// The flow chip's window bounds, written at layout.
    flow_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Drawn as the agents panel's task box; `None` in a steer box.
    task: Option<TaskLook>,
    /// "+ Context" and the context ring's window bounds, written at layout:
    /// the menu and the context card open from them.
    add_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    ring_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// The pointer is over Ask / Always allow: the card saying what each
    /// does shows.
    permission_tip: [bool; 2],
    /// Whether the composer card handles file drops and shows its own drop
    /// highlight. Hosts that provide a panel-wide drop target (`TaskView`,
    /// `AgentsPanel`) turn this off so two outlines never show.
    own_drop_target: bool,
    /// Per-composer GPUI-free Vim modal engine adapter (#494).
    vim: crate::vim::GpuiEditorAdapter,
    vim_synced_enabled: bool,
    vim_timeout_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Composer {
    /// The composer of everywhere else you write to an agent: see the
    /// module docs. Its placeholder says "Steer <name>…".
    pub fn steer_box(deps: ComposerDeps, look: SteerBox, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(deps, Some(look), window, cx)
    }

    /// The agents panel's task box: see [`TaskLook`]. `placeholder` is the
    /// prompt's ("Ask AI, or describe a task").
    pub fn for_task(deps: ComposerDeps, placeholder: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::build(deps, None, window, cx);
        this.task = Some(TaskLook::default());
        let placeholder = SharedString::from(placeholder.to_string());
        this.input.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        this
    }

    fn build(deps: ComposerDeps, steer_box: Option<SteerBox>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lines = steer_box.map_or(8, |look| look.lines.max(1));
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, lines).submit_on_enter(true));
        let verb = if steer_box.is_some() { "Steer" } else { "Ask" };
        let placeholder = format!("{verb} {}…", deps.agent_name);
        input.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        #[cfg(feature = "voice")]
        let focus = cx.focus_handle();
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let (value, sel, cursor) = {
                        let state = input.read(cx);
                        (state.value(), state.selected_range(), state.cursor())
                    };
                    this.slash_last_selection = Some((sel.start, sel.end, cursor));
                    let slash_cursor = sel.is_empty().then_some(cursor);
                    let empty = value.trim().is_empty();
                    let matches = this.matches_for(&value);
                    let slash_changed = this.update_slash(&value, slash_cursor, cx);
                    let btw = this.allows_btw() && slash::btw_query(&value).is_some();
                    if empty != this.empty || matches != this.mention_matches || slash_changed || btw != this.btw_active {
                        this.empty = empty;
                        this.mention_matches = matches;
                        this.btw_active = btw;
                        cx.notify();
                    }
                    this.report_resume(&value, cx);
                }
                InputEvent::PressEnter { shift: false, secondary } => {
                    this.key(if *secondary { Key::CtrlEnter } else { Key::Enter }, window, cx);
                }
                InputEvent::Focus => {
                    cx.emit(ComposerEvent::Focused(true));
                }
                // Dictating moves the keys to the composer's own handle.
                InputEvent::Blur if !this.is_dictating() => cx.emit(ComposerEvent::Focused(false)),
                _ => {}
            }),
            cx.observe(&input, |this, input, cx| {
                if this.steer_box.is_some() {
                    return;
                }
                let (sel, cursor) = {
                    let state = input.read(cx);
                    (state.selected_range(), state.cursor())
                };
                let key = (sel.start, sel.end, cursor);
                if this.slash_last_selection == Some(key) {
                    return;
                }
                this.slash_last_selection = Some(key);
                let value = input.read(cx).value();
                let slash_cursor = sel.is_empty().then_some(cursor);
                if this.update_slash(&value, slash_cursor, cx) {
                    cx.notify();
                }
            }),
            #[cfg(feature = "voice")]
            cx.on_blur(&focus, window, |this, window, cx| {
                if !this.input.focus_handle(cx).is_focused(window) {
                    cx.emit(ComposerEvent::Focused(false));
                }
            }),
        ];
        let mut this = Self {
            deps,
            steer_box,
            can_send: true,
            mentions: Vec::new(),
            mention_matches: Vec::new(),
            slash_catalog: builtin_commands(),
            slash_matches: Vec::new(),
            slash_selected: 0,
            slash_query: None,
            slash_token_start: None,
            slash_last_selection: None,
            slash_user_selected: false,
            slash_dismissed: false,
            slash_was_open: false,
            slash_scroll: ScrollHandle::new(),
            composer_width: Default::default(),
            _slash_scan: None,
            _mcp_prompt: None,
            resume_query: None,
            btw_active: false,
            input,
            #[cfg(feature = "voice")]
            focus,
            empty: true,
            busy: false,
            compacting: None,
            key_hints: KeyHints::default(),
            context: None,
            attachments: Vec::new(),
            quotes: Vec::new(),
            pinned: Vec::new(),
            dismissed: Vec::new(),
            chips: Vec::new(),
            #[cfg(feature = "voice")]
            dictation: None,
            model_bounds: Default::default(),
            flow_bounds: Default::default(),
            task: None,
            add_bounds: Default::default(),
            ring_bounds: Default::default(),
            permission_tip: [false; 2],
            own_drop_target: true,
            vim: crate::vim::GpuiEditorAdapter::new(),
            vim_synced_enabled: false,
            vim_timeout_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        if this.steer_box.is_none() {
            this.rescan_slash(cx);
        }
        this
    }

    /// The task box's permission, model and reply.
    pub fn set_task_look(&mut self, look: TaskLook, cx: &mut Context<Self>) {
        if self.task.as_ref() != Some(&look) {
            self.task = Some(look);
            cx.notify();
        }
    }

    /// The task box's look as it stands.
    pub fn task_look(&self) -> Option<&TaskLook> {
        self.task.as_ref()
    }

    /// Quote `reply` above the box: the next message answers it.
    pub fn set_reply(&mut self, reply: Option<(SharedString, String)>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(look) = &mut self.task {
            look.reply = reply;
            self.focus(window, cx);
            cx.notify();
        }
    }

    /// Attach `paths` (files, folders), as a drop does.
    pub fn attach_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.add_paths(paths, cx);
        self.focus(window, cx);
    }

    /// Control whether the composer card handles file drops itself. Panel
    /// hosts that draw a panel-wide "Drop to attach" target turn this off.
    pub fn set_own_drop_target(&mut self, own: bool, cx: &mut Context<Self>) {
        if self.own_drop_target != own {
            self.own_drop_target = own;
            cx.notify();
        }
    }

    /// Ask for files (and optionally folders) to attach via the OS file picker.
    pub fn choose_files(&mut self, allow_directories: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_files(allow_directories, window, cx);
    }

    /// What is typed, as it stands.
    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// "+ Context"'s window bounds, for its menu.
    pub fn add_anchor(&self) -> Bounds<Pixels> {
        self.add_bounds.get()
    }

    /// The context ring's window bounds, for the card of what fills it.
    pub fn ring_anchor(&self) -> Bounds<Pixels> {
        self.ring_bounds.get()
    }

    // Setters.

    /// The prompt's placeholder ("Steer Flock…", "Ask Flock…").
    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = placeholder.into();
        self.input.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
    }

    /// Whether a send can go now; while not, send is dimmed and Enter
    /// keeps what is typed (the dock with no agent to steer).
    pub fn set_can_send(&mut self, can_send: bool, cx: &mut Context<Self>) {
        if self.can_send != can_send {
            self.can_send = can_send;
            cx.notify();
        }
    }

    /// A steer box's sizes times `scale` (the dock's size setting).
    pub fn set_scale(&mut self, scale: f32, cx: &mut Context<Self>) {
        if let Some(look) = &mut self.steer_box
            && look.scale != scale
        {
            look.scale = scale;
            cx.notify();
        }
    }

    /// The names an `@` typed first offers, completing to `@name `.
    pub fn set_mentions(&mut self, mentions: Vec<SharedString>, cx: &mut Context<Self>) {
        if self.mentions != mentions {
            self.mentions = mentions;
            self.mention_matches = self.matches_for(&self.input.read(cx).value());
            cx.notify();
        }
    }

    /// Put a send back (its host couldn't deliver it): the text before
    /// anything typed since, the attachments with those attached since.
    pub fn restore(&mut self, text: String, attachments: Vec<Attachment>, window: &mut Window, cx: &mut Context<Self>) {
        for attachment in attachments {
            self.add_attachment(attachment);
        }
        self.rebuild_chips();
        let typed = self.input.read(cx).value();
        let text = if typed.trim().is_empty() { text } else { format!("{text}\n{typed}") };
        self.set_text(text, window, cx);
    }

    /// Attach lines picked in a diff (Ask about the selection): a chip the
    /// send carries as the lines themselves, with their file and numbers.
    /// The prompt takes the keys, for the question about them.
    pub(crate) fn attach_lines(&mut self, quote: Quote, window: &mut Window, cx: &mut Context<Self>) {
        if !self.quotes.contains(&quote) {
            self.quotes.push(quote);
            self.rebuild_chips();
        }
        self.focus(window, cx);
        cx.notify();
    }

    /// Something is typed or attached: a draft its host keeps in view.
    pub fn has_draft(&self) -> bool {
        self.has_content()
    }

    /// What the box holds unsent, to keep while it shows another task.
    pub(crate) fn draft(&self, cx: &App) -> Draft {
        Draft {
            text: self.text(cx),
            attachments: self.attachments.clone(),
            quotes: self.quotes.clone(),
            reply: self.task.as_ref().and_then(|look| look.reply.clone()),
        }
    }

    /// Hold `draft` instead of what the box holds, without taking the keys.
    pub(crate) fn set_draft(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        let Draft { text, attachments, quotes, reply } = draft;
        self.attachments = attachments;
        self.quotes = quotes;
        if let Some(look) = &mut self.task {
            look.reply = reply;
        }
        self.rebuild_chips();
        self.put_text(text, window, cx);
        cx.notify();
    }

    /// A turn is running: Stop shows, Enter queues, Ctrl+Enter steers.
    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    /// The context is being compacted: sends queue.
    pub fn set_compacting(&mut self, compacting: bool, cx: &mut Context<Self>) {
        if compacting != self.compacting.is_some() {
            self.compacting = compacting.then(Instant::now);
            cx.notify();
        }
    }

    pub fn set_context(&mut self, context: Option<ContextView>, cx: &mut Context<Self>) {
        if self.context != context {
            self.context = context;
            cx.notify();
        }
    }

    /// The current file and selection, offered as chips.
    pub fn set_pinned(&mut self, pinned: Vec<PinnedChip>, cx: &mut Context<Self>) {
        if self.pinned == pinned {
            return;
        }
        self.dismissed.retain(|chip| pinned.contains(chip));
        self.pinned = pinned;
        self.rebuild_chips();
        cx.notify();
    }

    /// Replace the text (a rewound prompt coming back), caret at the end.
    pub fn set_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.put_text(text, window, cx);
        self.focus(window, cx);
        cx.notify();
    }

    fn put_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let caret = text.len();
        self.put_text_with_caret(text, caret, window, cx);
    }

    fn put_text_with_caret(&mut self, text: String, caret: usize, window: &mut Window, cx: &mut Context<Self>) {
        let caret = caret.min(text.len());
        self.empty = text.trim().is_empty();
        self.mention_matches = self.matches_for(&text);
        self.slash_last_selection = Some((caret, caret, caret));
        self.update_slash(&text, Some(caret), cx);
        self.report_resume(&text, cx);
        self.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.set_selected_range(caret..caret, cx);
        });
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(feature = "voice")]
        if self.is_dictating() {
            self.focus.focus(window, cx);
            return;
        }
        self.input.focus_handle(cx).focus(window, cx);
    }

    fn is_dictating(&self) -> bool {
        #[cfg(feature = "voice")]
        {
            self.dictation.is_some()
        }
        #[cfg(not(feature = "voice"))]
        {
            false
        }
    }

    /// The model pill's window bounds, to anchor the model picker.
    pub fn model_anchor(&self) -> Bounds<Pixels> {
        self.model_bounds.get()
    }

    /// The flow chip's window bounds, to anchor the flow picker.
    pub fn flow_anchor(&self) -> Bounds<Pixels> {
        self.flow_bounds.get()
    }

    // Keys and sending.

    fn has_content(&self) -> bool {
        !self.empty || !self.attachments.is_empty() || !self.quotes.is_empty()
    }

    fn can_compact(&self) -> bool {
        self.compacting.is_none() && self.context.is_some()
    }

    /// What a send does now: what the send button shows.
    fn send_kind(&self) -> SendKind {
        keys::send_kind(KeyState { busy: self.busy, sends_now: self.steer_box.is_some(), ..KeyState::default() })
    }

    /// Read the prompt's keys from the keymap when it changed, and again
    /// once the prompt has the focus: its key contexts are then the
    /// window's own, where a binding of the block around it counts too.
    fn sync_keys(&mut self, window: &Window, cx: &App) {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let version = Some(keymap.version());
        let focused = self.input.focus_handle(cx).is_focused(window);
        if self.key_hints.version == version && (self.key_hints.exact || !focused) {
            return;
        }
        // The window's key contexts are those of its last frame. A window
        // drawing its first (a project opened in a new window with its task
        // box focused) has none, and gpui asserts on reading its empty
        // dispatch tree; `frames_drawn` counts the frame being drawn.
        let framed = window.frames_drawn() > 1;
        let mut contexts = if focused && framed { window.context_stack() } else { Vec::new() };
        // Focused before its first frame, the prompt is not in the stack yet.
        let exact = contexts.last().is_some_and(|context| context.contains(INPUT_CONTEXT));
        if !exact {
            contexts = [COMPOSER_CONTEXT, INPUT_CONTEXT]
                .map(|name| {
                    let mut context = KeyContext::default();
                    context.add(name);
                    context
                })
                .into();
        }
        self.key_hints = KeyHints { send: keys::send_key(&keymap, &contexts), version, exact };
    }

    /// Act on `key`; false when it isn't the composer's to take.
    fn key(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let state = KeyState {
            busy: self.busy,
            has_content: self.has_content(),
            #[cfg(feature = "voice")]
            dictating: self.is_dictating(),
            sends_now: self.steer_box.is_some(),
        };
        match keys::key_action(key, state) {
            KeyAction::Ignore => return false,
            KeyAction::Submit { steer } => self.submit(steer, window, cx),
            #[cfg(feature = "voice")]
            KeyAction::FinishVoice => self.finish_dictation(false, cx),
            #[cfg(feature = "voice")]
            KeyAction::CancelVoice => self.cancel_dictation(window, cx),
        }
        true
    }

    /// Send the text, the attachments and the kept chips.
    fn submit(&mut self, steer: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_content() || !self.can_send {
            return;
        }
        let raw_text = self.input.read(cx).value().trim().to_string();
        // Built-in `/resume` acts on the chat; the agent never sees it.
        if self.steer_box.is_none() && slash::resume_query(&raw_text).is_some() {
            cx.emit(ComposerEvent::ResumePick);
            self.clear_slash_input(window, cx);
            self.report_resume("", cx);
            cx.notify();
            return;
        }
        let mut text = raw_text.clone();
        let mut is_btw = false;
        let mut extra_skill_attachments: Vec<Attachment> = Vec::new();
        let mut mcp_invocation: Option<(String, String, String, serde_json::Map<String, serde_json::Value>)> = None;
        let mut inline_scan_source: Option<String> = None;
        if self.steer_box.is_none() {
            let leading_matched = if let Some((cmd_name, raw_args)) = slash::parse_invocation(&raw_text)
                && let Some(cmd) = find_command(&self.slash_catalog, cmd_name).cloned()
            {
                match &cmd.kind {
                    CommandKind::BuiltIn if cmd.name == "btw" && self.allows_btw() => {
                        is_btw = true;
                        text = raw_args.to_string();
                        inline_scan_source = Some(text.clone());
                    }
                    CommandKind::BuiltIn if cmd.name == "compact" => {
                        self.run_compact_slash(window, cx);
                        return;
                    }
                    CommandKind::BuiltIn => {}
                    CommandKind::Template { .. } => {
                        if let Some(expanded) = format_command_prompt(&cmd, raw_args) {
                            text = expanded;
                        }
                        inline_scan_source = Some(raw_args.to_string());
                    }
                    CommandKind::Skill { path } => {
                        extra_skill_attachments.push(Attachment::from_path(path));
                        if let Some(expanded) = format_command_prompt(&cmd, raw_args) {
                            text = expanded;
                        }
                        inline_scan_source = Some(raw_args.to_string());
                    }
                    CommandKind::McpPrompt { server, prompt_name, arguments } => {
                        let parsed_args = parse_mcp_prompt_args(arguments, raw_args);
                        mcp_invocation = Some((cmd.invoke_name.clone(), server.clone(), prompt_name.clone(), parsed_args));
                    }
                }
                true
            } else {
                false
            };

            let scan_text = if leading_matched { inline_scan_source.as_deref() } else { Some(raw_text.as_str()) };
            if let Some(scan_text) = scan_text {
                let inline_skills: Vec<&SlashCommand> = extract_inline_skills(scan_text, &self.slash_catalog)
                    .into_iter()
                    .filter(|skill| {
                        let CommandKind::Skill { path } = &skill.kind else { return false };
                        !extra_skill_attachments.iter().any(|existing| existing.path == *path)
                    })
                    .collect();
                if !inline_skills.is_empty() {
                    for skill in &inline_skills {
                        if let CommandKind::Skill { path } = &skill.kind {
                            extra_skill_attachments.push(Attachment::from_path(path));
                        }
                    }
                    text = format_inline_skills_prompt(&text, &inline_skills);
                }
            }
        }
        let mut attachments = std::mem::take(&mut self.attachments);
        for skill_attachment in extra_skill_attachments {
            if !attachments.iter().any(|attachment| attachment.path == skill_attachment.path) {
                attachments.push(skill_attachment);
            }
        }
        let mut mentions = Vec::new();
        for chip in self.pinned.iter().filter(|chip| !self.dismissed.contains(chip)) {
            if !attachments.iter().any(|attachment| attachment.path == chip.path) {
                attachments.push(Attachment::from_path(&chip.path));
            }
            if let Some(lines) = chip.lines {
                mentions.push(selection_mention(&relative(&self.deps.cwd, &chip.path), lines));
            }
        }
        let quotes = std::mem::take(&mut self.quotes);
        let reply = self.task.as_mut().and_then(|look| look.reply.take());
        self.clear_slash_input(window, cx);
        self.mention_matches.clear();
        self.rebuild_chips();

        if let Some((invoke_name, server, prompt_name, parsed_args)) = mcp_invocation {
            let cwd = self.deps.cwd.clone();
            let this = cx.weak_entity();
            let fetch = cx
                .background_executor()
                .spawn(async move { dove_agents::native::get_mcp_prompt(&cwd, &server, &prompt_name, Some(parsed_args)) });
            self._mcp_prompt = Some(window.spawn(cx, async move |cx| {
                let outcome = fetch.await;
                let _ = cx.update(|window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this._mcp_prompt = None;
                        match outcome {
                            Ok(rendered) if !rendered.trim().is_empty() => {
                                let final_text = assemble_prompt_text(rendered, &mentions, &quotes, reply.as_ref());
                                cx.emit(ComposerEvent::Submit { text: final_text, attachments, steer });
                                cx.notify();
                            }
                            Ok(_) => {
                                notify(window, cx, NoticeLevel::Info, format!("MCP prompt `/{invoke_name}` returned no content."));
                            }
                            Err(err) => {
                                this.quotes = quotes;
                                if let Some(look) = &mut this.task {
                                    look.reply = reply;
                                }
                                this.restore(raw_text, attachments, window, cx);
                                notify(window, cx, NoticeLevel::Error, format!("Couldn't fetch `/{invoke_name}`: {err}"));
                            }
                        }
                    });
                });
            }));
            cx.notify();
            return;
        }

        let text = assemble_prompt_text(text, &mentions, &quotes, reply.as_ref());
        if is_btw {
            cx.emit(ComposerEvent::Btw { text, attachments });
        } else {
            cx.emit(ComposerEvent::Submit { text, attachments, steer });
        }
        cx.notify();
    }

    fn compact(&mut self, cx: &mut Context<Self>) {
        if self.can_compact() {
            cx.emit(ComposerEvent::Compact);
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        #[cfg(feature = "voice")]
        if keys::is_push_to_talk(keystroke) {
            cx.stop_propagation();
            if !event.is_held && !self.is_dictating() {
                self.start_dictation(true, window, cx);
            }
            return;
        }
        if keys::is_compact(keystroke) {
            if self.can_compact() {
                cx.stop_propagation();
                self.compact(cx);
            }
        } else if keystroke.key == "escape"
            && keystroke.modifiers.number_of_modifiers() == 0
            && (self.key(Key::Escape, window, cx) || self.task_escape(cx))
        {
            cx.stop_propagation();
        }
        #[cfg(feature = "voice")]
        if keystroke.key == "enter" && self.is_dictating() {
            // The input isn't drawn while dictating, so Enter lands here;
            // with or without Ctrl it finishes the dictation.
            if self.key(Key::Enter, window, cx) {
                cx.stop_propagation();
            }
        }
    }

    #[cfg(feature = "voice")]
    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "space" && self.dictation.as_ref().is_some_and(|dictation| dictation.push_to_talk) {
            cx.stop_propagation();
            self.finish_dictation(false, cx);
        }
    }

    #[cfg(feature = "voice")]
    fn modifiers_changed(&mut self, event: &ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !event.modifiers.control && self.dictation.as_ref().is_some_and(|dictation| dictation.push_to_talk) {
            self.finish_dictation(false, cx);
        }
    }

    // Slash commands.

    pub(super) fn slash_popup_open(&self) -> bool {
        self.steer_box.is_none() && !self.slash_dismissed && !self.slash_matches.is_empty()
    }

    fn allows_btw(&self) -> bool {
        self.steer_box.is_none() && self.task.as_ref().is_some_and(|look| look.allow_btw)
    }

    fn clear_slash_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.clean(window, cx));
        self.empty = true;
        self.btw_active = false;
        self.slash_matches.clear();
        self.slash_selected = 0;
        self.slash_query = None;
        self.slash_token_start = None;
        self.slash_last_selection = None;
        self.slash_user_selected = false;
        self.slash_dismissed = false;
        self.slash_was_open = false;
    }

    fn input_slash_cursor(&self, cx: &App) -> Option<usize> {
        let state = self.input.read(cx);
        state.selected_range().is_empty().then(|| state.cursor())
    }

    fn run_compact_slash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_slash_input(window, cx);
        if self.can_compact() {
            self.compact(cx);
        } else {
            notify(window, cx, NoticeLevel::Info, "Nothing to compact in this chat yet.");
            cx.notify();
        }
    }

    /// Rescan Dove/external command files, skills, and connected MCP prompts
    /// off the UI thread.
    fn rescan_slash(&mut self, cx: &mut Context<Self>) {
        let cwd = self.deps.cwd.clone();
        let scan = cx.background_executor().spawn(async move {
            let home = dove_home::home_dir().unwrap_or_default();
            let agent_dir = dove_agents::native::agent_dir().unwrap_or_else(|| home.join(".dove"));
            let codex_home = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
            let extra_dirs: Vec<PathBuf> = std::env::var_os("DOVE_COMMAND_DIRS")
                .map(|val| std::env::split_paths(&val).filter(|p| !p.as_os_str().is_empty()).collect())
                .unwrap_or_default();
            let mcp = dove_agents::native::mcp_prompts(&cwd);
            discover_slash_commands_with_env(&cwd, &home, &agent_dir, codex_home.as_deref(), &extra_dirs, &mcp)
        });
        let this = cx.weak_entity();
        self._slash_scan = Some(cx.spawn(async move |_, cx| {
            let found = scan.await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.slash_catalog = found;
                    this._slash_scan = None;
                    let value = this.input.read(cx).value();
                    let cursor = this.input_slash_cursor(cx);
                    if this.update_slash(&value, cursor, cx) {
                        cx.notify();
                    }
                });
            });
        }));
    }

    /// Recompute `slash_matches` for `text` at `cursor`; returns `true` when
    /// the visible list or selection changed. Rescans disk/MCP each time `/`
    /// opens.
    fn update_slash(&mut self, text: &str, cursor: Option<usize>, cx: &mut Context<Self>) -> bool {
        if self.steer_box.is_some() {
            return false;
        }
        let Some((cursor, active)) = cursor.and_then(|c| slash::active_token(text, c).map(|tok| (c, tok))) else {
            let changed = !self.slash_matches.is_empty() || self.slash_dismissed || self.slash_was_open;
            self.slash_dismissed = false;
            self.slash_was_open = false;
            self.slash_query = None;
            self.slash_token_start = None;
            self.slash_user_selected = false;
            self.slash_matches.clear();
            self.slash_selected = 0;
            return changed;
        };
        if !self.slash_was_open {
            self.slash_was_open = true;
            self.slash_dismissed = false;
            self.slash_user_selected = false;
            self.slash_token_start = Some(active.range.start);
            self.rescan_slash(cx);
        } else if self.slash_token_start != Some(active.range.start) {
            self.slash_token_start = Some(active.range.start);
            self.slash_dismissed = false;
            self.slash_user_selected = false;
        }
        let query_changed = self.slash_query.as_deref() != Some(active.query);
        if query_changed {
            self.slash_query = Some(active.query.to_owned());
            self.slash_user_selected = false;
        }
        if self.slash_dismissed {
            let changed = !self.slash_matches.is_empty();
            self.slash_matches.clear();
            return changed;
        }
        let prev_name =
            self.slash_user_selected.then(|| self.slash_matches.get(self.slash_selected).map(|cmd| cmd.invoke_name.clone())).flatten();
        let allow_btw = self.allows_btw();
        let next: Vec<SlashCommand> = slash::matches_at(text, cursor, &self.slash_catalog)
            .into_iter()
            .filter(|cmd| allow_btw || !(cmd.kind == CommandKind::BuiltIn && cmd.name == "btw"))
            .collect();
        let next_selected = prev_name
            .as_deref()
            .and_then(|name| next.iter().position(|cmd| cmd.invoke_name == name))
            .unwrap_or(0)
            .min(next.len().saturating_sub(1));
        let changed = next != self.slash_matches || next_selected != self.slash_selected;
        self.slash_matches = next;
        self.slash_selected = next_selected;
        changed
    }

    pub(super) fn slash_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.slash_matches.len();
        if len == 0 {
            return;
        }
        self.slash_selected = ((self.slash_selected as isize + delta).rem_euclid(len as isize)) as usize;
        self.slash_user_selected = true;
        self.scroll_slash_selected();
        cx.notify();
    }

    pub(super) fn slash_move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_dictating() || !self.slash_popup_open() {
            return;
        }
        self.slash_move(-1, cx);
        cx.stop_propagation();
    }

    pub(super) fn slash_move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_dictating() || !self.slash_popup_open() {
            return;
        }
        self.slash_move(1, cx);
        cx.stop_propagation();
    }

    pub(super) fn slash_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dictating() || !self.slash_popup_open() {
            return;
        }
        if let Some(cmd) = self.slash_matches.get(self.slash_selected).cloned() {
            self.pick_slash(cmd, false, window, cx);
        }
        cx.stop_propagation();
    }

    pub(super) fn slash_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dictating() || !self.slash_popup_open() || action.shift || action.secondary {
            return;
        }
        if let Some(cmd) = self.slash_matches.get(self.slash_selected).cloned() {
            self.pick_slash(cmd, true, window, cx);
        }
        cx.stop_propagation();
    }

    pub(super) fn slash_escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_dictating() || !self.slash_popup_open() {
            return;
        }
        self.dismiss_slash(cx);
        cx.stop_propagation();
    }

    fn dismiss_slash(&mut self, cx: &mut Context<Self>) {
        self.slash_dismissed = true;
        self.slash_user_selected = false;
        self.slash_matches.clear();
        cx.notify();
    }

    fn schedule_vim_timeout(&mut self, generation: u64, ms: u32, window: &mut Window, cx: &mut Context<Self>) {
        let weak_input = self.input.downgrade();
        self.vim_timeout_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(u64::from(ms))).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.vim.timeout_generation() != generation {
                    return;
                }
                if let Some(input) = weak_input.upgrade()
                    && this.vim.handle_timeout_textarea(&input, window, cx)
                {
                    cx.notify();
                }
            });
        });
    }

    /// Intercept Ctrl+P/Ctrl+N (and unbound Up/Down/Tab/Enter/Esc) while the
    /// slash popup is open; keymap-bound Input actions are captured via
    /// `capture_action` so GPUI action dispatch doesn't bypass us.
    ///
    /// When Vim mode is enabled in the composer, also enforces layered Escape
    /// fallthrough (slash popup -> popover -> Vim Insert/Visual/pending ->
    /// voice dictation -> busy task stop -> fallthrough) without shadowing
    /// composer app chords.
    pub(super) fn capture_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dictating() {
            return;
        }
        let ks = &event.keystroke;
        let no_mods = ks.modifiers.number_of_modifiers() == 0;
        let ctrl_only = ks.modifiers.control && !ks.modifiers.shift && !ks.modifiers.alt && !ks.modifiers.platform;
        if self.slash_popup_open() {
            if (no_mods && ks.key == "up") || (ctrl_only && ks.key.eq_ignore_ascii_case("p")) {
                self.slash_move(-1, cx);
                cx.stop_propagation();
                window.prevent_default();
            } else if (no_mods && ks.key == "down") || (ctrl_only && ks.key.eq_ignore_ascii_case("n")) {
                self.slash_move(1, cx);
                cx.stop_propagation();
                window.prevent_default();
            } else if no_mods && ks.key == "tab" {
                if let Some(cmd) = self.slash_matches.get(self.slash_selected).cloned() {
                    self.pick_slash(cmd, false, window, cx);
                }
                cx.stop_propagation();
                window.prevent_default();
            } else if no_mods && ks.key == "enter" {
                if let Some(cmd) = self.slash_matches.get(self.slash_selected).cloned() {
                    self.pick_slash(cmd, true, window, cx);
                }
                cx.stop_propagation();
                window.prevent_default();
            } else if no_mods && ks.key == "escape" {
                self.dismiss_slash(cx);
                cx.stop_propagation();
                window.prevent_default();
            }
            return;
        }

        if !crate::vim::is_vim_enabled(cx) || !self.input.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }

        // Never shadow composer app chords (`Ctrl+Space` push-to-talk, `Ctrl+Shift+K` compact).
        #[cfg(feature = "voice")]
        if keys::is_push_to_talk(ks) {
            return;
        }
        if keys::is_compact(ks) {
            return;
        }

        if no_mods && ks.key == "escape" {
            let escape_state = keys::ComposerEscapeState {
                slash_open: false,
                popover_open: self.permission_tip.contains(&true),
                vim_will_consume: self.vim.will_consume_escape(),
                #[cfg(feature = "voice")]
                dictating: false,
                busy: self.busy,
                is_task_box: self.task.is_some(),
            };
            match keys::composer_escape(escape_state) {
                keys::ComposerEscape::CloseSlashPopup => {
                    self.dismiss_slash(cx);
                    cx.stop_propagation();
                    window.prevent_default();
                }
                keys::ComposerEscape::ClosePopover => {
                    self.permission_tip = [false; 2];
                    cx.stop_propagation();
                    window.prevent_default();
                    cx.notify();
                }
                keys::ComposerEscape::VimConsume => {
                    let handled = self.vim.handle_key_down_textarea(event, &self.input, window, cx);
                    if let Some((generation, ms)) = self.vim.take_armed_timeout() {
                        self.schedule_vim_timeout(generation, ms, window, cx);
                    }
                    if handled {
                        cx.stop_propagation();
                        window.prevent_default();
                        cx.notify();
                    }
                }
                #[cfg(feature = "voice")]
                keys::ComposerEscape::CancelVoice => {}
                keys::ComposerEscape::StopTask | keys::ComposerEscape::Ignore => {}
            }
            return;
        }

        let handled = self.vim.handle_key_down_textarea(event, &self.input, window, cx);
        if let Some((generation, ms)) = self.vim.take_armed_timeout() {
            self.schedule_vim_timeout(generation, ms, window, cx);
        }
        if handled {
            cx.stop_propagation();
            window.prevent_default();
            cx.notify();
        }
    }

    fn scroll_slash_selected(&self) {
        // Group headers sit among the scrollable list's direct children; compute
        // the exact child index of `self.slash_selected` so scrolling tracks it.
        let mut child_ix = 0usize;
        for (_, items) in slash::grouped(&self.slash_matches) {
            child_ix += 1; // group header
            for (flat_ix, _) in items {
                if flat_ix == self.slash_selected {
                    self.slash_scroll.scroll_to_item(child_ix);
                    return;
                }
                child_ix += 1;
            }
        }
    }

    /// Tell the pane when the prompt becomes `/resume [text]`, changes its
    /// filter, or stops being it.
    fn report_resume(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.steer_box.is_some() {
            return;
        }
        let query = slash::resume_query(text).map(str::to_owned);
        if query != self.resume_query {
            self.resume_query = query.clone();
            cx.emit(ComposerEvent::Resume(query));
        }
    }

    /// Pick a slash command from the popup (via Enter, Tab, or click).
    pub(super) fn pick_slash(&mut self, cmd: SlashCommand, from_enter: bool, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.input.read(cx).value();
        let active = self.input_slash_cursor(cx).and_then(|cursor| slash::active_token(&current, cursor));
        let at_start = active.as_ref().is_none_or(|token| token.at_start);
        if at_start && cmd.kind == CommandKind::BuiltIn && cmd.name == "compact" {
            self.run_compact_slash(window, cx);
            return;
        }
        if at_start && cmd.kind == CommandKind::BuiltIn && cmd.name == "resume" {
            self.complete_slash("resume", window, cx);
            return;
        }
        let exact_match =
            active.as_ref().is_some_and(|token| token.query.eq_ignore_ascii_case(&cmd.invoke_name) && token.range.end == current.len());
        if from_enter && exact_match && cmd.argument_hint.is_none() {
            self.submit(false, window, cx);
            return;
        }
        self.complete_slash(&cmd.invoke_name, window, cx);
    }

    /// Complete the active `/` token in place to `/name `.
    fn complete_slash(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.input.read(cx).value();
        if let Some(active) = self.input_slash_cursor(cx).and_then(|cursor| slash::active_token(&current, cursor)) {
            let (next, caret) = slash::complete_at(&current, active.range, name);
            self.put_text_with_caret(next, caret, window, cx);
            self.focus(window, cx);
            cx.notify();
        } else {
            self.set_text(slash::complete(name), window, cx);
        }
    }

    // Mentions.

    fn matches_for(&self, text: &str) -> Vec<SharedString> {
        if self.mentions.is_empty() {
            return Vec::new();
        }
        mention::matches(text, &self.mentions)
    }

    /// Complete the `@` being typed to `@name `.
    fn complete_mention(&mut self, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.set_text(mention::complete(&name), window, cx);
    }

    // Chips and attachments.

    fn rebuild_chips(&mut self) {
        let cwd = &self.deps.cwd;
        let mut chips = Vec::with_capacity(self.pinned.len() + self.attachments.len() + self.quotes.len());
        let pinned = self
            .pinned
            .iter()
            .enumerate()
            .filter(|(_, chip)| !self.dismissed.contains(chip))
            .map(|(ix, chip)| (ChipSource::Pinned(ix), &chip.path, chip.lines, false));
        let attached = self
            .attachments
            .iter()
            .enumerate()
            .map(|(ix, attachment)| (ChipSource::Attached(ix), &attachment.path, None, attachment.is_image()));
        for (n, (source, path, lines, image)) in pinned.chain(attached).enumerate() {
            let name = path.file_name().map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy()).into_owned();
            chips.push(Chip {
                source,
                name: name.into(),
                lines: lines.map(lines_label),
                icon: None,
                image: image.then(|| path.clone()),
                path: path.clone(),
                tooltip: relative(cwd, path).into(),
                group: format!("composer-chip-{n}").into(),
            });
        }
        for (ix, quote) in self.quotes.iter().enumerate() {
            let (name, label, icon, tooltip) = quote_chip(quote);
            chips.push(Chip {
                source: ChipSource::Quoted(ix),
                name: name.into(),
                lines: Some(label.into()),
                icon,
                image: None,
                tooltip: tooltip.into(),
                path: PathBuf::from(&quote.excerpt.path),
                group: format!("composer-chip-{}", chips.len()).into(),
            });
        }
        self.chips = chips;
    }

    fn remove_chip(&mut self, source: ChipSource, cx: &mut Context<Self>) {
        match source {
            ChipSource::Pinned(ix) => {
                if let Some(chip) = self.pinned.get(ix) {
                    self.dismissed.push(chip.clone());
                }
            }
            ChipSource::Attached(ix) => {
                if ix < self.attachments.len() {
                    self.attachments.remove(ix);
                }
            }
            ChipSource::Quoted(ix) => {
                if ix < self.quotes.len() {
                    self.quotes.remove(ix);
                }
            }
        }
        self.rebuild_chips();
        cx.notify();
    }

    /// Attaches dropped or picked files (ones already attached or refused
    /// are skipped). The chat panel sends it the files dropped anywhere on
    /// it.
    pub(crate) fn add_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut added = false;
        for path in paths {
            if let Some(attachment) = attach::accept(&path, path.is_dir(), &self.attachments) {
                self.attachments.push(attachment);
                added = true;
            }
        }
        if added {
            self.rebuild_chips();
            cx.notify();
        }
    }

    fn add_attachment(&mut self, attachment: Attachment) {
        if !self.attachments.iter().any(|attached| attached.path == attachment.path) {
            self.attachments.push(attachment);
        }
    }

    /// Ctrl+V: an image or copied files attach; text goes to the input.
    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clipboard) = cx.read_from_clipboard() else {
            return;
        };
        match attach::paste_kind(clipboard.entries()) {
            Pasted::Text => {}
            Pasted::Files(paths) => {
                cx.stop_propagation();
                self.add_paths(paths, cx);
            }
            Pasted::Images(images) => {
                cx.stop_propagation();
                self.save_pasted(images, window, cx);
            }
        }
    }

    /// Write pasted images to disk off the main thread, then attach them.
    fn save_pasted(&mut self, images: Vec<Image>, window: &mut Window, cx: &mut Context<Self>) {
        let dir = attach::paste_dir();
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let saving =
            cx.background_spawn(async move { images.iter().map(|image| attach::save_image(image, &dir, &stamp)).collect::<Vec<_>>() });
        cx.spawn_in(window, async move |this, cx| {
            let saved = saving.await;
            this.update_in(cx, |this, window, cx| {
                for result in saved {
                    match result {
                        Ok(attachment) => this.add_attachment(attachment),
                        Err(error) => notify(window, cx, NoticeLevel::Error, format!("{error:#}")),
                    }
                }
                this.rebuild_chips();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The paperclip / "+ Context › Files and folders…": pick files to attach,
    /// starting in this session's project folder and blurring the chat box so
    /// keyboard input cannot leak behind the OS panel.
    fn pick_files(&mut self, allow_directories: bool, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        if dove_os::dialog::supported() {
            let owner = raw_window_handle::HasWindowHandle::window_handle(window).ok().map(|handle| handle.as_raw());
            let (tx, rx) = smol::channel::bounded(1);
            dove_os::dialog::open_paths(
                owner,
                dove_os::dialog::OpenOptions {
                    directory: Some(self.deps.cwd.clone()),
                    files: true,
                    directories: allow_directories,
                    multiple: true,
                    prompt: Some("Attach".into()),
                },
                move |result| {
                    let _ = tx.send_blocking(result);
                },
            );
            cx.spawn_in(window, async move |this, cx| match rx.recv().await {
                Ok(Ok(Some(paths))) => {
                    this.update_in(cx, |this, window, cx| {
                        this.add_paths(paths, cx);
                        this.focus(window, cx);
                    })
                    .ok();
                }
                Ok(Err(error)) => log::warn!("file picker: {error:#}"),
                _ => {}
            })
            .detach();
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: allow_directories,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| match picked.await {
            Ok(Ok(Some(paths))) => {
                this.update_in(cx, |this, window, cx| {
                    this.add_paths(paths, cx);
                    this.focus(window, cx);
                })
                .ok();
            }
            Ok(Err(error)) => log::warn!("file picker: {error:#}"),
            _ => {}
        })
        .detach();
    }
}

#[cfg(feature = "voice")]
impl Composer {
    fn start_dictation(&mut self, push_to_talk: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dictation.is_some() {
            return;
        }
        let stream = match voice::service(cx).start() {
            Ok(stream) => stream,
            Err(error) => {
                notify(window, cx, NoticeLevel::Error, format!("Voice input can't start: {error:#}"));
                return;
            }
        };
        let events = stream.events();
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this.update_in(cx, |this, window, cx| this.voice_event(event, window, cx)).is_err() {
                    return;
                }
            }
        });
        self.dictation = Some(Dictation {
            stream,
            started: Instant::now(),
            wave: voice::Wave::default(),
            partial: String::new(),
            download: None,
            push_to_talk,
            finishing: false,
            send_when_done: false,
            _events: task,
        });
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn voice_event(&mut self, event: VoiceEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dictation) = &mut self.dictation else {
            return;
        };
        match event {
            VoiceEvent::Level(level) => {
                if dictation.wave.push(level) {
                    cx.notify();
                }
            }
            VoiceEvent::Partial(text) => {
                dictation.partial = text;
                cx.notify();
            }
            VoiceEvent::Downloading { done, total } => {
                dictation.download = (done < total).then_some((done, total));
                cx.notify();
            }
            VoiceEvent::Final(text) => {
                let send = dictation.send_when_done;
                self.dictation = None;
                let typed = self.input.read(cx).value();
                self.set_text(voice::join(&typed, &text), window, cx);
                if send {
                    self.submit(false, window, cx);
                }
            }
            VoiceEvent::Error(message) => {
                self.dictation = None;
                // Refused by macOS: the toast opens the microphone's pane.
                if !crate::system_permissions::microphone_refused(message.clone().into(), window, cx) {
                    notify(window, cx, NoticeLevel::Error, message);
                }
                self.focus(window, cx);
                cx.notify();
            }
        }
    }

    /// Stop listening and transcribe; `send` sends the result.
    fn finish_dictation(&mut self, send: bool, cx: &mut Context<Self>) {
        if let Some(dictation) = &mut self.dictation {
            dictation.send_when_done |= send;
            if !dictation.finishing {
                dictation.finishing = true;
                dictation.stream.stop();
            }
            cx.notify();
        }
    }

    fn cancel_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dictation) = self.dictation.take() {
            dictation.stream.cancel();
            self.focus(window, cx);
            cx.notify();
        }
    }

    /// The mic button: start listening, or stop.
    fn toggle_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dictation.is_some() {
            self.finish_dictation(false, cx);
        } else {
            self.start_dictation(false, window, cx);
        }
    }
}

/// `path` relative to `cwd`, with forward slashes; absolute outside it.
fn relative(cwd: &Path, path: &Path) -> String {
    match path.strip_prefix(cwd) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// `text` as a markdown quote: every line led by "> " (blank lines a bare
/// ">"), so the passage a reply answers reaches the model marked as such.
pub(crate) fn quote_block(text: &str) -> String {
    text.trim()
        .lines()
        .map(|line| if line.trim().is_empty() { ">".to_string() } else { format!("> {line}") })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A quote's chip: its name, what follows the name, its icon (a file's
/// when `None`) and its tooltip. "cargo check · 12 lines", "Problems · 3",
/// "spawn L39-58", "gutter.rs L46-48". The chat's sent messages show the
/// same chips.
pub(crate) fn quote_chip(quote: &Quote) -> (String, String, Option<IconName>, String) {
    let Quote { excerpt, before, source } = quote;
    let lines = (excerpt.first as u32, excerpt.last as u32);
    match source {
        code_context::Source::Output => {
            let count = excerpt.last;
            let label = if count == 1 { "· 1 line".to_string() } else { format!("· {count} lines") };
            (excerpt.path.clone(), label, Some(IconName::Terminal), format!("The last output of {}", excerpt.path))
        }
        code_context::Source::Problems => (
            excerpt.path.clone(),
            format!("· {}", excerpt.last),
            Some(IconName::TriangleAlert),
            "The problems the editor reports".to_string(),
        ),
        code_context::Source::Symbol(symbol) => {
            (symbol.clone(), lines_label(lines).to_string(), Some(IconName::Braces), quote_tooltip(&excerpt.path, lines, false))
        }
        code_context::Source::Declaration => {
            (excerpt.path.clone(), String::new(), Some(IconName::Braces), "The language server's declaration".to_string())
        }
        code_context::Source::File => {
            let name =
                Path::new(&excerpt.path).file_name().map_or_else(|| excerpt.path.clone(), |name| name.to_string_lossy().into_owned());
            (name, lines_label(lines).to_string(), None, quote_tooltip(&excerpt.path, lines, *before))
        }
    }
}

/// "L36-46", or "L36" for one line.
fn lines_label((first, last): (u32, u32)) -> SharedString {
    if first == last { format!("L{first}") } else { format!("L{first}-{last}") }.into()
}

/// What a chip of quoted lines says under the pointer: "src/gutter.rs,
/// lines 36-46", and for lines a change removed, that they are from before
/// it.
fn quote_tooltip(path: &str, (first, last): (u32, u32), before: bool) -> String {
    let lines = if first == last { format!("line {first}") } else { format!("lines {first}-{last}") };
    if before { format!("{path}, {lines} before the change") } else { format!("{path}, {lines}") }
}

/// How a pinned selection is named in the sent text: "`src/gutter.rs:36-46`".
fn selection_mention(path: &str, (first, last): (u32, u32)) -> String {
    if first == last { format!("`{path}:{first}`") } else { format!("`{path}:{first}-{last}`") }
}

fn assemble_prompt_text(mut text: String, mentions: &[String], quotes: &[Quote], reply: Option<&(SharedString, String)>) -> String {
    if !mentions.is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&mentions.join("\n"));
    }
    let text = code_context::with_quotes(text, quotes);
    match reply {
        Some((_, quoted)) => format!("{}\n\n{text}", quote_block(quoted)),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use core::prelude::v1::test;
    use std::path::Path;

    use super::*;

    /// A window whose task box takes the focus as it is built, before the
    /// window's first frame (a project opened in a new window).
    struct Focused {
        composer: Entity<Composer>,
    }

    impl Render for Focused {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.composer.clone())
        }
    }

    #[test]
    fn a_task_box_focused_before_the_first_frame_draws_it() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            // Opening the window draws its first frame.
            cx.open_window(WindowOptions::default(), |window, cx| {
                let deps = ComposerDeps { cwd: PathBuf::new(), agent_name: "AI".into() };
                let composer = cx.new(|cx| Composer::for_task(deps, "Ask AI, or describe a task", window, cx));
                composer.update(cx, |composer, cx| composer.focus(window, cx));
                cx.new(|_| Focused { composer })
            })
            .expect("the test platform opens windows")
        });
        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    assert!(composer.read(cx).input.focus_handle(cx).is_focused(window), "the task box keeps the focus");
                    window.draw(cx).clear(cx);
                })
                .expect("the window is open");
            assert!(composer.read(cx).key_hints.exact, "from the second frame it reads the window's key contexts");
        });
    }

    #[test]
    fn a_reply_quotes_every_line_of_what_it_answers() {
        assert_eq!(quote_block("I split it into 4 steps.\n\nI'll ask first.\n"), "> I split it into 4 steps.\n>\n> I'll ask first.");
    }

    #[test]
    fn labels_selections() {
        assert_eq!(lines_label((36, 46)), "L36-46");
        assert_eq!(lines_label((7, 7)), "L7");
        assert_eq!(selection_mention("src/gutter.rs", (36, 46)), "`src/gutter.rs:36-46`");
        assert_eq!(quote_tooltip("src/gutter.rs", (36, 46), false), "src/gutter.rs, lines 36-46");
        assert_eq!(quote_tooltip("src/gutter.rs", (7, 7), true), "src/gutter.rs, line 7 before the change");
        let cwd = Path::new("C:/code/dove");
        assert_eq!(relative(cwd, &cwd.join("crates").join("gutter.rs")), "crates/gutter.rs");
    }

    #[test]
    fn slash_popup_navigates_with_keyboard_expands_templates_attaches_skills_and_runs_compact() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let cx = gpui_test::TestAppContext::single();
        let events: Rc<RefCell<Vec<ComposerEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let events_sub = events.clone();

        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let deps = ComposerDeps { cwd: PathBuf::new(), agent_name: "AI".into() };
                let composer = cx.new(|cx| Composer::for_task(deps, "Ask AI, or describe a task", window, cx));
                cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                    events_sub.borrow_mut().push(event.clone());
                })
                .detach();
                cx.new(|_| Focused { composer })
            })
            .expect("the test platform opens windows")
        });

        let skill_path = PathBuf::from("/tmp/skills/release/SKILL.md");
        let mut catalog = builtin_commands();
        catalog.push(SlashCommand {
            name: "review".into(),
            qualified_name: "claude:review".into(),
            invoke_name: "review".into(),
            description: "Review staged diff".into(),
            argument_hint: Some("[focus]".into()),
            group: "Claude Code".into(),
            source: "project".into(),
            source_prefix: "claude".into(),
            scope: dove_agent::prompt::CommandScope::Project,
            kind: CommandKind::Template {
                path: PathBuf::from(".claude/commands/review.md"),
                body: "Review $ARGUMENTS carefully.\n!`echo never-executed`".into(),
            },
            has_shell_injection: true,
        });
        catalog.push(SlashCommand {
            name: "release".into(),
            qualified_name: "skill:release".into(),
            invoke_name: "release".into(),
            description: "Cut a release".into(),
            argument_hint: None,
            group: "Skills".into(),
            source: "global".into(),
            source_prefix: "skill".into(),
            scope: dove_agent::prompt::CommandScope::Global,
            kind: CommandKind::Skill { path: skill_path.clone() },
            has_shell_injection: false,
        });

        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    composer.update(cx, |c, cx| {
                        c._slash_scan = None;
                        c.slash_catalog = catalog.clone();
                        c.context =
                            Some(ContextView { used: 0.4, tokens: Some(400), window: Some(1000), breakdown: None, compact_at: None });

                        // Typing `/` opens the popup with all 4 commands.
                        c.set_text("/".into(), window, cx);
                        assert!(c.slash_popup_open());
                        assert_eq!(c.slash_matches.len(), 4);
                        assert_eq!(c.slash_selected, 0);

                        let key = |spec: &'static str| KeyDownEvent {
                            keystroke: Keystroke::parse(spec).unwrap(),
                            is_held: false,
                            prefer_character_input: false,
                        };

                        // Down moves selection from /resume -> /compact, Enter runs /compact immediately.
                        c.capture_key_down(&key("down"), window, cx);
                        assert_eq!(c.slash_matches[c.slash_selected].invoke_name, "compact");
                        c.capture_key_down(&key("enter"), window, cx);
                        assert!(!c.slash_popup_open());
                        assert!(c.text(cx).is_empty());

                        // Esc dismisses the popup without clearing the typed text.
                        c.set_text("/rev".into(), window, cx);
                        assert!(c.slash_popup_open());
                        assert_eq!(c.slash_matches[0].invoke_name, "review");
                        c.capture_key_down(&key("escape"), window, cx);
                        assert!(!c.slash_popup_open());
                        assert_eq!(c.text(cx), "/rev");

                        // Tab completes `/rev` to `/review `, and submitting expands $ARGUMENTS safely.
                        c.slash_dismissed = false;
                        c.update_slash("/rev", Some(4), cx);
                        c.capture_key_down(&key("tab"), window, cx);
                        assert_eq!(c.text(cx), "/review ");

                        c.set_text("/review auth flow".into(), window, cx);
                        c.submit(false, window, cx);

                        // Submitting a skill attaches SKILL.md and references it in the prompt.
                        c.set_text("/release v0.2.0".into(), window, cx);
                        c.submit(false, window, cx);

                        // Mid-prompt `/` opens only skills, Tab completes in place, and submit attaches SKILL.md.
                        c.set_text("ship this using /".into(), window, cx);
                        assert!(c.slash_popup_open());
                        assert_eq!(c.slash_matches.len(), 1);
                        assert_eq!(c.slash_matches[0].invoke_name, "release");
                        c.capture_key_down(&key("tab"), window, cx);
                        assert_eq!(c.text(cx), "ship this using /release ");
                        assert!(!c.slash_popup_open());
                        c.submit(false, window, cx);
                    });
                })
                .expect("the window is open");
        });

        let captured = events.borrow();
        assert!(captured.iter().any(|e| matches!(e, ComposerEvent::Compact)), "expected Compact event: {captured:?}");
        let submits: Vec<(&str, &[Attachment])> = captured
            .iter()
            .filter_map(|e| match e {
                ComposerEvent::Submit { text, attachments, .. } => Some((text.as_str(), attachments.as_slice())),
                _ => None,
            })
            .collect();
        assert_eq!(submits.len(), 3, "expected template, leading skill, and inline skill submits: {submits:?}");
        assert!(submits[0].0.contains("Review auth flow carefully."), "{}", submits[0].0);
        assert!(submits[0].0.contains("did not execute them automatically"), "{}", submits[0].0);
        assert!(submits[0].0.contains("!`echo never-executed`"), "{}", submits[0].0);
        assert!(submits[1].0.contains("`release` skill"), "{}", submits[1].0);
        assert!(submits[1].0.contains("v0.2.0"), "{}", submits[1].0);
        assert!(submits[1].1.iter().any(|a| a.path == skill_path), "skill SKILL.md should be attached");
        assert!(submits[2].0.starts_with("ship this using /release"), "{}", submits[2].0);
        assert!(submits[2].0.contains("`release` skill"), "{}", submits[2].0);
        assert!(submits[2].1.iter().any(|a| a.path == skill_path), "inline skill SKILL.md should be attached");
    }

    #[test]
    fn slash_popup_intercepts_window_keystrokes_before_input_actions() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let cx = gpui_test::TestAppContext::single();
        let events: Rc<RefCell<Vec<ComposerEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let events_sub = events.clone();

        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let deps = ComposerDeps { cwd: PathBuf::new(), agent_name: "AI".into() };
                let composer = cx.new(|cx| Composer::for_task(deps, "Ask AI, or describe a task", window, cx));
                cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                    events_sub.borrow_mut().push(event.clone());
                })
                .detach();
                composer.update(cx, |c, cx| c.focus(window, cx));
                cx.new(|_| Focused { composer })
            })
            .expect("the test platform opens windows")
        });

        let mut catalog = builtin_commands();
        catalog.push(SlashCommand {
            name: "review".into(),
            qualified_name: "claude:review".into(),
            invoke_name: "review".into(),
            description: "Review staged diff".into(),
            argument_hint: Some("[focus]".into()),
            group: "Claude Code".into(),
            source: "project".into(),
            source_prefix: "claude".into(),
            scope: dove_agent::prompt::CommandScope::Project,
            kind: CommandKind::Template { path: PathBuf::from(".claude/commands/review.md"), body: "Review $ARGUMENTS".into() },
            has_shell_injection: false,
        });

        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    let press = |spec: &'static str, window: &mut Window, cx: &mut App| {
                        window.draw(cx).clear(cx);
                        window.dispatch_keystroke(Keystroke::parse(spec).unwrap(), cx);
                    };

                    composer.update(cx, |c, cx| {
                        c._slash_scan = None;
                        c.slash_catalog = catalog.clone();
                        c.context =
                            Some(ContextView { used: 0.4, tokens: Some(400), window: Some(1000), breakdown: None, compact_at: None });
                        c.set_text("/".into(), window, cx);
                    });

                    // Real GPUI dispatch: Down and Up move selection despite Input's MoveDown/MoveUp bindings.
                    press("down", window, cx);
                    assert_eq!(composer.read(cx).slash_matches[composer.read(cx).slash_selected].invoke_name, "compact");
                    press("up", window, cx);
                    assert_eq!(composer.read(cx).slash_matches[composer.read(cx).slash_selected].invoke_name, "resume");

                    // Real GPUI dispatch: Tab completes `/rev` to `/review ` and keeps focus in the prompt.
                    composer.update(cx, |c, cx| c.set_text("/rev".into(), window, cx));
                    press("tab", window, cx);
                    assert_eq!(composer.read(cx).text(cx), "/review ");
                    assert!(composer.read(cx).input.focus_handle(cx).is_focused(window), "Tab must not steal focus");

                    // Real GPUI dispatch: Enter on partial `/comp` picks `/compact` rather than submitting `/comp`.
                    composer.update(cx, |c, cx| c.set_text("/comp".into(), window, cx));
                    press("enter", window, cx);
                    assert!(!composer.read(cx).slash_popup_open());
                    assert!(composer.read(cx).text(cx).is_empty());

                    // Real GPUI dispatch: Escape closes popup without clearing typed text.
                    composer.update(cx, |c, cx| c.set_text("/rev".into(), window, cx));
                    press("escape", window, cx);
                    assert!(!composer.read(cx).slash_popup_open());
                    assert_eq!(composer.read(cx).text(cx), "/rev");
                })
                .expect("the window is open");
        });

        let captured = events.borrow();
        assert!(captured.iter().any(|e| matches!(e, ComposerEvent::Compact)), "expected Compact event: {captured:?}");
        assert!(
            !captured.iter().any(|e| matches!(e, ComposerEvent::Submit { .. })),
            "partial `/comp` + Enter must not submit literal text: {captured:?}"
        );
    }

    #[test]
    fn slash_popup_selects_top_match_on_async_rescan_unless_user_moved_selection() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let deps = ComposerDeps { cwd: PathBuf::new(), agent_name: "AI".into() };
                let composer = cx.new(|cx| Composer::for_task(deps, "Ask AI, or describe a task", window, cx));
                cx.new(|_| Focused { composer })
            })
            .expect("the test platform opens windows")
        });

        let standup = SlashCommand {
            name: "standup".into(),
            qualified_name: "dove:standup".into(),
            invoke_name: "standup".into(),
            description: "Summarize yesterday and today".into(),
            argument_hint: None,
            group: "Dove".into(),
            source: "global".into(),
            source_prefix: "dove".into(),
            scope: dove_agent::prompt::CommandScope::Global,
            kind: CommandKind::Template { path: PathBuf::from("standup.md"), body: "Standup".into() },
            has_shell_injection: false,
        };
        let summarize_pr = SlashCommand {
            name: "summarize_pr".into(),
            qualified_name: "localmcp:summarize_pr".into(),
            invoke_name: "summarize_pr".into(),
            description: "Summarize a pull request".into(),
            argument_hint: Some("<number>".into()),
            group: "MCP".into(),
            source: "localmcp".into(),
            source_prefix: "mcp:localmcp".into(),
            scope: dove_agent::prompt::CommandScope::Global,
            kind: CommandKind::McpPrompt { server: "localmcp".into(), prompt_name: "summarize_pr".into(), arguments: Vec::new() },
            has_shell_injection: false,
        };

        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    composer.update(cx, |c, cx| {
                        c._slash_scan = None;
                        c.slash_catalog = vec![standup.clone()];
                        c.set_text("/summ".into(), window, cx);
                        assert_eq!(c.slash_matches[c.slash_selected].invoke_name, "standup");

                        // Async rescan delivers higher-scoring `/summarize_pr`; selection stays at index 0.
                        c.slash_catalog = vec![standup.clone(), summarize_pr.clone()];
                        c.update_slash("/summ", Some(5), cx);
                        assert_eq!(c.slash_selected, 0);
                        assert_eq!(c.slash_matches[0].invoke_name, "summarize_pr");

                        // Once the user moves selection manually, an async rescan preserves their choice.
                        c.slash_move(1, cx);
                        assert_eq!(c.slash_matches[c.slash_selected].invoke_name, "standup");
                        c.update_slash("/summ", Some(5), cx);
                        assert_eq!(c.slash_matches[c.slash_selected].invoke_name, "standup");
                    });
                })
                .expect("the window is open");
        });
    }

    #[test]
    fn mid_prompt_slash_completes_in_place_tracks_caret_and_attaches_inline_skills_in_btw() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let cx = gpui_test::TestAppContext::single();
        let events: Rc<RefCell<Vec<ComposerEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let events_sub = events.clone();

        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let deps = ComposerDeps { cwd: PathBuf::new(), agent_name: "AI".into() };
                let composer = cx.new(|cx| Composer::for_task(deps, "Ask AI, or describe a task", window, cx));
                cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                    events_sub.borrow_mut().push(event.clone());
                })
                .detach();
                composer.update(cx, |c, cx| {
                    c.set_task_look(TaskLook { allow_btw: true, ..TaskLook::default() }, cx);
                    c.focus(window, cx);
                });
                cx.new(|_| Focused { composer })
            })
            .expect("the test platform opens windows")
        });

        let skill_path = PathBuf::from("/tmp/skills/release/SKILL.md");
        let mut catalog = builtin_commands();
        catalog.push(SlashCommand {
            name: "release".into(),
            qualified_name: "skill:release".into(),
            invoke_name: "release".into(),
            description: "Cut a release".into(),
            argument_hint: None,
            group: "Skills".into(),
            source: "global".into(),
            source_prefix: "skill".into(),
            scope: dove_agent::prompt::CommandScope::Global,
            kind: CommandKind::Skill { path: skill_path.clone() },
            has_shell_injection: false,
        });

        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    let key = |spec: &'static str| KeyDownEvent {
                        keystroke: Keystroke::parse(spec).unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    };

                    composer.update(cx, |c, cx| {
                        c._slash_scan = None;
                        c.slash_catalog = catalog.clone();

                        // Put caret right after `/rel` in the middle of a sentence.
                        c.put_text_with_caret("ship using /rel soon".into(), "ship using /rel".len(), window, cx);
                        assert!(c.slash_popup_open());
                        assert_eq!(c.slash_matches.len(), 1);
                        assert_eq!(c.slash_matches[0].invoke_name, "release");

                        // Enter completes in place rather than submitting while text follows the token.
                        c.capture_key_down(&key("enter"), window, cx);
                        assert_eq!(c.text(cx), "ship using /release soon");
                        assert!(!c.slash_popup_open());
                        assert_eq!(c.input.read(cx).cursor(), "ship using /release ".len());

                        // Moving caret into `/rel` opens the popup; moving out closes it via observer.
                        c.set_text("using /rel later".into(), window, cx);
                        assert!(!c.slash_popup_open());
                    });
                })
                .expect("the window is open");
        });
        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            let input = composer.read(cx).input.clone();
            input.update(cx, |input, cx| input.set_selected_range(10..10, cx));
        });
        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            assert!(composer.read(cx).slash_popup_open());
            let input = composer.read(cx).input.clone();
            input.update(cx, |input, cx| input.set_selected_range(0..0, cx));
        });
        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            assert!(!composer.read(cx).slash_popup_open());
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    // `/btw` with an inline skill attaches its SKILL.md on the Btw event.
                    composer.update(cx, |c, cx| {
                        c.set_text("/btw check this using /release".into(), window, cx);
                        c.submit(false, window, cx);
                    });
                })
                .expect("the window is open");
        });

        let captured = events.borrow();
        let btws: Vec<(&str, &[Attachment])> = captured
            .iter()
            .filter_map(|e| match e {
                ComposerEvent::Btw { text, attachments } => Some((text.as_str(), attachments.as_slice())),
                _ => None,
            })
            .collect();
        assert_eq!(btws.len(), 1, "expected Btw event with inline skill: {captured:?}");
        assert!(btws[0].0.starts_with("check this using /release"), "{}", btws[0].0);
        assert!(btws[0].0.contains("`release` skill"), "{}", btws[0].0);
        assert!(btws[0].1.iter().any(|a| a.path == skill_path), "inline skill SKILL.md should be attached to /btw");
    }

    fn dispatch_file_drop(paths: Vec<PathBuf>, position: Point<Pixels>, window: &mut Window, cx: &mut App) {
        window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Entered { position, paths: ExternalPaths(paths.into()) }), cx);
        window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Pending { position }), cx);
        window.draw(cx).clear(cx);
        window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Submit { position }), cx);
        window.draw(cx).clear(cx);
    }

    #[test]
    fn dropping_files_on_task_and_steer_composers_attaches_and_focuses() {
        let dir = std::env::temp_dir().join(format!("dove-composer-drop-test-{}", std::process::id()));
        let dll = dir.join("sample.dll");
        let subfolder = dir.join("nested");
        std::fs::create_dir_all(&subfolder).unwrap();
        std::fs::write(&dll, b"binary").unwrap();

        let cx = gpui_test::TestAppContext::single();
        let (task_win, steer_win) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            let task_win = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let deps = ComposerDeps { cwd: dir.clone(), agent_name: "AI".into() };
                    let composer = cx.new(|cx| Composer::for_task(deps, "Describe a new task, or ask AI", window, cx));
                    cx.new(|_| Focused { composer })
                })
                .expect("the test platform opens windows");
            let steer_win = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let deps = ComposerDeps { cwd: dir.clone(), agent_name: "Worker".into() };
                    let look = SteerBox { lines: 3, scale: 1., framed: true, icon: None };
                    let composer = cx.new(|cx| Composer::steer_box(deps, look, window, cx));
                    cx.new(|_| Focused { composer })
                })
                .expect("the test platform opens windows");
            (task_win, steer_win)
        });

        cx.update(|cx| {
            let task_composer = task_win.read(cx).expect("open").composer.clone();
            AnyWindowHandle::from(task_win)
                .update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    dispatch_file_drop(vec![subfolder.clone(), dll.clone()], point(px(60.), px(40.)), window, cx);
                    assert!(task_composer.read(cx).input.focus_handle(cx).is_focused(window));
                })
                .expect("open");
            let attached: Vec<PathBuf> = task_composer.read(cx).attachments.iter().map(|a| a.path.clone()).collect();
            assert_eq!(attached, vec![dll.clone()], "task composer attaches files and skips folders");

            let steer_composer = steer_win.read(cx).expect("open").composer.clone();
            AnyWindowHandle::from(steer_win)
                .update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    dispatch_file_drop(vec![dll.clone()], point(px(60.), px(24.)), window, cx);
                    assert!(steer_composer.read(cx).input.focus_handle(cx).is_focused(window));
                })
                .expect("open");
            let steer_attached: Vec<PathBuf> = steer_composer.read(cx).attachments.iter().map(|a| a.path.clone()).collect();
            assert_eq!(steer_attached, vec![dll.clone()], "steer composer attaches dropped files");
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_panel_takes_drop_when_composer_defers_own_drop_target() {
        struct PanelHost {
            composer: Entity<Composer>,
            host_drops: usize,
        }

        impl Render for PanelHost {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                gpui_kit::component::v_flex()
                    .id("host-panel")
                    .size_full()
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                        this.host_drops += 1;
                        this.composer.update(cx, |composer, cx| composer.attach_paths(paths.paths().to_vec(), window, cx));
                    }))
                    .child(div().flex_1())
                    .child(self.composer.clone())
            }
        }

        let dir = std::env::temp_dir().join(format!("dove-composer-host-drop-{}", std::process::id()));
        let file = dir.join("notes.txt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, b"hello").unwrap();

        let cx = gpui_test::TestAppContext::single();
        let win = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let deps = ComposerDeps { cwd: dir.clone(), agent_name: "AI".into() };
                let composer = cx.new(|cx| {
                    let mut composer = Composer::for_task(deps, "Describe a new task, or ask AI", window, cx);
                    composer.set_own_drop_target(false, cx);
                    composer
                });
                cx.new(|_| PanelHost { composer, host_drops: 0 })
            })
            .expect("the test platform opens windows")
        });

        cx.update(|cx| {
            let composer = win.read(cx).expect("open").composer.clone();
            AnyWindowHandle::from(win)
                .update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    // Drop in the empty area above the composer.
                    dispatch_file_drop(vec![file.clone()], point(px(60.), px(40.)), window, cx);
                })
                .expect("open");
            assert_eq!(win.read(cx).expect("open").host_drops, 1);
            assert_eq!(composer.read(cx).attachments.len(), 1);
            assert_eq!(composer.read(cx).attachments[0].path, file);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typing_after_clearing_or_shortening_multiline_prompt_does_not_crash() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let deps = ComposerDeps { cwd: PathBuf::new(), agent_name: "AI".into() };
                let composer = cx.new(|cx| Composer::for_task(deps, "Ask AI, or describe a task", window, cx));
                composer.update(cx, |c, cx| c.focus(window, cx));
                cx.new(|_| Focused { composer })
            })
            .expect("the test platform opens windows")
        });

        cx.update(|cx| {
            let composer = window.read(cx).expect("the window is open").composer.clone();
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    // Prepare the display map with a multi-line prompt whose second line is 73 bytes.
                    let second_line = "x".repeat(73);
                    let multiline = format!("first line\n{second_line}\nthird line");
                    composer.update(cx, |c, cx| c.set_text(multiline, window, cx));
                    window.draw(cx).clear(cx);

                    // Submitting clears the textarea to "" via whole-buffer replacement (`replace_rope`).
                    composer.update(cx, |c, cx| c.submit(false, window, cx));
                    window.draw(cx).clear(cx);
                    assert_eq!(composer.read(cx).input.read(cx).display_map().buffer_line_count(), 1);

                    // Typing a character after clearing must not slice stale ghost lines.
                    window.dispatch_keystroke(Keystroke::parse("a").unwrap(), cx);
                    window.draw(cx).clear(cx);
                    assert_eq!(composer.read(cx).text(cx), "a");
                    assert_eq!(composer.read(cx).input.read(cx).display_map().buffer_line_count(), 1);

                    // Replacing a multi-line prompt directly with a shorter 1-line draft (and via `set_rope`)
                    // must also drop all trailing rows from the display map.
                    composer.update(cx, |c, cx| c.set_text(format!("one\n{second_line}\nthree"), window, cx));
                    window.draw(cx).clear(cx);
                    composer.update(cx, |c, cx| {
                        c.set_draft(Draft { text: "short".into(), attachments: vec![], quotes: vec![], reply: None }, window, cx);
                    });
                    window.draw(cx).clear(cx);
                    assert_eq!(composer.read(cx).text(cx), "short");
                    assert_eq!(composer.read(cx).input.read(cx).display_map().buffer_line_count(), 1);

                    // `set_rope` shrinking from multi-line to 1 line on a prepared state.
                    composer.update(cx, |c, cx| {
                        c.set_text(format!("alpha\n{second_line}\ngamma"), window, cx);
                    });
                    window.draw(cx).clear(cx);
                    let input = composer.read(cx).input.clone();
                    input.update(cx, |input, cx| {
                        input.set_rope(gpui_kit::component::input::Rope::from("single"), window, cx);
                    });
                    window.draw(cx).clear(cx);
                    assert_eq!(composer.read(cx).text(cx), "single");
                    assert_eq!(composer.read(cx).input.read(cx).display_map().buffer_line_count(), 1);

                    // Select-all + Backspace on a multi-line prompt, then typing again.
                    composer.update(cx, |c, cx| {
                        c.set_text(format!("row1\n{second_line}\nrow3"), window, cx);
                    });
                    window.draw(cx).clear(cx);
                    let select_all = if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" };
                    window.dispatch_keystroke(Keystroke::parse(select_all).unwrap(), cx);
                    window.dispatch_keystroke(Keystroke::parse("backspace").unwrap(), cx);
                    window.draw(cx).clear(cx);
                    window.dispatch_keystroke(Keystroke::parse("b").unwrap(), cx);
                    window.draw(cx).clear(cx);
                    assert_eq!(composer.read(cx).text(cx), "b");
                    assert_eq!(composer.read(cx).input.read(cx).display_map().buffer_line_count(), 1);
                })
                .expect("the window is open");
        });
    }
}
