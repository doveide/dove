//! Notifications (frames 167831 "Notifications · opened from the bell",
//! 168760 "Settings · Notifications" and the sheet 169739): everything that
//! wants your attention, in one list behind the top bar's bell.
//!
//! Anything can [`post`] a [`Notice`]: a task that needs you, is ready to
//! review or failed ([`sources`]), spending nearing or reaching a limit
//! ([`crate::spending`]), a flow run, a pull request's review. Each kind is
//! routed as Settings › Notifications says ([`route`]): kept in the bell's
//! list, shown by Windows while you're in another app ([`toast`]), as a
//! small banner in the window's corner while Dove is in front ([`banner`]),
//! with a sound. A pause or quiet hours keep everything in the list and say
//! nothing. Several tasks finishing together make one Windows notification
//! ([`batch`]).

pub mod banner;
pub mod carry;
pub mod centre;
pub mod pulls;
pub mod sources;
pub mod toast;
pub mod tray;

use std::rc::Rc;

use chrono::{DateTime, Duration as Span, Local, NaiveTime, TimeZone as _, Timelike as _};
use gpui_kit::assets::IconName;
use gpui_kit::*;
use serde_json::json;

use crate::{
    settings::store::{self, Scope},
    theme::Tokens,
};

/// What a click or a button does; run in a dove window.
pub type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

/// The settings' ids.
pub mod ids {
    pub const ONLY_AWAY: &str = "notify.windows.only_away";
    pub const DETAILS: &str = "notify.windows.details";
    pub const BUTTONS: &str = "notify.windows.buttons";
    pub const PAUSE: &str = "notify.pause";
    pub const PAUSED_UNTIL: &str = "notify.paused_until";
    pub const QUIET: &str = "notify.quiet";
    pub const TRAY: &str = "notify.tray";
    pub const TASKBAR_COUNT: &str = "notify.taskbar_count";
    pub const MUTED: &str = "notify.muted";
    /// Each muted source's name, by key, for Settings' list.
    pub const MUTED_NAMES: &str = "notify.muted_names";
    /// An older dove's "Telling you" was carried over ([`super::carry`]).
    pub const CARRIED: &str = "notify.carried_over";
}

/// The kinds of notification, in Settings' order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A permission request or an Ask me question.
    NeedsYou,
    Ready,
    /// A task or a flow run failed.
    Failed,
    /// A scheduled flow finished.
    Scheduled,
    /// A pull request got a review or a comment.
    PullRequest,
    /// Spending reached a warning or a limit.
    Spending,
    /// Someone changed a shared flow (seen after a pull).
    SharedFlow,
}

/// Where a kind is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channels {
    pub dove: bool,
    pub windows: bool,
    pub sound: bool,
}

impl Kind {
    pub const ALL: [Kind; 7] =
        [Kind::NeedsYou, Kind::Ready, Kind::Failed, Kind::Scheduled, Kind::PullRequest, Kind::Spending, Kind::SharedFlow];

