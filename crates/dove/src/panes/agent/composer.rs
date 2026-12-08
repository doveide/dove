//! The agent composer (Flock chat v2): the prompt input and everything
//! docked around it, as the frames draw them —
//! `design/dove-agent-chat-flock-v2-{dusk,ivory}.png`,
//! `…-v2-background-dusk.png`, `design/dove-composer-voice-dusk.png` and
//! `design/dove-context-ring-compaction-dusk.png`.
//!
//! - Chips over the input: the current file and selection, offered by the
//!   pane and removable, then attachments: pasted images (saved to disk),
//!   files pasted from the file manager, dropped files and files picked
//!   with the paperclip, images as thumbnails.
//! - The bar: the Ask / Edit / Auto approval mode, the model pill with its
//!   context ring (hover for what fills it and "Compact now", Ctrl+Shift+K),
//!   a "91% full · Compact now" chip from 85%, the key hint, paperclip, mic,
//!   and send. While a turn runs Stop sits beside send, send is Queue
//!   (what Enter does then) and the hint names the key that queues and the
//!   key that steers as the keymap binds them ([`keys::send_keys`]). While
//!   compacting the pill spins.
//! - Above the input: the messages sent while the agent worked, each with
//!   its state ([`Delivery`]): steers on their way (Steering, then
//!   Delivered until the agent goes on, or Not read when the turn ended
//!   first) and queued prompts (Queued, with Send now / edit / remove);
//!   then the approval dock (Enter takes the
//!   first allow, Esc denies). A guard's pause docks there as Continue /
//!   Change approach / Stop, with "Continuing in N s" while it counts down
//!   to going on by itself; Change approach opens a field for the new
//!   direction (and stops the countdown). An `ask` question docks with its
//!   choices, ticks and Send when it takes several, and "Other…", which
//!   opens a field for the user's own answer.
//! - Dictation: the mic or Ctrl+Space held; see [`voice`].
//!
//! Every other place that writes to an agent (a watch view's lead, the
//! orchestration view, the desktop dock, a review thread's reply) uses the
//! same composer as a [`SteerBox`] ([`Composer::steer_box`]): the chips,
//! paste, drop, the paperclip, the mic and the keys are the chat's; the
//! approval mode, the model pill, the queue and Stop are left out, and a
//! send goes at once (a steer while the agent works). With names given
//! ([`Composer::set_mentions`]) an `@` typed first offers them.
//!
//! The chat's composer (not a steer box) takes slash commands ([`slash`]):
//! `/resume [text]` asks for the chat history instead of being sent.
//!
//! The composer owns no session. It reports what the user does as
//! [`ComposerEvent`]s and is told the session's state through its setters.

mod attach;
mod keys;
mod mention;
mod ring;
mod slash;
mod view;
mod voice;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agent::ApprovalMode;
use dove_agents::{ApprovalKind, ApprovalOption, Attachment, ContextBreakdown, GuardAnswer, ask_reply};
use dove_voice::VoiceEvent;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState, Paste, TextareaState};
use gpui_kit::*;

use self::{
    attach::Paste as Pasted,
    keys::{Key, KeyAction, KeyState, SendKeys, SendKind},
    voice::Dictation,
};
use super::code_context::{self, Quote};
use crate::{
    agents::{Delivery, Route, Sent},
    project::NoticeLevel,
    theme::Tokens,
    workspace::notify,
};

/// The composer's key context.
const COMPOSER_CONTEXT: &str = "DoveComposer";
/// The key context of gpui-component's inputs, the prompt among them.
const INPUT_CONTEXT: &str = "Input";

/// How long the context card waits under the pointer before showing.
const TIP_DELAY: Duration = Duration::from_millis(350);
/// How long it stays after the pointer leaves, so the pointer can cross
/// from the pill to the card.
const TIP_GRACE: Duration = Duration::from_millis(250);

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

/// What the composer needs from its pane.
#[derive(Clone)]
pub struct ComposerDeps {
    /// The session's folder: chip tooltips and selection mentions are
    /// relative to it.
    pub cwd: PathBuf,
    /// For the default placeholder, "Ask Flock…".
    pub agent_name: SharedString,
}

/// A prompt waiting for the running turn to end.
#[derive(Clone, Debug, PartialEq)]
pub struct QueuedPrompt {
    pub text: String,
    pub attachments: Vec<Attachment>,
}

/// A pending approval, docked above the input.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalView {
    pub id: Arc<str>,
    /// The agent asking ("Worker"); `None` for the session's own agent.
    pub agent: Option<SharedString>,
    /// What it wants ("wants to run").
    pub title: SharedString,
    pub detail: Option<SharedString>,
    pub options: Vec<ApprovalOption>,
    /// A guard's pause ("Guard · same failing command ×5"): its options
    /// are Continue / Change approach / Stop, and Change approach takes a
    /// direction.
    pub guard: Option<SharedString>,
    /// When an unanswered guard pause goes on by itself (unix ms).
    pub expires_at: Option<i64>,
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