    /// Its part of the settings' ids.
    pub fn id(self) -> &'static str {
        match self {
            Kind::NeedsYou => "needs_you",
            Kind::Ready => "ready",
            Kind::Failed => "failed",
            Kind::Scheduled => "scheduled",
            Kind::PullRequest => "pull_request",
            Kind::Spending => "spending",
            Kind::SharedFlow => "shared_flow",
        }
    }

    /// The setting of one of its channels: `notify.ready.windows`.
    pub fn setting(self, channel: &str) -> String {
        format!("notify.{}.{channel}", self.id())
    }

    /// Settings' row: what it says and, under it, an example.
    pub fn label(self) -> (&'static str, Option<&'static str>) {
        match self {
            Kind::NeedsYou => ("An agent needs me", Some("Permission requests and Ask me questions")),
            Kind::Ready => ("A task is ready to review", None),
            Kind::Failed => ("A task or a flow run fails", None),
            Kind::Scheduled => ("A scheduled flow finishes", Some("Like nightly updates")),
            Kind::PullRequest => ("A pull request gets a review or comment", None),
            Kind::Spending => ("Spending reaches a warning or a limit", None),
            Kind::SharedFlow => ("Someone changes a shared flow", Some("After a git pull")),
        }
    }

    /// What "Mute every …" says in a notification's menu.
    pub fn every(self) -> &'static str {
        match self {
            Kind::NeedsYou => "Mute every request",
            Kind::Ready => "Mute every finished task",
            Kind::Failed => "Mute every failure",
            Kind::Scheduled => "Mute every scheduled flow",
            Kind::PullRequest => "Mute every pull request",
            Kind::Spending => "Mute every spending warning",
            Kind::SharedFlow => "Mute every shared flow change",
        }
    }

    /// Without the details (Settings › Notifications › Show the details
    /// off), what Windows says instead.
    pub fn plain(self) -> &'static str {
        match self {
            Kind::NeedsYou => "An agent needs you",
            Kind::Ready => "A task is ready to review",
            Kind::Failed => "Something failed",
            Kind::Scheduled => "A scheduled flow finished",
            Kind::PullRequest => "A pull request has news",
            Kind::Spending => "Spending reached a warning",
            Kind::SharedFlow => "A shared flow changed",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Kind::NeedsYou => IconName::Eye,
            Kind::Ready => IconName::CircleCheck,
            Kind::Failed => IconName::TriangleAlert,
            Kind::Scheduled => IconName::Clock,
            Kind::PullRequest => IconName::GitPullRequest,
            Kind::Spending => IconName::Wallet,
            Kind::SharedFlow => IconName::GitFork,
        }
    }

    /// The icon's colour (its tile is the same hue at 0x29).
    pub fn hue(self, t: &Tokens) -> Hsla {
        match self {
            Kind::NeedsYou => t.yellow,
            Kind::Ready => t.green,
            Kind::Failed => t.red,
            Kind::Scheduled => t.blue,
            Kind::PullRequest | Kind::Spending => t.yellow,
            Kind::SharedFlow => t.text_secondary,
        }
    }

    /// The icon's size in the list and in Settings (the design's 12 for
    /// the round ones, 15 otherwise).
    pub fn icon_size(self) -> f32 {
        match self {
            Kind::Ready | Kind::Failed | Kind::PullRequest => 12.,
            _ => 15.,
        }
    }

    /// Whether a sound can be asked for (not for the quiet kinds).
    pub fn has_sound(self) -> bool {
        !matches!(self, Kind::Scheduled | Kind::SharedFlow)
    }

    /// What Settings asks for now. "An agent needs me" always shows in Dove.
    pub fn channels(self) -> Channels {
        let get = |channel: &str| store::get::<bool>(&self.setting(channel), None);
        Channels { dove: self == Kind::NeedsYou || get("dove"), windows: get("windows"), sound: self.has_sound() && get("sound") }
    }
}

/// One notification as its poster gives it.
#[derive(Clone)]
pub struct Notice {
    pub kind: Kind,
    /// A later notice with the same key replaces this one; [`resolve`]
    /// takes it away.
    pub key: SharedString,
    pub title: SharedString,
    /// What it is about, under the title ("gutter debounce", "12 tests pass").
    pub detail: SharedString,
    pub actions: Vec<NoticeAction>,
    /// A click on it (or on its Windows notification) opens this.
    pub open: Option<Handler>,
    /// What "Mute <name> · this … only" mutes: a key and a name.
    pub source: Option<(SharedString, SharedString)>,
    /// The project it is about, said under Dove by Windows.
    pub project: Option<SharedString>,
    /// What the corner banner says under the title, when not the detail
    /// ("Agents keep going. They'll pause and ask you at $5.").
    pub note: Option<SharedString>,
    /// What Windows says in place of the title and detail ("Reviewer
    /// wants to run a command", "cargo bench -p dove-git · in dove").
    pub windows: Option<(SharedString, SharedString)>,
}

/// A button on a notification.
#[derive(Clone)]
pub struct NoticeAction {
    pub label: SharedString,
    pub primary: bool,
    pub run: Handler,
}

impl Notice {
    pub fn new(kind: Kind, key: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            kind,
            key: key.into(),
            title: title.into(),
            detail: SharedString::default(),
            actions: Vec::new(),
            open: None,
            source: None,
            project: None,
            note: None,
            windows: None,
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn action(mut self, label: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.actions.push(NoticeAction { label: label.into(), primary: false, run: Rc::new(run) });
        self
    }

    /// The white button (Allow).
    pub fn primary(mut self, label: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.actions.push(NoticeAction { label: label.into(), primary: true, run: Rc::new(run) });
        self
    }

    pub fn open(mut self, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.open = Some(Rc::new(run));
        self
    }

    pub fn source(mut self, key: impl Into<SharedString>, name: impl Into<SharedString>) -> Self {
        self.source = Some((key.into(), name.into()));
        self
    }

    pub fn windows(mut self, title: impl Into<SharedString>, body: impl Into<SharedString>) -> Self {
        self.windows = Some((title.into(), body.into()));
        self
    }

    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn project(mut self, project: impl Into<SharedString>) -> Self {
        self.project = Some(project.into());
        self
    }
}

/// A notification in the list.
#[derive(Clone)]
pub struct Entry {
    pub id: u64,
    pub notice: Notice,
    pub at: DateTime<Local>,
    pub read: bool,
    /// Kept by a pause or quiet hours for a kind told only outside the
    /// list: listed anyway, since a pause collects everything.
    pub collected: bool,
}

impl Entry {
    /// Still waiting on you: a request not answered yet.
    pub fn needs_you(&self) -> bool {
        self.notice.kind == Kind::NeedsYou
    }
}

/// The list behind the bell.
#[derive(Default)]
pub struct Centre {
    pub entries: Vec<Entry>,
    next_id: u64,
    /// Windows notifications waiting to be grouped ([`batch`]).
    pending: Vec<u64>,
    flush: Option<Task<()>>,
}

impl Global for Centre {}

/// The list keeps at most this many (the oldest read ones go first).
const KEEP: usize = 200;
/// Windows notifications posted this close together are grouped.
const GATHER: std::time::Duration = std::time::Duration::from_millis(1500);

/// Start: the sources and the Windows side (once).
pub fn init(cx: &mut App) {
    if cx.has_global::<Centre>() {
        return;
    }
    cx.set_global(Centre::default());
    carry::carry_over(cx);
    toast::init(cx);
    sources::init(cx);
    pulls::init(cx);
    tray::init(cx);
}

/// Keep `notice` in the list and tell it as Settings says.
pub fn post(notice: Notice, cx: &mut App) {
    if !cx.has_global::<Centre>() {
        cx.set_global(Centre::default());
    }
    // What needs you is never muted: it always shows in Dove.
    let muted: Vec<String> = store::get(ids::MUTED, None);
    if notice.kind != Kind::NeedsYou && notice.source.as_ref().is_some_and(|(key, _)| muted.iter().any(|muted| muted == key.as_ref())) {
        return;
    }
    let mut channels = notice.kind.channels();
    // Where the OS can't show Dove's notifications (Settings says why),
    // Dove's banner and list stand in.
    channels.windows &= toast::available();
    let now = Local::now();
    let route = route(channels, in_front(cx), store::get(ids::ONLY_AWAY, None), quiet(now, cx));
    log::info!("notification ({:?}): {} — {:?}", notice.kind, notice.title, route);
    let centre = cx.global_mut::<Centre>();
    let replaced = centre.entries.iter().position(|entry| entry.notice.key == notice.key);
    if let Some(ix) = replaced {
        let old = centre.entries.remove(ix);
        toast::remove(old.id);
    }
    centre.next_id += 1;
    let id = centre.next_id;
    if route.list {
        let collected = !channels.dove;
        centre.entries.insert(0, Entry { id, notice: notice.clone(), at: now, read: false, collected });
        trim(&mut centre.entries);
    } else if route.toast || route.banner {
        // Not kept, but Windows still needs its words and the banner its
        // entry: kept unlisted until shown ([`forget`]).
        centre.entries.push(Entry { id, notice: notice.clone(), at: now, read: true, collected: false });
    }
    if route.toast {
        centre.pending.push(id);
        if centre.flush.is_none() {
            let flush = cx.spawn(async move |cx| {
                cx.background_executor().timer(GATHER).await;
                cx.update(flush_toasts);
            });
            cx.global_mut::<Centre>().flush = Some(flush);
        }
    }
    if route.banner {
        banner::show(id, cx);
    }
    if route.sound
        && let Err(error) = dove_os::sound::notice()
    {
        log::warn!("playing the notification sound: {error}");
    }
    changed(cx);
}

/// Keep `notice` in the list without telling it (what already needed you
/// when dove started).
pub fn keep(notice: Notice, cx: &mut App) {
    if !cx.has_global::<Centre>() {
        cx.set_global(Centre::default());
    }
    let centre = cx.global_mut::<Centre>();
    centre.entries.retain(|entry| entry.notice.key != notice.key);
    centre.next_id += 1;
    let id = centre.next_id;
    centre.entries.insert(0, Entry { id, notice, at: Local::now(), read: false, collected: false });
    changed(cx);
}

/// Take away the notification under `key` (its request was answered).
pub fn resolve(key: &str, cx: &mut App) {
    let centre = cx.default_global::<Centre>();
    let before = centre.entries.len();
    let gone: Vec<u64> = centre.entries.iter().filter(|entry| entry.notice.key == key).map(|entry| entry.id).collect();
    centre.entries.retain(|entry| entry.notice.key != key);
    centre.pending.retain(|id| !gone.contains(id));
    if centre.entries.len() != before {
        for id in gone {
            toast::remove(id);
            banner::hide(id, cx);
        }
        changed(cx);
    }
}

/// The list changed: the bell, the taskbar's count and the tray follow.
fn changed(cx: &mut App) {
    tray::update(cx);
    cx.refresh_windows();
}

/// How many requests wait on you (the bell's count).
pub fn needs_count(cx: &App) -> usize {
    cx.try_global::<Centre>().map_or(0, |centre| centre.entries.iter().filter(|entry| entry.needs_you()).count())
}

/// How many notifications are unread.
pub fn unread_count(cx: &App) -> usize {
    cx.try_global::<Centre>().map_or(0, |centre| centre.entries.iter().filter(|entry| !entry.read && listed(entry)).count())
}

/// Whether an entry shows in the list (one kept only for Windows doesn't).
fn listed(entry: &Entry) -> bool {
    entry.notice.kind.channels().dove || entry.needs_you() || entry.collected
}

/// Drop notification `id` if it was kept only to be shown (by Windows or
/// as a banner) and nothing is left to show it.
pub(crate) fn forget(id: u64, cx: &mut App) {
    let Some(centre) = cx.try_global::<Centre>() else { return };
    if centre.pending.contains(&id) {
        return;
    }
    cx.global_mut::<Centre>().entries.retain(|entry| entry.id != id || listed(entry));
}

pub fn mark_read(id: u64, cx: &mut App) {
    if let Some(entry) = cx.default_global::<Centre>().entries.iter_mut().find(|entry| entry.id == id) {
        entry.read = true;
    }
    changed(cx);
}

pub fn mark_all_read(cx: &mut App) {
    for entry in &mut cx.default_global::<Centre>().entries {
        entry.read = true;
    }
    changed(cx);
}

/// Clear the list, except what still needs you.
pub fn clear(cx: &mut App) {
    let centre = cx.default_global::<Centre>();
    let gone: Vec<u64> = centre.entries.iter().filter(|entry| !entry.needs_you()).map(|entry| entry.id).collect();
    centre.entries.retain(Entry::needs_you);
    for id in gone {
        toast::remove(id);
    }
    changed(cx);
}

/// Mute one source ("Mute nightly-docs · this flow only"): its later
/// notifications are dropped, and those kept now go. Settings lists it by
/// `name` to unmute.
pub fn mute_source(key: SharedString, name: SharedString, cx: &mut App) {
    let mut muted: Vec<String> = store::get(ids::MUTED, None);
    if !muted.iter().any(|muted| muted == key.as_ref()) {
        muted.push(key.to_string());
        store::set(ids::MUTED, &Scope::User, Some(json!(muted)), cx);
    }
    let mut names: serde_json::Map<String, serde_json::Value> = store::get(ids::MUTED_NAMES, None);
    names.insert(key.to_string(), json!(name.as_ref()));
    store::set(ids::MUTED_NAMES, &Scope::User, Some(serde_json::Value::Object(names)), cx);
    cx.default_global::<Centre>().entries.retain(|entry| entry.notice.source.as_ref().is_none_or(|(source, _)| *source != key));
    changed(cx);
}

/// Undo [`mute_source`]: `key`'s notifications are told again.
pub fn unmute_source(key: &str, cx: &mut App) {
    let mut muted: Vec<String> = store::get(ids::MUTED, None);
    muted.retain(|muted| muted != key);
    store::set(ids::MUTED, &Scope::User, if muted.is_empty() { None } else { Some(json!(muted)) }, cx);
    let mut names: serde_json::Map<String, serde_json::Value> = store::get(ids::MUTED_NAMES, None);
    if names.remove(key).is_some() {
        store::set(ids::MUTED_NAMES, &Scope::User, if names.is_empty() { None } else { Some(serde_json::Value::Object(names)) }, cx);
    }
}

/// What Settings calls muted source `key`: the name it was muted by, else
/// what the key says (a source muted before names were kept).
pub fn muted_name(key: &str, names: &serde_json::Map<String, serde_json::Value>) -> String {
    if let Some(name) = names.get(key).and_then(|name| name.as_str()) {
        return name.to_string();
    }
    match key.split_once(':') {
        Some(("flow", flow)) => format!("Flow {flow}"),
        Some(("pr", rest)) => rest.rsplit_once(':').map_or_else(|| key.to_string(), |(_, number)| format!("PR #{number}")),
        Some(("task", _)) => "A task".to_string(),
        _ => key.to_string(),
    }
}

/// Mute a whole kind: off in Dove, Windows and sound.
pub fn mute_kind(kind: Kind, cx: &mut App) {
    for channel in ["dove", "windows", "sound"] {
        // "An agent needs me" always shows in Dove; the quiet kinds have
        // no sound to turn off.
        if (kind == Kind::NeedsYou && channel == "dove") || (!kind.has_sound() && channel == "sound") {
            continue;
        }
        store::set(&kind.setting(channel), &Scope::User, Some(json!(false)), cx);
    }
    if kind != Kind::NeedsYou {
        cx.default_global::<Centre>().entries.retain(|entry| entry.notice.kind != kind);
    }
    changed(cx);
}

/// Where one notification goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Route {
    /// Kept in the bell's list.
    pub list: bool,
    /// Shown by Windows.
    pub toast: bool,
    /// Shown as a banner in Dove's corner.
    pub banner: bool,
    pub sound: bool,
}