/// What the model pill shows.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelPill {
    /// The model's short id ("opus-5-5").
    pub label: SharedString,
    /// Its effort ("high").
    pub effort: Option<SharedString>,
    /// Its provider's logo, inside the context ring.
    pub logo: Option<&'static str>,
}

/// What the Flock flow chip shows (flow-design.md §2.4): the flow the chat
/// runs, "· this chat" when the chat picked it itself, and the menu.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowPill {
    /// "Reverse engineering", "Flock (default)".
    pub name: SharedString,
    pub this_chat: bool,
    /// The flow's id (`flock` for the built-in).
    pub current: Arc<str>,
    /// The menu: the built-in first, then the user's flows (id, name, and
    /// why a chat can't run it: no On prompt, problems, a file that doesn't
    /// open; such rows are disabled).
    pub flows: Vec<(Arc<str>, SharedString, Option<SharedString>)>,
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
    Stop,
    ModeChanged(ApprovalMode),
    /// Send queued prompt `ix` into the running turn now (a steer).
    QueueSendNow(usize),
    /// Queued prompt `ix` is back in the composer for editing; drop it from
    /// the queue.
    QueueEdit(usize),
    QueueRemove(usize),
    ApprovalChosen { approval: Arc<str>, option: Arc<str> },
    /// The user answered a guard's pause (Change approach with its text).
    GuardAnswer { approval: Arc<str>, answer: GuardAnswer },
    /// The user started answering a guard's pause (opened Change approach):
    /// it stops counting down.
    GuardHold { approval: Arc<str> },
    /// Open the model picker at [`Composer::model_anchor`].
    ModelPicker,
    /// Run the chat on the Flock flow `id` (`flock`: the built-in) from
    /// the next prompt.
    FlowPicked(Arc<str>),
    /// Open the Flock flow editor on flow `id`.
    EditFlow(Arc<str>),
    /// Compact the context now.
    Compact,
    /// The prompt (or the dictation holding the keys) took focus, or lost it.
    Focused(bool),
    /// The prompt is `/resume [text]` (`Some(text)`), or stopped being it
    /// (`None`): show the chat history filtered by `text`, or put it away.
    Resume(Option<String>),
    /// Enter on `/resume [text]`: open the chat the history highlights.
    ResumePick,
}