/// Where a notification of a kind told on `channels` goes, with Dove in
/// front or not, Windows only while you're away (`only_away`), and paused
/// or quiet now. A pause keeps in the list whatever would have been told
/// and says nothing; while Dove is in front, its banner stands in for
/// Windows'.
pub fn route(channels: Channels, in_front: bool, only_away: bool, hushed: bool) -> Route {
    if hushed {
        return Route { list: channels.dove || channels.windows, ..Route::default() };
    }
    let list = channels.dove;
    let toast = channels.windows && !(in_front && only_away);
    let banner = in_front && !toast && (channels.windows || channels.dove);
    Route { list, toast, banner, sound: channels.sound }
}

/// Whether a dove window is the one in front, as the window knows it (the
/// platform's activation, or the automation harness's `active`); for a
/// window being drawn or updated right now, as the platform says.
fn in_front(cx: &mut App) -> bool {
    crate::projects::project_windows(cx).into_iter().any(|handle| match handle.update(cx, |_, window, _| window.is_window_active()) {
        Ok(active) => active,
        Err(_) => cx.active_window() == Some(handle),
    })
}

// ----- Pausing and quiet hours -----

/// Settings › Notifications › Pause notifications, and the bell's menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    HourFromNow,
    /// Until 08:00 tomorrow.
    UntilMorning,
    /// Until resumed.
    UntilResumed,
}