/// A chip over the input.
struct Chip {
    source: ChipSource,
    name: SharedString,
    /// "L36-46" for a selection.
    lines: Option<SharedString>,
    /// Drawn as a thumbnail.
    image: Option<PathBuf>,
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

/// The context card's text, formatted when the context changes.
#[derive(Default)]
struct ContextLabels {
    /// "Context 42%".
    title: SharedString,
    /// "91% full".
    full: SharedString,
    /// "418k of 1M tokens".
    tokens: Option<SharedString>,
    rows: Vec<(&'static str, SharedString)>,
    note: SharedString,
}

/// What the bar says about the prompt's keys, formatted when they are read.
#[derive(Default)]
struct KeyHints {
    keys: SendKeys,
    /// The keymap they were read from; `None` before the first reading.
    version: Option<KeymapVersion>,
    /// Read with the prompt's key contexts in the window (it had the
    /// focus), not with the composer's alone.
    exact: bool,
    /// "Enter to send · Shift+Enter for a new line".
    idle: SharedString,
    /// While a turn runs: "Enter queues", "Ctrl+Enter steers", each with
    /// its key's length in bytes.
    busy: Vec<(SharedString, usize)>,
    /// The Queue button's tooltip while a turn runs.
    queue_tip: SharedString,
}

/// The context card's hover state.
#[derive(Default)]
struct Tip {
    over_pill: bool,
    over_card: bool,
    shown: bool,
    pending: Option<Task<()>>,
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
    /// Slash commands a `/` typed first offers (the chat's composer only).
    slash_matches: Vec<(&'static str, &'static str)>,
    /// The `/resume` filter last reported.
    resume_query: Option<String>,
    input: Entity<TextareaState>,
    /// Holds focus while dictating, when the input isn't drawn, so Esc,
    /// Enter and the Ctrl+Space release still arrive.
    focus: FocusHandle,
    empty: bool,
    /// Messages handed to the agent while it worked, until it goes on from
    /// them, oldest first.
    sent: Vec<Sent>,
    sent_labels: Vec<SharedString>,
    /// A steer among them waits for a tool call that runs (else for the
    /// reply being written).
    steer_waits_for_tool: bool,
    /// The prompt's keys, and what the bar says about them.
    key_hints: KeyHints,
    busy: bool,
    /// Since when the context is being compacted.
    compacting: Option<Instant>,
    mode: ApprovalMode,
    /// The Ask / Edit / Auto control shows (not in a steer box).
    modes_available: bool,
    /// The model pill; `None` hides it.
    model: Option<ModelPill>,
    /// The Flock flow chip; `None` hides it (and it never shows in a steer box).
    flow: Option<FlowPill>,
    context: Option<ContextView>,
    context_labels: ContextLabels,
    queue: Vec<QueuedPrompt>,
    queue_labels: Vec<SharedString>,
    approval: Option<ApprovalView>,
    /// The open field of the docked approval: a guard pause's "Change
    /// approach", or an `ask` question's own answer ("Other…"), with its
    /// subscription.
    direction: Option<(Entity<InputState>, Subscription)>,
    /// Redraws the docked guard pause's countdown when its text changes.
    countdown: Option<Task<()>>,
    /// The options ticked in the docked `ask` question that takes several.
    picked: Vec<Arc<str>>,
    attachments: Vec<Attachment>,
    /// Lines picked in a diff, sent under the text ([`Self::attach_lines`]).
    quotes: Vec<Quote>,
    pinned: Vec<PinnedChip>,
    /// Offered chips the user removed; they stay hidden while offered.
    dismissed: Vec<PinnedChip>,
    chips: Vec<Chip>,
    dictation: Option<Dictation>,
    tip: Tip,
    /// The model pill's window bounds, written at layout.
    model_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// The bottom bar's width at the last layout: in a narrow block the
    /// effort label goes, then the mode segments fold to the active one.
    bar_width: std::rc::Rc<std::cell::Cell<Pixels>>,
    /// The flow chip's width with the bar's gap, at its last layout (a
    /// guess before the first): while a turn runs the bar folds for it.
    flow_width: std::rc::Rc<std::cell::Cell<Pixels>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Composer {
    pub fn new(deps: ComposerDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(deps, None, window, cx)
    }

    /// The composer of everywhere else you write to an agent: see the
    /// module docs. Its placeholder says "Steer <name>…".
    pub fn steer_box(deps: ComposerDeps, look: SteerBox, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(deps, Some(look), window, cx)
    }

    fn build(deps: ComposerDeps, steer_box: Option<SteerBox>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lines = steer_box.map_or(8, |look| look.lines.max(1));
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, lines).submit_on_enter(true));
        let verb = if steer_box.is_some() { "Steer" } else { "Ask" };
        let placeholder = format!("{verb} {}…", deps.agent_name);
        input.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        let focus = cx.focus_handle();
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let value = input.read(cx).value();
                    let empty = value.trim().is_empty();
                    let matches = this.matches_for(&value);
                    let slash = this.slash_for(&value);
                    if empty != this.empty || matches != this.mention_matches || slash != this.slash_matches {
                        this.empty = empty;
                        this.mention_matches = matches;
                        this.slash_matches = slash;
                        cx.notify();
                    }
                    this.report_resume(&value, cx);
                }
                InputEvent::PressEnter { shift: false, secondary } => {
                    this.key(if *secondary { Key::CtrlEnter } else { Key::Enter }, window, cx);
                }
                InputEvent::Focus => {
                    // Dictation may follow: load the speech model if it was used before.
                    voice::service(cx).warm_up();
                    cx.emit(ComposerEvent::Focused(true));
                }
                // Dictating moves the keys to the composer's own handle.
                InputEvent::Blur if this.dictation.is_none() => cx.emit(ComposerEvent::Focused(false)),
                _ => {}
            }),
            cx.on_blur(&focus, window, |this, window, cx| {
                if !this.input.focus_handle(cx).is_focused(window) {
                    cx.emit(ComposerEvent::Focused(false));
                }
            }),
        ];
        Self {
            deps,
            steer_box,
            can_send: true,
            mentions: Vec::new(),
            mention_matches: Vec::new(),
            slash_matches: Vec::new(),
            resume_query: None,
            input,
            focus,
            empty: true,
            busy: false,
            compacting: None,
            sent: Vec::new(),
            sent_labels: Vec::new(),
            steer_waits_for_tool: false,
            key_hints: KeyHints::default(),
            mode: ApprovalMode::Write,
            modes_available: steer_box.is_none(),
            model: None,
            flow: None,
            context: None,
            context_labels: ContextLabels::default(),
            queue: Vec::new(),
            queue_labels: Vec::new(),
            approval: None,
            direction: None,
            countdown: None,
            picked: Vec::new(),
            attachments: Vec::new(),
            quotes: Vec::new(),
            pinned: Vec::new(),
            dismissed: Vec::new(),
            chips: Vec::new(),
            dictation: None,
            tip: Tip::default(),
            model_bounds: Default::default(),
            bar_width: std::rc::Rc::new(std::cell::Cell::new(px(f32::MAX))),
            flow_width: std::rc::Rc::new(std::cell::Cell::new(px(128.))),
            _subscriptions: subscriptions,
        }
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

    /// Send what the composer holds, as Enter does.
    #[cfg(test)]
    pub(crate) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(false, window, cx);
    }

    /// Something is typed or attached: a draft its host keeps in view.
    pub fn has_draft(&self) -> bool {
        self.has_content()
    }

    /// A turn is running: Stop shows, Enter queues, Ctrl+Enter steers.
    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    /// The context is being compacted: the pill spins and sends queue.
    pub fn set_compacting(&mut self, compacting: bool, cx: &mut Context<Self>) {
        if compacting != self.compacting.is_some() {
            self.compacting = compacting.then(Instant::now);
            if compacting {
                self.hide_tip();
            }
            cx.notify();
        }
    }

    pub fn set_queue(&mut self, queue: Vec<QueuedPrompt>, cx: &mut Context<Self>) {
        if self.queue != queue {
            self.queue_labels = queue.iter().map(|prompt| queue_label(&prompt.text, prompt.attachments.len())).collect();
            self.queue = queue;
            cx.notify();
        }
    }

    /// The messages handed to the agent while it worked, and whether a
    /// steer among them waits for a tool call that runs.
    pub fn set_sent(&mut self, sent: Vec<Sent>, waits_for_tool: bool, cx: &mut Context<Self>) {
        if self.sent != sent || self.steer_waits_for_tool != waits_for_tool {
            self.sent_labels = sent.iter().map(|sent| queue_label(&sent.text, sent.attachments)).collect();
            self.sent = sent;
            self.steer_waits_for_tool = waits_for_tool;
            cx.notify();
        }
    }

    pub fn set_approval(&mut self, approval: Option<ApprovalView>, cx: &mut Context<Self>) {
        if self.approval != approval {
            if self.approval.as_ref().map(|old| &old.id) != approval.as_ref().map(|new| &new.id) {
                self.direction = None;
                self.picked.clear();
            }
            self.approval = approval;
            self.countdown = None;
            self.arm_countdown(cx);
            cx.notify();
        }
    }

    /// Redraw when the docked pause's "Continuing in N s" next reads
    /// differently, until it expires.
    fn arm_countdown(&mut self, cx: &mut Context<Self>) {
        let Some(expires_at) = self.approval.as_ref().and_then(|approval| approval.expires_at) else { return };
        let Some(wait) = super::guard_countdown_change(expires_at, super::now_ms()) else { return };
        self.countdown = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.arm_countdown(cx);
                cx.notify();
            });
        }));
    }

    /// Open the docked approval's field, focused: a guard pause's "Change
    /// approach", or the user's own answer to an `ask` question.
    fn open_direction(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(approval) = &self.approval else { return };
        let placeholder = if approval.guard.is_some() {
            "What should it do instead?"
        } else if approval.options.iter().any(|option| option.kind == ApprovalKind::Typed) {
            "Your answer…"
        } else {
            return;
        };
        if let Some((field, _)) = &self.direction {
            field.read(cx).focus_handle(cx).focus(window, cx);
            return;
        }
        let field = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe_in(&field, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.send_direction(window, cx);
            }
        });
        field.read(cx).focus_handle(cx).focus(window, cx);
        self.direction = Some((field, subscription));
        // Answering: the pause waits for it.
        if let Some(approval) = self.approval.as_mut().filter(|approval| approval.guard.is_some() && approval.expires_at.is_some()) {
            approval.expires_at = None;
            self.countdown = None;
            cx.emit(ComposerEvent::GuardHold { approval: approval.id.clone() });
        }
        cx.notify();
    }

    /// Close the field, focus back on the prompt.
    fn close_direction(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.direction.take().is_some() {
            self.focus(window, cx);
            cx.notify();
        }
    }

    /// Send the field: a guard's pause answered with Change approach and
    /// its text, or an `ask` question with the text (and the options
    /// ticked). An empty answer to a question sends nothing.
    fn send_direction(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(approval), Some((field, _))) = (&self.approval, &self.direction) else {
            return;
        };
        let text = field.read(cx).value().trim().to_string();
        let (id, guard) = (approval.id.clone(), approval.guard.is_some());
        if !guard && text.is_empty() {
            return;
        }
        self.direction = None;
        self.focus(window, cx);
        if guard {
            cx.emit(ComposerEvent::GuardAnswer { approval: id, answer: GuardAnswer::ChangeApproach(text) });
        } else {
            let picked: Vec<&str> = self.picked.iter().map(|id| &**id).collect();
            cx.emit(ComposerEvent::ApprovalChosen { approval: id, option: ask_reply(&picked, Some(&text)) });
        }
        cx.notify();
    }

    /// Tick or untick option `id` of the docked question.
    fn toggle_pick(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        match self.picked.iter().position(|picked| *picked == id) {
            Some(at) => {
                self.picked.remove(at);
            },
            None => self.picked.push(id),
        }
        cx.notify();
    }

    /// Answer the docked question with the options ticked (and the field's
    /// text, when it is open and filled).
    fn send_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(approval) = &self.approval else { return };
        let typed = self.direction.as_ref().map(|(field, _)| field.read(cx).value().trim().to_string()).filter(|text| !text.is_empty());
        if self.picked.is_empty() && typed.is_none() {
            return;
        }
        let picked: Vec<&str> = self.picked.iter().map(|id| &**id).collect();
        let option = ask_reply(&picked, typed.as_deref());
        let id = approval.id.clone();
        if self.direction.take().is_some() {
            self.focus(window, cx);
        }
        cx.emit(ComposerEvent::ApprovalChosen { approval: id, option });
        cx.notify();
    }

    /// The model pill ("opus-5-5", "high", the Anthropic logo); `None`
    /// hides it (an agent without models).
    pub fn set_model(&mut self, model: Option<ModelPill>, cx: &mut Context<Self>) {
        if self.model != model {
            self.model = model;
            cx.notify();
        }
    }

    /// The Flock flow chip; `None` hides it.
    pub fn set_flow(&mut self, flow: Option<FlowPill>, cx: &mut Context<Self>) {
        if self.flow != flow {
            self.flow = flow;
            cx.notify();
        }
    }

    pub fn set_mode(&mut self, mode: ApprovalMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    pub fn set_context(&mut self, context: Option<ContextView>, cx: &mut Context<Self>) {
        if self.context == context {
            return;
        }
        self.context_labels = context.as_ref().map(context_labels).unwrap_or_default();
        self.context = context;
        if context.is_none() {
            self.hide_tip();
        }
        cx.notify();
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
        let caret = text.len();
        self.empty = text.trim().is_empty();
        self.mention_matches = self.matches_for(&text);
        self.slash_matches = self.slash_for(&text);
        self.report_resume(&text, cx);
        self.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.set_selected_range(caret..caret, cx);
        });
        self.focus(window, cx);
        cx.notify();
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dictation.is_some() {
            self.focus.focus(window, cx);
        } else {
            self.input.focus_handle(cx).focus(window, cx);
        }
    }

    /// The model pill's window bounds, to anchor the model picker.
    pub fn model_anchor(&self) -> Bounds<Pixels> {
        self.model_bounds.get()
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
        let mut contexts = if focused { window.context_stack() } else { Vec::new() };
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
        let keys = keys::send_keys(&keymap, &contexts);
        self.key_hints = KeyHints {
            idle: keys::idle_hint(&keys),
            busy: keys::busy_hint(&keys)
                .into_iter()
                .map(|(key, does)| (format!("{key} {does}").into(), key.len()))
                .collect(),
            queue_tip: keys::queue_tooltip(&keys, false),
            keys,
            version,
            exact,
        };
    }

    /// Act on `key`; false when it isn't the composer's to take.
    fn key(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let options = self.approval.as_ref().map(|approval| approval.options.as_slice()).unwrap_or_default();
        let allow = keys::allow_option(options);
        let deny = keys::deny_option(options);
        let state = KeyState {
            busy: self.busy,
            has_content: self.has_content(),
            can_allow: allow.is_some(),
            can_deny: deny.is_some(),
            dictating: self.dictation.is_some(),
            sends_now: self.steer_box.is_some(),
        };
        match keys::key_action(key, state) {
            KeyAction::Ignore => return false,
            KeyAction::Submit { steer } => self.submit(steer, window, cx),
            KeyAction::Allow => self.choose(allow, cx),
            KeyAction::Deny => self.choose(deny, cx),
            KeyAction::FinishVoice => self.finish_dictation(false, cx),
            KeyAction::CancelVoice => self.cancel_dictation(window, cx),
        }
        true
    }

    /// Send the text, the attachments and the kept chips.
    fn submit(&mut self, steer: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_content() || !self.can_send {
            return;
        }
        let mut text = self.input.read(cx).value().trim().to_string();
        // A slash command acts on the chat; the agent never sees it.
        if self.steer_box.is_none() && slash::resume_query(&text).is_some() {
            cx.emit(ComposerEvent::ResumePick);
            self.input.update(cx, |input, cx| input.clean(window, cx));
            self.empty = true;
            self.slash_matches.clear();
            self.report_resume("", cx);
            cx.notify();
            return;
        }
        let mut attachments = std::mem::take(&mut self.attachments);
        let mut mentions = Vec::new();
        for chip in self.pinned.iter().filter(|chip| !self.dismissed.contains(chip)) {
            if !attachments.iter().any(|attachment| attachment.path == chip.path) {
                attachments.push(Attachment::from_path(&chip.path));
            }
            if let Some(lines) = chip.lines {
                mentions.push(selection_mention(&relative(&self.deps.cwd, &chip.path), lines));
            }
        }
        if !mentions.is_empty() {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&mentions.join("\n"));
        }
        let text = code_context::with_quotes(text, &std::mem::take(&mut self.quotes));
        self.input.update(cx, |input, cx| input.clean(window, cx));
        self.empty = true;
        self.mention_matches.clear();
        self.slash_matches.clear();
        self.rebuild_chips();
        cx.emit(ComposerEvent::Submit { text, attachments, steer });
        cx.notify();
    }

    /// Take the docked approval's option `ix`.
    fn choose(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        let Some(approval) = &self.approval else {
            return;
        };
        if let Some(option) = ix.and_then(|ix| approval.options.get(ix)) {
            cx.emit(ComposerEvent::ApprovalChosen { approval: approval.id.clone(), option: option.id.clone() });
        }
    }

    fn set_mode_from_user(&mut self, mode: ApprovalMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.emit(ComposerEvent::ModeChanged(mode));
            cx.notify();
        }
    }

    fn compact(&mut self, cx: &mut Context<Self>) {
        if self.can_compact() {
            self.hide_tip();
            cx.emit(ComposerEvent::Compact);
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keys::is_push_to_talk(keystroke) {
            cx.stop_propagation();
            if !event.is_held && self.dictation.is_none() {
                self.start_dictation(true, window, cx);
            }
        } else if keys::is_compact(keystroke) {
            if self.can_compact() {
                cx.stop_propagation();
                self.compact(cx);
            }
        } else if keystroke.key == "escape" && keystroke.modifiers.number_of_modifiers() == 0 && self.direction.is_some() {
            // Esc in "Change approach" closes the field, not the pause.
            cx.stop_propagation();
            self.close_direction(window, cx);
        } else if keystroke.key == "escape" && keystroke.modifiers.number_of_modifiers() == 0 {
            if self.key(Key::Escape, window, cx) {
                cx.stop_propagation();
            }
        } else if keystroke.key == "enter" && self.dictation.is_some() {
            // The input isn't drawn while dictating, so Enter lands here;
            // with or without Ctrl it finishes the dictation.
            if self.key(Key::Enter, window, cx) {
                cx.stop_propagation();
            }
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "space" && self.dictation.as_ref().is_some_and(|dictation| dictation.push_to_talk) {
            cx.stop_propagation();
            self.finish_dictation(false, cx);
        }
    }

    fn modifiers_changed(&mut self, event: &ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !event.modifiers.control && self.dictation.as_ref().is_some_and(|dictation| dictation.push_to_talk) {
            self.finish_dictation(false, cx);
        }
    }

    // Slash commands.

    /// The commands a `/` typed first offers; none in a steer box.
    fn slash_for(&self, text: &str) -> Vec<(&'static str, &'static str)> {
        if self.steer_box.is_some() {
            return Vec::new();
        }
        slash::matches(text)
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

    /// Complete the `/` being typed to `/name `.
    fn complete_slash(&mut self, name: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_text(slash::complete(name), window, cx);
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

    // The queue.

    fn send_queued_now(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.queue.len() {
            cx.emit(ComposerEvent::QueueSendNow(ix));
        }
    }

    /// Bring queued prompt `ix` back into the composer (before anything
    /// typed meanwhile) and drop it from the queue.
    fn edit_queued(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.queue.len() {
            return;
        }
        let prompt = self.queue.remove(ix);
        self.queue_labels.remove(ix);
        let typed = self.input.read(cx).value();
        let text = if typed.trim().is_empty() {
            prompt.text
        } else {
            format!("{}\n{}", prompt.text, typed)
        };
        for attachment in prompt.attachments {
            if !self.attachments.iter().any(|attached| attached.path == attachment.path) {
                self.attachments.push(attachment);
            }
        }
        self.rebuild_chips();
        self.set_text(text, window, cx);
        cx.emit(ComposerEvent::QueueEdit(ix));
    }

    fn remove_queued(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.queue.len() {
            self.queue.remove(ix);
            self.queue_labels.remove(ix);
            cx.emit(ComposerEvent::QueueRemove(ix));
            cx.notify();
        }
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
            let name = path
                .file_name()
                .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
                .into_owned();
            chips.push(Chip {
                source,
                name: name.into(),
                lines: lines.map(lines_label),
                image: image.then(|| path.clone()),
                path: path.clone(),
                tooltip: relative(cwd, path).into(),
                group: format!("composer-chip-{n}").into(),
            });
        }
        for (ix, quote) in self.quotes.iter().enumerate() {
            let Quote { excerpt, before } = quote;
            let path = PathBuf::from(&excerpt.path);
            let lines = (excerpt.first as u32, excerpt.last as u32);
            chips.push(Chip {
                source: ChipSource::Quoted(ix),
                name: path.file_name().map_or_else(|| excerpt.path.clone(), |name| name.to_string_lossy().into_owned()).into(),
                lines: Some(lines_label(lines)),
                image: None,
                tooltip: quote_tooltip(&excerpt.path, lines, *before).into(),
                path,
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
        let saving = cx.background_spawn(async move {
            images
                .iter()
                .map(|image| attach::save_image(image, &dir, &stamp))
                .collect::<Vec<_>>()
        });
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

    /// The paperclip: pick files to attach.
    fn pick_files(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| match picked.await {
            Ok(Ok(Some(paths))) => {
                this.update(cx, |this, cx| this.add_paths(paths, cx)).ok();
            }
            Ok(Err(error)) => log::warn!("file picker: {error:#}"),
            _ => {}
        })
        .detach();
    }

    // Dictation.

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
                if this
                    .update_in(cx, |this, window, cx| this.voice_event(event, window, cx))
                    .is_err()
                {
                    return;
                }
            }
        });
        self.hide_tip();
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
                notify(window, cx, NoticeLevel::Error, message);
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

    // The context card.

    fn hover_tip(&mut self, pill: Option<bool>, card: Option<bool>, cx: &mut Context<Self>) {
        if let Some(pill) = pill {
            self.tip.over_pill = pill;
        }
        if let Some(card) = card {
            self.tip.over_card = card;
        }
        let want = (self.tip.over_pill || self.tip.over_card)
            && self.context.is_some()
            && self.compacting.is_none()
            && self.dictation.is_none();
        if want == self.tip.shown {
            self.tip.pending = None;
            return;
        }
        let delay = if want { TIP_DELAY } else { TIP_GRACE };
        self.tip.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                this.tip.shown = want;
                this.tip.pending = None;
                cx.notify();
            })
            .ok();
        }));
    }

    fn hide_tip(&mut self) {
        self.tip.shown = false;
        self.tip.pending = None;
    }

    fn open_model_picker(&mut self, cx: &mut Context<Self>) {
        self.hide_tip();
        cx.emit(ComposerEvent::ModelPicker);
        cx.notify();
    }
}

/// `path` relative to `cwd`, with forward slashes; absolute outside it.
fn relative(cwd: &Path, path: &Path) -> String {
    match path.strip_prefix(cwd) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => path.to_string_lossy().into_owned(),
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
    if first == last {
        format!("`{path}:{first}`")
    } else {
        format!("`{path}:{first}-{last}`")
    }
}

/// A waiting message's row text: its first line, or its attachment count.
fn queue_label(text: &str, attachments: usize) -> SharedString {
    match text.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => SharedString::from(line.to_string()),
        None => match attachments {
            1 => "1 attachment".into(),
            n => format!("{n} attachments").into(),
        },
    }
}

/// A waiting message's state, as its row names it.
fn state_name(state: Delivery) -> &'static str {
    match state {
        Delivery::Queued => "Queued",
        Delivery::Steering => "Steering",
        Delivery::Delivered => "Delivered",
        Delivery::Unread => "Not read",
    }
}

/// What queued prompt `ix` waits for.
fn queued_note(ix: usize, busy: bool, compacting: bool) -> &'static str {
    match ix {
        0 if compacting => "sends when compaction ends",
        0 if busy => "sends when this answer ends",
        0 => "sends next",
        _ => "sends after the one above",
    }
}

/// What a message handed to the agent waits for, or what became of it.
/// `waits_for_tool`: a tool call runs, which a steer waits for.
fn sent_note(state: Delivery, route: Route, waits_for_tool: bool) -> &'static str {
    match (state, route) {
        // Sent as a steer and held by the loop: its flow's run has no
        // agent to steer now.
        (Delivery::Queued, Route::Steer) => "starts the next run when this one ends",
        // Out of dove's queue, its turn starting.
        (Delivery::Queued, _) => "sending",
        (Delivery::Steering, _) if waits_for_tool => "goes in when the tool call ends",
        (Delivery::Steering, _) => "goes in at the agent's next step",
        (Delivery::Delivered, _) => "the agent has it",
        (Delivery::Unread, _) => "the turn ended first; the agent reads it with your next message",
    }
}