/// Quiet hours: 22:00 to 08:00.
const QUIET_FROM: u32 = 22;
const QUIET_TO: u32 = 8;
/// "Until I resume": far enough.
const FOREVER_MS: i64 = i64::MAX / 2;

/// When a pause started `now` ends, in ms.
pub fn pause_end(pause: Pause, now: DateTime<Local>) -> i64 {
    match pause {
        Pause::HourFromNow => (now + Span::hours(1)).timestamp_millis(),
        Pause::UntilMorning => {
            let morning = (now + Span::days(1)).date_naive().and_time(NaiveTime::from_hms_opt(QUIET_TO, 0, 0).unwrap_or_default());
            Local
                .from_local_datetime(&morning)
                .earliest()
                .map_or_else(|| (now + Span::hours(12)).timestamp_millis(), |at| at.timestamp_millis())
        }
        Pause::UntilResumed => FOREVER_MS,
    }
}

pub fn pause(pause: Pause, cx: &mut App) {
    let until = pause_end(pause, Local::now());
    store::set(ids::PAUSED_UNTIL, &Scope::User, Some(json!(until)), cx);
    changed(cx);
}

pub fn resume(cx: &mut App) {
    store::set(ids::PAUSED_UNTIL, &Scope::User, None, cx);
    changed(cx);
}