fn context_labels(context: &ContextView) -> ContextLabels {
    let percent = ring::percent(context.used);
    let tokens = match (context.tokens, context.window) {
        (Some(tokens), Some(window)) => Some(format!(
            "{} of {} tokens",
            ring::format_tokens(tokens),
            ring::format_tokens(window)
        )),
        (Some(tokens), None) => Some(format!("{} tokens", ring::format_tokens(tokens))),
        _ => None,
    };
    let rows = context
        .breakdown
        .map(|breakdown| {
            vec![
                ("System & tools", ring::format_tokens(breakdown.system).into()),
                ("Conversation", ring::format_tokens(breakdown.conversation).into()),
                ("Files read", ring::format_tokens(breakdown.files).into()),
            ]
        })
        .unwrap_or_default();
    let note = match context.compact_at {
        Some(at) => format!(
            "Compacts on its own at {}%. Older turns become a summary; the last ones stay word for word.",
            ring::percent(at)
        ),
        None => "Compacting turns older turns into a summary; the last ones stay word for word.".to_string(),
    };
    ContextLabels {
        title: format!("Context {percent}%").into(),
        full: format!("{percent}% full").into(),
        tokens: tokens.map(Into::into),
        rows,
        note: note.into(),
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob brings its own `test` attribute.
    use std::path::Path;

    use dove_agents::ContextBreakdown;

    use super::{
        ContextView, Delivery, Route, context_labels, lines_label, queue_label, queued_note, quote_tooltip, relative,
        selection_mention, sent_note, state_name,
    };

    #[test]
    fn labels_selections_and_queued_prompts() {
        assert_eq!(lines_label((36, 46)), "L36-46");
        assert_eq!(lines_label((7, 7)), "L7");
        assert_eq!(selection_mention("src/gutter.rs", (36, 46)), "`src/gutter.rs:36-46`");
        assert_eq!(quote_tooltip("src/gutter.rs", (36, 46), false), "src/gutter.rs, lines 36-46");
        assert_eq!(quote_tooltip("src/gutter.rs", (7, 7), true), "src/gutter.rs, line 7 before the change");
        let cwd = Path::new("C:/code/dove");
        assert_eq!(relative(cwd, &cwd.join("crates").join("gutter.rs")), "crates/gutter.rs");
        assert_eq!(queue_label("\n  also make the corners rounder\nand more", 0), "also make the corners rounder");
        assert_eq!(queue_label("", 1), "1 attachment");
        assert_eq!(queue_label(" ", 2), "2 attachments");
    }

    #[test]
    fn a_waiting_message_says_its_state_and_what_it_waits_for() {
        assert_eq!(
            [Delivery::Queued, Delivery::Steering, Delivery::Delivered, Delivery::Unread].map(state_name),
            ["Queued", "Steering", "Delivered", "Not read"]
        );
        // In the queue: the first waits for the turn (or the compaction),
        // the others for the one before.
        assert_eq!(queued_note(0, true, false), "sends when this answer ends");
        assert_eq!(queued_note(0, true, true), "sends when compaction ends");
        assert_eq!(queued_note(0, false, false), "sends next");
        assert_eq!(queued_note(1, true, false), "sends after the one above");
        // Handed to the agent: a steer waits for the step that runs.
        assert_eq!(sent_note(Delivery::Steering, Route::Steer, true), "goes in when the tool call ends");
        assert_eq!(sent_note(Delivery::Steering, Route::Steer, false), "goes in at the agent's next step");
        assert_eq!(sent_note(Delivery::Delivered, Route::Steer, true), "the agent has it");
        assert_eq!(sent_note(Delivery::Delivered, Route::Queue, false), "the agent has it");
        // Out of dove's queue, and held in the loop for its flow's next run.
        assert_eq!(sent_note(Delivery::Queued, Route::Queue, false), "sending");
        assert_eq!(sent_note(Delivery::Queued, Route::Steer, true), "starts the next run when this one ends");
        // The turn was stopped, or failed, with it waiting.
        assert_eq!(
            sent_note(Delivery::Unread, Route::Steer, false),
            "the turn ended first; the agent reads it with your next message"
        );
    }

    #[test]
    fn formats_the_context_card() {
        let context = ContextView {
            used: 0.42,
            tokens: Some(418_000),
            window: Some(1_000_000),
            breakdown: Some(ContextBreakdown { system: 18_000, conversation: 362_000, files: 38_000 }),
            compact_at: Some(0.85),
        };
        let labels = context_labels(&context);
        assert_eq!(labels.title, "Context 42%");
        assert_eq!(labels.full, "42% full");
        assert_eq!(labels.tokens.as_ref().map(|tokens| tokens.as_ref()), Some("418k of 1M tokens"));
        let rows: Vec<_> = labels.rows.iter().map(|(label, value)| (*label, value.as_ref())).collect();
        assert_eq!(rows, [("System & tools", "18k"), ("Conversation", "362k"), ("Files read", "38k")]);
        assert!(labels.note.starts_with("Compacts on its own at 85%."));
        let bare = context_labels(&ContextView { tokens: None, breakdown: None, compact_at: None, ..context });
        assert!(bare.tokens.is_none() && bare.rows.is_empty());
    }
}