/// Until when notifications are paused, when they are.
pub fn paused_until(now: DateTime<Local>) -> Option<i64> {
    let until: i64 = store::get(ids::PAUSED_UNTIL, None);
    (until > now.timestamp_millis()).then_some(until)
}

/// How the bell's chip says a pause: "Paused for 1 hour", "Paused for 25
/// min", "Paused until 08:00", "Paused".
pub fn pause_label(until: i64, now: DateTime<Local>) -> String {
    if until >= FOREVER_MS {
        return "Paused".into();
    }
    let left = (until - now.timestamp_millis()).max(0) / 60_000;
    if left > 50 && left <= 60 {
        "Paused for 1 hour".into()
    } else if left <= 50 {
        format!("Paused for {} min", left.max(1))
    } else {
        format!("Paused until {}", clock(until))
    }
}

/// "15:40" for a time in ms.
pub fn clock(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map_or_else(String::new, |at| at.format("%H:%M").to_string())
}

/// Whether `now` falls in quiet hours (when they are on).
pub fn in_quiet_hours(now: DateTime<Local>) -> bool {
    let hour = now.hour();
    !(QUIET_TO..QUIET_FROM).contains(&hour)
}

/// Paused, or quiet hours now.
fn quiet(now: DateTime<Local>, _: &App) -> bool {
    paused_until(now).is_some() || (store::get::<bool>(ids::QUIET, None) && in_quiet_hours(now))
}

// ----- Time -----

/// How long ago, as the list says it: "now", "2 min", "3 h"; before today
/// the time of day ("16:16"); before yesterday the date ("Mar 3").
pub fn ago(at: DateTime<Local>, now: DateTime<Local>) -> String {
    let minutes = (now - at).num_minutes().max(0);
    match day_of(at, now) {
        Day::Today if minutes < 1 => "now".into(),
        Day::Today if minutes < 60 => format!("{minutes} min"),
        Day::Today => format!("{} h", minutes / 60),
        Day::Yesterday => at.format("%H:%M").to_string(),
        Day::Earlier => at.format("%b %-d").to_string(),
    }
}

/// The list's sections after "Needs you".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Day {
    Today,
    Yesterday,
    Earlier,
}

impl Day {
    pub fn label(self) -> &'static str {
        match self {
            Day::Today => "TODAY",
            Day::Yesterday => "YESTERDAY",
            Day::Earlier => "EARLIER",
        }
    }
}

pub fn day_of(at: DateTime<Local>, now: DateTime<Local>) -> Day {
    let (at, today) = (at.date_naive(), now.date_naive());
    if at >= today {
        Day::Today
    } else if today.pred_opt() == Some(at) {
        Day::Yesterday
    } else {
        Day::Earlier
    }
}

fn trim(entries: &mut Vec<Entry>) {
    while entries.len() > KEEP {
        // The oldest read one, else the oldest that doesn't need you.
        let ix = entries
            .iter()
            .rposition(|entry| entry.read && !entry.needs_you())
            .or_else(|| entries.iter().rposition(|entry| !entry.needs_you()));
        match ix {
            Some(ix) => {
                entries.remove(ix);
            }
            None => break,
        }
    }
}

// ----- Windows notifications, gathered -----

/// One Windows notification: a notice, or several tasks finished together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Batch {
    One(u64),
    /// Tasks that finished while you were away, told as one.
    Finished(Vec<u64>),
}

/// Group what is waiting for Windows: tasks ready to review make one
/// notification when there are several; everything else is its own.
pub fn batch(pending: &[(u64, Kind)]) -> Vec<Batch> {
    let ready: Vec<u64> = pending.iter().filter(|(_, kind)| *kind == Kind::Ready).map(|(id, _)| *id).collect();
    let mut out: Vec<Batch> = Vec::new();
    for (id, kind) in pending {
        match kind {
            Kind::Ready if ready.len() > 1 => {
                if !out.iter().any(|batch| matches!(batch, Batch::Finished(_))) {
                    out.push(Batch::Finished(ready.clone()));
                }
            }
            _ => out.push(Batch::One(*id)),
        }
    }
    out
}

/// Whether Windows/OS toast notifications are still queued to flush.
pub(super) fn has_pending_toasts(cx: &App) -> bool {
    cx.try_global::<Centre>().is_some_and(|centre| centre.flush.is_some() || !centre.pending.is_empty())
}

fn flush_toasts(cx: &mut App) {
    let centre = cx.global_mut::<Centre>();
    centre.flush = None;
    let pending = std::mem::take(&mut centre.pending);
    let kinds: Vec<(u64, Kind)> =
        pending.iter().filter_map(|id| centre.entries.iter().find(|entry| entry.id == *id).map(|entry| (*id, entry.notice.kind))).collect();
    // Still away? Dove may have come to the front meanwhile: the banner then.
    let away = !in_front(cx);
    let only_away: bool = store::get(ids::ONLY_AWAY, None);
    let mut shown_as_banner = Vec::new();
    for batch in batch(&kinds) {
        if !away && only_away {
            let first = match &batch {
                Batch::One(id) => Some(*id),
                Batch::Finished(ids) => ids.first().copied(),
            };
            if let Some(id) = first {
                banner::show(id, cx);
                shown_as_banner.push(id);
            }
            continue;
        }
        toast::show(&batch, cx);
    }
    // What was kept only for Windows goes now; a banner's entry stays
    // until the banner goes ([`forget`]).
    let centre = cx.global_mut::<Centre>();
    centre.entries.retain(|entry| !(entry.read && !listed(entry) && pending.contains(&entry.id) && !shown_as_banner.contains(&entry.id)));
    tray::check_idle(cx);
}

/// A notification by id.
pub fn entry(id: u64, cx: &App) -> Option<Entry> {
    cx.try_global::<Centre>()?.entries.iter().find(|entry| entry.id == id).cloned()
}

/// Run `run` in a dove window, brought to the front (a Windows
/// notification's click, the tray's Open Dove). With none open (Dove in the
/// tray) one opens, and `run` runs there once it is built.
pub fn in_window(run: impl FnOnce(&mut Window, &mut App) + 'static, cx: &mut App) {
    let reopened = crate::projects::project_windows(cx).is_empty();
    if reopened {
        tray::reopen(cx);
    }
    let Some(handle) = crate::projects::project_windows(cx).into_iter().next() else { return };
    let _ = handle.update(cx, |_, window, cx| {
        window.activate_window();
        if reopened {
            window.defer(cx, run);
        } else {
            run(window, cx);
        }
    });
}

/// Open what notification `id` is about, and mark it read.
pub fn open(id: u64, window: &mut Window, cx: &mut App) {
    let Some(entry) = entry(id, cx) else { return };
    mark_read(id, cx);
    if let Some(open) = entry.notice.open {
        open(window, cx);
    }
}

/// Run button `ix` of notification `id`, and mark it read.
pub fn act(id: u64, ix: usize, window: &mut Window, cx: &mut App) {
    let Some(entry) = entry(id, cx) else { return };
    mark_read(id, cx);
    if let Some(action) = entry.notice.actions.get(ix) {
        (action.run)(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 3, day, hour, minute, 0).unwrap()
    }

    #[test]
    fn windows_tells_only_while_away_and_the_banner_stands_in() {
        let all = Channels { dove: true, windows: true, sound: true };
        let away = route(all, false, true, false);
        assert_eq!(away, Route { list: true, toast: true, banner: false, sound: true });
        let front = route(all, true, true, false);
        assert_eq!(front, Route { list: true, toast: false, banner: true, sound: true }, "in front: a banner instead");
        let always = route(all, true, false, false);
        assert!(always.toast && !always.banner, "Windows even in front when asked");
        let dove_only = Channels { dove: true, windows: false, sound: false };
        assert_eq!(route(dove_only, false, true, false), Route { list: true, ..Route::default() }, "away and Dove only: just the list");
        assert!(route(dove_only, true, true, false).banner);
        assert_eq!(route(all, false, true, true), Route { list: true, ..Route::default() }, "paused: collected, nothing said");
    }

    #[test]
    fn several_finished_tasks_make_one_windows_notification() {
        let pending = [(1, Kind::Ready), (2, Kind::Failed), (3, Kind::Ready), (4, Kind::Ready)];
        assert_eq!(batch(&pending), vec![Batch::Finished(vec![1, 3, 4]), Batch::One(2)]);
        assert_eq!(batch(&[(5, Kind::Ready), (6, Kind::NeedsYou)]), vec![Batch::One(5), Batch::One(6)], "one alone is itself");
    }

    #[test]
    fn times_read_like_the_list() {
        let now = at(10, 16, 30);
        assert_eq!(ago(at(10, 16, 28), now), "2 min");
        assert_eq!(ago(at(10, 13, 20), now), "3 h");
        assert_eq!(ago(at(10, 16, 30), now), "now");
        assert_eq!(ago(at(9, 16, 16), now), "16:16");
        assert_eq!(day_of(at(9, 23, 0), now), Day::Yesterday);
        assert_eq!(day_of(at(3, 9, 0), now), Day::Earlier);
        assert_eq!(ago(at(3, 9, 0), now), "Mar 3");
    }

    #[test]
    fn pauses_end_when_they_say() {
        let now = at(10, 14, 40);
        assert_eq!(pause_end(Pause::HourFromNow, now), at(10, 15, 40).timestamp_millis());
        assert_eq!(pause_end(Pause::UntilMorning, now), at(11, 8, 0).timestamp_millis());
        assert_eq!(pause_label(at(10, 15, 40).timestamp_millis(), now), "Paused for 1 hour");
        assert_eq!(pause_label(at(10, 15, 5).timestamp_millis(), now), "Paused for 25 min");
        assert_eq!(pause_label(at(11, 8, 0).timestamp_millis(), now), "Paused until 08:00");
        assert_eq!(pause_label(FOREVER_MS, now), "Paused");
        assert!(in_quiet_hours(at(10, 23, 0)) && in_quiet_hours(at(10, 7, 59)));
        assert!(!in_quiet_hours(at(10, 8, 0)) && !in_quiet_hours(at(10, 21, 59)));
    }

    #[test]
    fn every_channel_a_kind_offers_is_a_setting() {
        // Reading or muting a channel that isn't registered would trip the
        // store's lookup: each one the table and "Mute every" touch exists.
        for kind in Kind::ALL {
            for channel in ["dove", "windows", "sound"] {
                let offered = !(kind == Kind::NeedsYou && channel == "dove") && (channel != "sound" || kind.has_sound());
                assert_eq!(crate::settings::registry::find(&kind.setting(channel)).is_some(), offered, "{}", kind.setting(channel));
            }
        }
    }

    #[test]
    fn a_kind_told_only_outside_dove_reaches_a_banner_or_the_paused_list() {
        let system_only = Channels { dove: false, windows: true, sound: false };
        let front = route(system_only, true, true, false);
        assert!(front.banner && !front.list && !front.toast, "in front: a banner, its entry kept unlisted");
        assert_eq!(route(system_only, false, true, true), Route { list: true, ..Route::default() }, "paused: collected too");
        let nowhere = Channels { dove: false, windows: false, sound: false };
        assert_eq!(route(nowhere, false, true, true), Route::default(), "a kind told nowhere stays untold while paused");
    }

    #[test]
    fn muted_sources_are_named_for_settings() {
        let names: serde_json::Map<String, serde_json::Value> = serde_json::from_value(json!({ "task:abc": "Fix the parser" })).unwrap();
        assert_eq!(muted_name("task:abc", &names), "Fix the parser");
        assert_eq!(muted_name("pr:/home/me/dove:42", &names), "PR #42", "muted before names were kept");
        assert_eq!(muted_name("flow:nightly", &names), "Flow nightly");
        assert_eq!(muted_name("task:old", &names), "A task");
    }
}
