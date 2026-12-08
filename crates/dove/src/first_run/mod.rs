//! The first run: "Welcome to Dove" (design frame 17555,
//! `design/dove-first-run-ivory.png`).
//!
//! One card over the window, five numbered steps (six on macOS) and the
//! ways in:
//!
//! 1. **Agents**: Flock, dove's agent, with where it stands. A click signs
//!    it in to a provider, in place; the user-wide MCP servers other tools
//!    have can be added to it.
//! 2. **Languages**: the compilers and tools found; a missing language
//!    installs in a console.
//! 3. **Theme**: Dusk, Ivory or the system's, applied as it is picked.
//! 4. **Pace** and 5. **Keys**: motion speed and the shortcut preset.
//! 6. **Permissions** (macOS): what dove may use, each with its status and
//!    the button that asks for it ([`crate::permissions`]). Answered once
//!    the ones dove needs are on, or every row was clicked.
//!
//! Then Open a folder, Clone a repository or Connect to a host, or Import
//! VS Code settings. Every choice is saved to `settings.json` the moment it
//! is made. The run ends with a way in or Skip (Esc), which sets
//! `first_run_done`; [`flow`] is the state machine. It shows on the very
//! first launch and from the palette's "Show welcome / first run".
//!
//! Like the settings sheet it is an overlay: render the entity over the
//! workspace at all times; it draws nothing while hidden.

mod agents;
mod console;
mod flow;
pub mod keymap;
mod langs;
mod mcp_share;
mod migrate;
mod start;
pub mod theme_choice;
mod vscode;

use std::{path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use dove_llm::catalog::spec;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    spinner::Spinner,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub use self::migrate::first_run_done;
use self::{
    agents::{Card, CardState},
    flow::{Flow, Outcome, Start, Step},
    keymap::Keymap,
    langs::{Detection, Lang},
    mcp_share::Survey,
    theme_choice::{ThemeChoice, apply_theme},
};
use crate::{
    agents::{AgentStore, AgentStoreEvent},
    chrome::agent_stack::flock_logo,
    motion,
    panes::{file_icon, home_relative},
    permissions::{self, Permissions},
    settings::{Pace, Settings},
    settings_sheet::{
        SettingsPage,
        login::{self, Bridge, LoginEvent, LoginView, PanelButtons},
        providers::{
            roster::{Entry, Method},
            run_login,
        },
    },
    theme::{Tokens, tokens},
};

/// What the workspace does for the first run.
pub enum FirstRunEvent {
    /// A setting was saved (theme, pace, keys, an import): re-read them.
    Changed,
    /// Make this the workspace folder (opened or cloned).
    OpenFolder(PathBuf),
    /// Open the settings sheet on this page, over the first run.
    OpenSettings(SettingsPage),
    /// Open the host switcher (SSH hosts, WSL distros) to connect.
    ConnectHost,
}

// Sizes from the frame (FigCraft 17555) that no token covers.
const CARD_WIDTH: f32 = 940.;
const CARD_HEIGHT: f32 = 780.;
const CARD_RADIUS: f32 = 24.;
const CARD_PAD_X: f32 = 40.;
const CARD_PAD_Y: f32 = 28.;
/// Room kept around the card in a small window.
const CARD_MARGIN: f32 = 24.;
const SECTION_GAP: f32 = 18.;
const LOGO_WIDTH: f32 = 40.;
const LOGO_HEIGHT: f32 = 37.8;
const TITLE_SIZE: f32 = 24.;
const SUBTITLE_SIZE: f32 = 13.5;
const SKIP_SIZE: f32 = 13.;
const STEP_GAP: f32 = 16.;
const BADGE: f32 = 24.;
const BADGE_TEXT: f32 = 11.5;
const STEP_TITLE_SIZE: f32 = 14.5;
const NOTE_SIZE: f32 = 12.5;
const AGENT_CARD_WIDTH: f32 = 140.;
const AGENT_LOGO: f32 = 28.;
const AGENT_NAME_SIZE: f32 = 12.5;
const AGENT_META_SIZE: f32 = 11.;
const SELECTED_STROKE: f32 = 1.5;
const STATUS_DOT: f32 = 7.;
const CHIP_RADIUS: f32 = 11.;
const CHIP_ICON: f32 = 17.;
const CHIP_TEXT: f32 = 13.;
const CHECK_SMALL: f32 = 13.;
const PREVIEW_WIDTH: f32 = 200.;
const PREVIEW_HEIGHT: f32 = 104.;
const PREVIEW_RADIUS: f32 = 11.;
const THEME_GAP: f32 = 14.;
const RADIO: f32 = 13.;
const SEG_PAD: f32 = 3.;
const SEG_GAP: f32 = 2.;
const SEG_PAD_X: f32 = 14.;
const SEG_PAD_Y: f32 = 5.;
const SEG_RADIUS: f32 = 10.;
const SEG_THUMB_RADIUS: f32 = 8.;
/// The selected segment's `0 1 3` shadow is black at 9.4% in the frame:
/// the theme's shadow colour scaled down, as in the settings sheet.
const SEG_SHADOW_OPACITY: f32 = 0.47;
const BUTTON_TEXT: f32 = 13.5;
const BUTTON_ICON: f32 = 15.;
const BUTTON_RADIUS: f32 = 10.;
const FIELD_HEIGHT: f32 = 36.;
/// The frame's backdrop: soft blobs of clay, sage and sand over the window.
const BLOB_BLUR: f32 = 160.;

/// Entrance fade of the overlay, and its exit.
const FADE_IN: Duration = Duration::from_millis(220);
const FADE_OUT: Duration = Duration::from_millis(160);
/// How far the card rises from.
const RISE_FROM: f32 = 28.;
/// Fade and lift of each step as the card comes in.
const STEP_IN: Duration = Duration::from_millis(240);
const STEP_LIFT: f32 = 6.;
/// A badge's number turning into a check.
const CHECK_IN: Duration = Duration::from_millis(200);

const PACES: [Pace; 3] = [Pace::Calm, Pace::Balanced, Pace::Fast];
const PACE_LABELS: [&str; 3] = ["Calm", "Balanced", "Fast"];
/// In the order of `Keymap::ALL`; the settings sheet's Keys row shares them.
pub(crate) const KEY_LABELS: [&str; 4] = ["Dove", "VS Code", "JetBrains", "Vim"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Hidden,
    Open,
    /// Fading out; becomes `Hidden` when the fade ends.
    Closing,
}

/// How many of the catalog's subscription logins the strip offers (the
/// rest are in Settings › Providers).
const QUICK_LOGINS: usize = 4;

/// Flock's sign-in strip under the agent cards.
struct FlockSignIn {
    /// The first subscription logins of the catalog's sign-in order: the
    /// provider and its login's index.
    quick: Vec<(Entry, usize)>,
    login: Option<Login>,
    /// The last result, and whether it is an error.
    note: Option<(SharedString, bool)>,
}

/// A login running for Flock.
struct Login {
    /// The provider's name.
    name: String,
    bridge: Arc<Bridge>,
    view: LoginView,
    _events: Task<()>,
}

/// The strip's logins: the first [`QUICK_LOGINS`] providers of the catalog's
/// sign-in order that sign in (a browser, a code or a login of their own),
/// leaving out the ones with an account risk (Settings asks about those).
fn quick_logins() -> Vec<(Entry, usize)> {
    spec::providers()
        .login_roster()
        .map(Entry::from_spec)
        .filter(|entry| entry.warning.is_none() && entry.store_as.is_none())
        .filter_map(|entry| {
            let method = entry.methods.iter().position(Method::signs_in)?;
            Some((entry, method))
        })
        .take(QUICK_LOGINS)
        .collect()
}

pub struct FirstRun {
    focus_handle: FocusHandle,
    visibility: Visibility,
    /// Bumped on every show and hide: keys the entrance animations.
    generation: u64,
    restore_focus: Option<FocusHandle>,
    restore_pending: bool,
    close_task: Option<Task<()>>,
    flow: Flow,
    /// The stored settings as of the last show or change.
    settings: Settings,
    store: Entity<AgentStore>,

    // Agents.
    /// Flock's card, once the store has its entry.
    card: Option<Card>,
    flock: Option<FlockSignIn>,
    paste_field: Entity<InputState>,

    // MCP servers.
    survey: Option<Survey>,
    survey_task: Option<Task<()>>,
    sharing: bool,
    share_note: Option<(SharedString, bool)>,

    // Languages.
    langs: Option<Detection>,
    lang_busy: Option<Lang>,
    lang_error: Option<SharedString>,

    // The ways in.
    url_field: Entity<InputState>,
    start_error: Option<SharedString>,
    clone_task: Option<Task<()>>,
    vscode: Option<PathBuf>,
    import_note: Option<(SharedString, bool)>,

    /// Track geometry of the pace and keys controls, measured once.
    pace_spans: Option<Rc<[(Pixels, Pixels)]>>,
    key_spans: Option<Rc<[(Pixels, Pixels)]>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FirstRunEvent> for FirstRun {}

impl Focusable for FirstRun {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FirstRun {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let paste_field =
            cx.new(|cx| InputState::new(window, cx).placeholder("Paste the URL the browser ended on, or the code"));
        let url_field =
            cx.new(|cx| InputState::new(window, cx).placeholder("Repository URL, e.g. https://github.com/owner/repo.git"));
        let store = AgentStore::global(cx);
        let mut subscriptions = vec![
            cx.subscribe(&store, |this, _, event: &AgentStoreEvent, cx| {
                if matches!(event, AgentStoreEvent::Changed) && this.visibility == Visibility::Open {
                    this.rebuild_card(cx);
                }
            }),
            cx.subscribe_in(&paste_field, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_paste(window, cx);
                }
            }),
            cx.subscribe_in(&url_field, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.submit_clone(window, cx),
                InputEvent::Change
                    if this.start_error.take().is_some() => {
                        cx.notify();
                    }
                _ => {}
            }),
        ];
        if let Some(permissions) = Permissions::global(cx) {
            subscriptions.push(cx.observe(&permissions, |this, _, cx| {
                if this.visibility == Visibility::Open {
                    this.check_permissions(cx);
                    cx.notify();
                }
            }));
        }
        Self {
            focus_handle: cx.focus_handle(),
            visibility: Visibility::Hidden,
            generation: 0,
            restore_focus: None,
            restore_pending: false,
            close_task: None,
            flow: Flow::new(),
            settings: Settings::load(),
            store,
            card: None,
            flock: None,
            paste_field,
            survey: None,
            survey_task: None,
            sharing: false,
            share_note: None,
            langs: None,
            lang_busy: None,
            lang_error: None,
            url_field,
            start_error: None,
            clone_task: None,
            vscode: None,
            import_note: None,
            pace_spans: None,
            key_spans: None,
            _subscriptions: subscriptions,
        }
    }

    /// Open the first run from its start: everything is detected again.
    /// Focus goes back to what had it when the run ends, or to `fallback`
    /// (the workspace) when nothing had it yet, as on the first launch.
    pub fn show(&mut self, fallback: FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        if self.visibility == Visibility::Open {
            return;
        }
        if self.visibility == Visibility::Hidden {
            self.restore_focus = Some(window.focused(cx).unwrap_or(fallback));
        }
        self.visibility = Visibility::Open;
        self.generation += 1;
        self.restore_pending = false;
        self.close_task = None;
        self.flow = Flow::new();
        self.check_permissions(cx);
        Permissions::refresh_global(cx);
        self.settings = Settings::load();
        self.share_note = None;
        self.lang_error = None;
        self.start_error = None;
        self.import_note = None;
        self.flock = None;
        self.sharing = false;
        self.langs = None;
        self.rebuild_card(cx);
        self.detect(cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        if self.visibility != Visibility::Open {
            return;
        }
        self.visibility = Visibility::Closing;
        self.generation += 1;
        self.restore_pending = true;
        self.close_flock(cx);
        self.clone_task = None;
        let fade = motion::duration(FADE_OUT, cx);
        self.close_task = Some(cx.spawn(async move |this, cx| {
            if !fade.is_zero() {
                cx.background_executor().timer(fade).await;
            }
            let _ = this.update(cx, |this, cx| {
                if this.visibility == Visibility::Closing {
                    this.visibility = Visibility::Hidden;
                    this.close_task = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// End the run with `outcome`: mark it done and close. False when it
    /// had already ended or the outcome doesn't fit (see [`Flow::finish`]).
    fn finish(&mut self, outcome: Outcome, cx: &mut Context<Self>) -> bool {
        if !self.flow.finish(outcome) {
            return false;
        }
        self.store_setting(cx, |settings| settings.first_run_done = true);
        self.hide(cx);
        true
    }

    fn skip(&mut self, cx: &mut Context<Self>) {
        self.finish(Outcome::Skipped, cx);
    }

    /// Load, change and save `settings.json`, keep the copy and tell the
    /// workspace.
    fn store_setting(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        let mut stored = Settings::load();
        change(&mut stored);
        if let Err(err) = stored.save() {
            log::warn!("could not save settings: {err:#}");
        }
        self.settings = stored;
        cx.emit(FirstRunEvent::Changed);
        cx.notify();
    }

    // Detection.

    /// Look around the machine: languages and VS Code's settings.
    fn detect(&mut self, cx: &mut Context<Self>) {
        let langs = cx.background_executor().spawn(langs::detect());
        cx.spawn(async move |this, cx| {
            let detection = langs.await;
            let _ = this.update(cx, |this, cx| {
                this.langs = Some(detection);
                cx.notify();
            });
        })
        .detach();
        let found = cx.background_executor().spawn(async { vscode::settings_path() });
        cx.spawn(async move |this, cx| {
            let vscode = found.await;
            let _ = this.update(cx, |this, cx| {
                this.vscode = vscode;
                cx.notify();
            });
        })
        .detach();
    }

    /// Flock's card from the store's entry, then the MCP survey once the
    /// store has looked for servers.
    fn rebuild_card(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.card = store.flock().map(Card::new);
        let loaded = !store.loading();
        let servers = store.mcp_servers().to_vec();
        if loaded && !self.sharing {
            let survey = cx.background_executor().spawn(async move {
                let flock_names = mcp_share::flock_names();
                mcp_share::plan(&servers, &flock_names)
            });
            self.survey_task = Some(cx.spawn(async move |this, cx| {
                let survey = survey.await;
                let _ = this.update(cx, |this, cx| {
                    this.survey = Some(survey);
                    this.survey_task = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    // Flock's sign-in.

    fn toggle_flock(&mut self, cx: &mut Context<Self>) {
        if self.flock.is_some() {
            self.close_flock(cx);
            cx.notify();
            return;
        }
        self.flock = Some(FlockSignIn { quick: quick_logins(), login: None, note: None });
        cx.notify();
    }

    /// Close the strip, cancelling a login that waits for a paste.
    fn close_flock(&mut self, _cx: &mut Context<Self>) {
        if let Some(login) = self.flock.take().and_then(|flock| flock.login) {
            login.bridge.close();
        }
    }

    /// Run the strip's `ix`th login.
    fn flock_sign_in(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flock) = &mut self.flock else { return };
        if flock.login.is_some() {
            return;
        }
        let Some((entry, index)) = flock.quick.get(ix).cloned() else { return };
        let Some(method) = entry.methods.get(index).cloned() else { return };
        let id = entry.id.to_string();
        let spawned = login::spawn("flock-login", move |ui| run_login(&*dove_agents::native::auth()?, &id, index, &method, ui));
        let (bridge, rx) = match spawned {
            Ok(login) => login,
            Err(err) => {
                flock.note = Some((format!("Sign-in failed: {err}").into(), true));
                cx.notify();
                return;
            }
        };
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let finished = matches!(event, LoginEvent::Finished(_));
                let alive = this.update_in(cx, |this, window, cx| this.on_login(event, window, cx));
                if finished || alive.is_err() {
                    break;
                }
            }
        });
        flock.note = None;
        flock.login = Some(Login { name: entry.name, bridge, view: LoginView::default(), _events: events });
        self.paste_field.update(cx, |field, cx| field.set_value("", window, cx));
        // Esc cancels a login that shows no field (a device code).
        self.focus_handle.focus(window, cx);
        self.flow.confirm(Step::Agents);
        cx.notify();
    }

    fn on_login(&mut self, event: LoginEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flock) = &mut self.flock else { return };
        let Some(login) = &mut flock.login else { return };
        match login.view.apply(event) {
            login::Step::Nothing => {}
            login::Step::OpenBrowser(url) => crate::automation::open_url(&url, cx),
            login::Step::Ask(prompt) => self.paste_field.update(cx, |field, cx| {
                let placeholder = prompt.placeholder.clone().filter(|placeholder| !placeholder.is_empty());
                field.set_masked(prompt.secret, window, cx);
                field.set_placeholder(
                    placeholder.unwrap_or_else(|| "Paste the URL the browser ended on, or the code".into()),
                    window,
                    cx,
                );
                field.set_value("", window, cx);
                field.focus(window, cx);
            }),
            login::Step::Finished(result) => {
                flock.login = None;
                match result {
                    Ok(()) => flock.note = None,
                    Err(err) => flock.note = Some((format!("Sign-in failed: {err}").into(), true)),
                }
                self.credentials_changed(cx);
            }
        }
        cx.notify();
    }

    /// ↵ or Continue: hand the answer (a pasted redirect URL, a domain) to
    /// the login.
    fn submit_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.paste_field.read(cx).value().trim().to_string();
        let Some(login) = self.flock.as_mut().and_then(|flock| flock.login.as_mut()) else { return };
        let Some(prompt) = login.view.field() else { return };
        if text.is_empty() && !prompt.allow_empty {
            return;
        }
        login.bridge.answer(text);
        login.view.answered();
        self.paste_field.update(cx, |field, cx| field.set_value("", window, cx));
        cx.notify();
    }

    fn copy_code(&mut self, cx: &mut Context<Self>) {
        let Some(login) = self.flock.as_mut().and_then(|flock| flock.login.as_mut()) else { return };
        let Some(device) = &login.view.device else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(device.user_code.clone()));
        login.view.copied = true;
        cx.notify();
    }

    fn cancel_login(&mut self, cx: &mut Context<Self>) {
        if let Some(login) = self.flock.as_mut().and_then(|flock| flock.login.take()) {
            login.bridge.close();
        }
        cx.notify();
    }

    /// Flock's credentials changed: the store reads its entry again, and
    /// the card follows.
    fn credentials_changed(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.refresh_flock(cx));
    }

    // MCP servers.

    fn share_mcp(&mut self, cx: &mut Context<Self>) {
        let Some(survey) = &self.survey else { return };
        if self.sharing || survey.missing.is_empty() {
            return;
        }
        self.sharing = true;
        self.share_note = None;
        self.flow.confirm(Step::Agents);
        let missing = survey.missing.clone();
        let work = cx.background_executor().spawn(async move { mcp_share::share(&missing) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.share_note = Some(match result {
                    Ok(added) => {
                        let servers = if added == 1 { "1 server".to_string() } else { format!("{added} servers") };
                        (format!("Added {servers} to Flock").into(), false)
                    }
                    Err(err) => {
                        this.sharing = false;
                        (format!("Couldn't add them: {err}").into(), true)
                    }
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // Languages.

    fn lang_clicked(&mut self, lang: Lang, cx: &mut Context<Self>) {
        if self.lang_busy.is_some() || !console::available() {
            return;
        }
        let Some(detection) = &self.langs else { return };
        if detection.found(lang).is_some() {
            return;
        }
        let Some(install) = langs::install(lang, detection.npm) else { return };
        self.lang_busy = Some(lang);
        self.lang_error = None;
        self.flow.confirm(Step::Languages);
        let title = install.label.clone();
        let job = cx.background_executor().spawn(async move {
            let program = crate::toolchains::find_program(install.program).unwrap_or_else(|| PathBuf::from(install.program));
            console::run(&title, &program, &install.args, true)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(err) = result {
                    this.lang_error = Some(err.into());
                }
                cx.notify();
            });
            let detection = cx.background_executor().spawn(langs::detect()).await;
            let _ = this.update(cx, |this, cx| {
                this.lang_busy = None;
                this.langs = Some(detection);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // Theme, pace and keys.

    fn choose_theme(&mut self, choice: ThemeChoice, window: &mut Window, cx: &mut Context<Self>) {
        self.flow.confirm(Step::Theme);
        apply_theme(choice.resolve(window.appearance()), cx);
        self.store_setting(cx, |settings| settings.theme = Some(choice.setting().to_string()));
    }

    fn choose_pace(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) {
        let pace = PACES[ix];
        self.flow.confirm(Step::Pace);
        motion::set_pace(pace, cx);
        self.store_setting(cx, |settings| settings.pace = pace);
    }

    fn choose_keys(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) {
        let keymap = Keymap::ALL[ix];
        self.flow.confirm(Step::Keys);
        keymap::switch(self.settings.keymap, keymap, cx);
        self.store_setting(cx, |settings| settings.keymap = keymap);
    }

    fn import_vscode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.vscode.clone() else { return };
        let appearance = window.appearance();
        let work = cx.background_executor().spawn(async move {
            let text = std::fs::read_to_string(&path).map_err(|err| format!("couldn't read {}: {err}", path.display()))?;
            vscode::parse(&text).ok_or_else(|| format!("{} isn't a settings object", path.display()))
        });
        cx.spawn(async move |this, cx| {
            let imported = work.await;
            let _ = this.update(cx, |this, cx| {
                match imported {
                    Ok(imported) => {
                        let previous = this.settings.keymap;
                        let mut summary = String::new();
                        this.store_setting(cx, |settings| summary = imported.apply_to(settings));
                        if let Some(theme) = imported.theme {
                            apply_theme(theme.resolve(appearance), cx);
                            this.flow.confirm(Step::Theme);
                        }
                        keymap::switch(previous, imported.keymap, cx);
                        this.settings.apply_motion(cx);
                        this.flow.confirm(Step::Keys);
                        this.import_note = Some((format!("Imported {summary} from VS Code").into(), false));
                    }
                    Err(err) => this.import_note = Some((err.into(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // The ways in.

    fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flow.start() != Start::Choose {
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                if this.finish(Outcome::OpenedFolder, cx) {
                    cx.emit(FirstRunEvent::OpenFolder(path));
                }
            });
        })
        .detach();
    }

    fn begin_clone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flow.begin_clone() {
            self.start_error = None;
            self.url_field.update(cx, |field, cx| field.focus(window, cx));
            cx.notify();
        }
    }

    /// Connect to a host: the run ends and the host switcher takes over.
    fn connect_host(&mut self, cx: &mut Context<Self>) {
        if self.finish(Outcome::Connected, cx) {
            cx.emit(FirstRunEvent::ConnectHost);
        }
    }

    fn cancel_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flow.cancel_start() {
            self.start_error = None;
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    /// Clone: check the URL, ask where to put the clone, then run it.
    fn submit_clone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flow.start() != Start::Clone {
            return;
        }
        let url = self.url_field.read(cx).value().trim().to_string();
        let Some(name) = start::repo_dir_name(&url) else {
            self.start_error = Some("Enter a repository URL, like https://github.com/owner/repo.git".into());
            cx.notify();
            return;
        };
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(format!("Clone {name} into").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(parent) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| this.run_clone(url, parent, cx));
        })
        .detach();
    }

    fn run_clone(&mut self, url: String, parent: PathBuf, cx: &mut Context<Self>) {
        if !self.flow.clone_started() {
            return;
        }
        self.start_error = None;
        let job = cx.background_executor().spawn(async move { start::clone(&url, &parent) });
        self.clone_task = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.clone_task = None;
                match result {
                    Ok(folder) => {
                        if this.finish(Outcome::Cloned, cx) {
                            cx.emit(FirstRunEvent::OpenFolder(folder));
                        }
                    }
                    Err(err) => {
                        this.flow.clone_failed();
                        this.start_error = Some(err.into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.visibility != Visibility::Open || event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                if self.flock.as_ref().is_some_and(|flock| flock.login.is_some()) {
                    self.cancel_login(cx);
                } else if self.flock.is_some() {
                    self.close_flock(cx);
                    cx.notify();
                } else if self.flow.start() == Start::Clone {
                    self.cancel_start(window, cx);
                } else {
                    self.skip(cx);
                }
                cx.stop_propagation();
            }
            "enter" if self.focus_handle.is_focused(window) && self.flow.start() == Start::Choose => {
                self.open_folder(window, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    /// Confirm Permissions once it is answered ([`Permissions::answered`]).
    fn check_permissions(&mut self, cx: &App) {
        if Permissions::global(cx).is_some_and(|permissions| permissions.read(cx).answered()) {
            self.flow.confirm(Step::Permissions);
        }
    }

    // Drawing.

    /// The Permissions step's rows, one line each; none off macOS.
    fn render_permissions(&self, t: &Tokens, cx: &App) -> Option<Div> {
        let statuses = Permissions::global(cx)?.read(cx).statuses().to_vec();
        let last = statuses.len().checked_sub(1)?;
        let rows = statuses
            .iter()
            .enumerate()
            .map(|(ix, (permission, status))| permissions::row(*permission, *status, permissions::Layout::Compact, ix == last, t));
        Some(v_flex().w_full().children(rows))
    }

    /// `element` fading and lifting in as the `index`th section of the card.
    fn enter(&self, element: impl IntoElement, index: usize, cx: &App) -> AnyElement {
        let delay = motion::stagger(index, cx);
        let total = (delay + motion::duration(STEP_IN, cx)).max(Duration::from_millis(1));
        div()
            .relative()
            .flex_none()
            .w_full()
            .child(element)
            .with_animation(
                ElementId::NamedInteger("first-run-enter".into(), (self.generation << 8) | index as u64),
                Animation::new(total),
                move |wrapper, t| {
                    let t = motion::delayed(t, delay, total);
                    let eased = 1. - (1. - t).powi(5);
                    wrapper.opacity(eased).top(px(STEP_LIFT * (1. - eased)))
                },
            )
            .into_any_element()
    }

    /// A numbered step: its badge (a check once answered), title, note and
    /// `content`.
    fn step(&self, step: Step, title: &'static str, note: Option<SharedString>, content: impl IntoElement, t: &Tokens, cx: &App) -> Div {
        let badge = div()
            .flex_none()
            .size(px(BADGE))
            .rounded(px(BADGE / 2.))
            .flex()
            .items_center()
            .justify_center()
            .bg(t.accent_tint)
            .text_color(t.accent)
            .text_size(px(BADGE_TEXT))
            .font_weight(FontWeight::SEMIBOLD);
        let badge = if self.flow.is_confirmed(step) {
            let fade = motion::duration(CHECK_IN, cx).max(Duration::from_millis(1));
            badge.child(
                Icon::new(IconName::Check)
                    .size(px(CHECK_SMALL))
                    .text_color(t.accent)
                    .with_animation(
                        ElementId::NamedInteger("first-run-check".into(), step as u64),
                        Animation::new(fade),
                        |icon, t| icon.opacity(1. - (1. - t).powi(3)),
                    ),
            )
        } else {
            badge.child(step.number().to_string())
        };
        h_flex()
            .w_full()
            .items_start()
            .gap(px(STEP_GAP))
            .child(badge)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(9.))
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(STEP_TITLE_SIZE))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(title),
                            )
                            .when_some(note, |title, note| {
                                title.child(div().text_size(px(NOTE_SIZE)).text_color(t.text_muted).child(note))
                            }),
                    )
                    .child(content),
            )
    }

    fn render_header(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = t.text_muted;
        let hover = t.text_secondary;
        h_flex()
            .flex_none()
            .w_full()
            .gap(px(STEP_GAP))
            .items_center()
            .child(
                div()
                    .flex_none()
                    .w(px(LOGO_WIDTH))
                    .h(px(LOGO_WIDTH))
                    .pt(px(2.))
                    .child(img(t.brand_mark).w(px(LOGO_WIDTH)).h(px(LOGO_HEIGHT))),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(TITLE_SIZE))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text)
                            .child("Welcome to Dove"),
                    )
                    .child(
                        div()
                            .text_size(px(SUBTITLE_SIZE))
                            .text_color(t.text_secondary)
                            .child("Dove looked around this machine. Confirm what it found, then you are in."),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("first-run-skip")
                    .flex_none()
                    .text_size(px(SKIP_SIZE))
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(move |style| style.text_color(hover))
                    .tooltip(|window, cx| Tooltip::new("Skip the welcome (Esc). It's in the palette later.").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.skip(cx)))
                    .child("Skip"),
            )
    }

    fn render_agents(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(card) = &self.card else {
            return h_flex()
                .gap(px(8.))
                .child(Spinner::new().xsmall().color(t.text_muted))
                .child(div().text_size(px(NOTE_SIZE)).text_color(t.text_muted).child("Opening Flock…"))
                .into_any_element();
        };
        let actionable = card.state == CardState::SignIn;
        let ready = card.state == CardState::Ready;
        let unavailable = matches!(card.state, CardState::Unavailable(_));
        let status: AnyElement = match &card.state {
            CardState::Ready => Icon::new(IconName::Check).size(px(14.)).text_color(t.accent).into_any_element(),
            CardState::SignIn => div()
                .size(px(STATUS_DOT))
                .rounded_full()
                .bg(t.warning)
                .into_any_element(),
            CardState::Unavailable(_) => div().into_any_element(),
        };
        let logo = flock_logo(px(AGENT_LOGO), t);
        // The version and the state, breaking between them when the
        // card is too narrow for one line.
        let subtitle_color = if actionable { t.warning } else { t.text_muted };
        let subtitle: AnyElement = match card.subtitle_parts() {
            (Some(version), word) => h_flex()
                .w_full()
                .flex_wrap()
                .gap_x(px(3.))
                .child(div().flex_none().child(format!("{version} ·")))
                .child(div().flex_none().child(word))
                .into_any_element(),
            (None, word) => div().child(word).into_any_element(),
        };
        let hover_bg = t.hover_bg;
        let tooltip: Option<SharedString> = if actionable {
            Some("Sign Flock in to a provider".into())
        } else {
            card.version.as_ref().map(|version| format!("{} {version}", card.name).into())
        };
        let element = v_flex()
            .id("first-run-flock")
            .w(px(AGENT_CARD_WIDTH))
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(12.))
            .map(|card_el| {
                if ready {
                    card_el.bg(t.panel_bg).border(px(SELECTED_STROKE)).border_color(t.accent)
                } else if unavailable {
                    card_el.bg(t.raised_bg.opacity(0.6)).border_1().border_color(t.border_strong).opacity(0.75)
                } else {
                    card_el.bg(t.panel_bg).border_1().border_color(t.border_strong)
                }
            })
            .when(actionable, |card_el| {
                card_el
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover_bg).opacity(1.))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_flock(cx)))
            })
            .when_some(tooltip, |card_el, tooltip| {
                card_el.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            })
            .child(h_flex().w_full().items_center().child(logo).child(div().flex_1()).child(status))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(AGENT_NAME_SIZE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(card.name.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(AGENT_META_SIZE))
                            .text_color(subtitle_color)
                            .child(subtitle),
                    ),
            );

        let mut column = v_flex().w_full().gap(px(9.)).child(element);
        if self.flock.is_some() {
            column = column.child(self.render_flock(t, cx));
        }
        if let Some(mcp) = self.render_mcp(t, cx) {
            column = column.child(mcp);
        }
        column.into_any_element()
    }

    fn render_flock(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(flock) = &self.flock else { return div().into_any_element() };
        let strip = v_flex().w_full().gap(px(6.)).px(px(12.)).py(px(8.)).rounded(px(10.)).bg(t.raised_bg);
        if let Some(login) = &flock.login {
            let cancel = text_button("first-run-login-cancel", "Cancel", t)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_login(cx)));
            let submit = outline_button("first-run-login-continue", t)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit_paste(window, cx)))
                .child("Continue");
            let copy = outline_button("first-run-login-copy", t)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_code(cx)))
                .child(if login.view.copied { "Copied" } else { "Copy" });
            let buttons = PanelButtons {
                cancel: cancel.into_any_element(),
                submit: submit.into_any_element(),
                copy: copy.into_any_element(),
            };
            return strip
                .px_0()
                .py_0()
                .pt(px(8.))
                .child(
                    div()
                        .px(px(12.))
                        .text_size(px(NOTE_SIZE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(format!("Signing Flock in to {}", login.name)),
                )
                .child(login::panel(&login.view, &self.paste_field, 12., buttons, t))
                .into_any_element();
        }
        const IDS: [&str; QUICK_LOGINS] =
            ["first-run-flock-login-0", "first-run-flock-login-1", "first-run-flock-login-2", "first-run-flock-login-3"];
        let buttons = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(8.))
            .items_center()
            .child(div().text_size(px(NOTE_SIZE)).text_color(t.text_secondary).child("Sign Flock in with"))
            .children(flock.quick.iter().zip(IDS).enumerate().map(|(ix, ((entry, _), id))| {
                outline_button(id, t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.flock_sign_in(ix, window, cx)))
                    .child(entry.name.clone())
            }))
            .child(
                outline_button("first-run-flock-more", t)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(FirstRunEvent::OpenSettings(SettingsPage::Providers))
                    }))
                    .child("API key or other provider…"),
            )
            .child(div().flex_1())
            .child(text_button("first-run-flock-close", "Close", t).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.close_flock(cx);
                cx.notify();
            })));
        strip
            .child(buttons)
            .when_some(flock.note.clone(), |strip, (note, error)| strip.child(note_line(note, error, t)))
            .into_any_element()
    }

    fn render_mcp(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let survey = self.survey.as_ref().filter(|survey| survey.count > 0)?;
        let files: Vec<SharedString> = survey.files.iter().map(|file| home_relative(file)).collect();
        let place = match files.as_slice() {
            [] => String::new(),
            [one] => format!(" in {one}"),
            [one, two] => format!(" in {one} and {two}"),
            [one, two, rest @ ..] => format!(" in {one}, {two} and {} more", rest.len()),
        };
        let servers = if survey.count == 1 { "server" } else { "servers" };
        let text = format!("{} MCP {servers}{place}", survey.count);
        let action: AnyElement = if self.sharing && self.share_note.is_none() {
            Spinner::new().xsmall().color(t.text_secondary).into_any_element()
        } else if let Some((note, error)) = &self.share_note {
            div()
                .text_size(px(12.))
                .text_color(if *error { t.danger } else { t.status_done })
                .child(note.clone())
                .into_any_element()
        } else if survey.missing.is_empty() {
            div()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child("Flock has them all")
                .into_any_element()
        } else if self.card.as_ref().is_some_and(|card| !matches!(card.state, CardState::Unavailable(_))) {
            let accent = t.accent;
            let names: Vec<&str> = survey.missing.iter().map(|server| &*server.name).collect();
            let tooltip: SharedString = format!("Add {} to Flock's mcp.json", names.join(", ")).into();
            div()
                .id("first-run-share-mcp")
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(accent)
                .cursor_pointer()
                .hover(|style| style.opacity(0.75))
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.share_mcp(cx)))
                .child("Add to Flock")
                .into_any_element()
        } else {
            div().into_any_element()
        };
        // A row of its own so the tinted strip hugs its text, as in the frame.
        Some(
            h_flex()
                .w_full()
                .child(
                    h_flex()
                        .flex_none()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(7.))
                        .rounded(px(10.))
                        .bg(t.raised_bg)
                        .child(Icon::new(IconName::Plug).size(px(14.)).text_color(t.text_secondary))
                        .child(div().text_size(px(NOTE_SIZE)).text_color(t.text).child(text))
                        .child(div().w(px(10.)))
                        .child(action),
                )
                .into_any_element(),
        )
    }

    fn render_langs(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let detection = self.langs.as_ref();
        let mut chips = h_flex().w_full().flex_wrap().gap(px(8.));
        for (ix, lang) in Lang::ALL.into_iter().enumerate() {
            let found = detection.and_then(|detection| detection.found(lang));
            let busy = self.lang_busy == Some(lang);
            let install = detection
                .filter(|_| found.is_none() && console::available())
                .and_then(|detection| langs::install(lang, detection.npm));
            let actionable = install.is_some() && self.lang_busy.is_none();
            let tooltip: Option<SharedString> = match (found, &install) {
                (Some(found), _) => Some(found.tools.join(" · ").into()),
                (None, Some(install)) => Some(install.label.clone().into()),
                (None, None) if detection.is_some() => Some(format!("{} isn't installed", lang.label()).into()),
                _ => None,
            };
            let hover_bg = t.hover_bg;
            let chip = h_flex()
                .id(("first-run-lang", ix))
                .gap(px(8.))
                .pl(px(9.))
                .pr(px(13.))
                .py(px(7.))
                .rounded(px(CHIP_RADIUS))
                .map(|chip| {
                    if found.is_some() {
                        chip.bg(t.panel_bg).border(px(SELECTED_STROKE)).border_color(t.accent)
                    } else {
                        chip.bg(t.raised_bg.opacity(0.6)).border_1().border_color(t.border_strong)
                    }
                })
                .when(actionable, |chip| {
                    chip.cursor_pointer()
                        .hover(move |style| style.bg(hover_bg))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.lang_clicked(lang, cx)))
                })
                .when_some(tooltip, |chip, tooltip| {
                    chip.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                })
                .child(file_icon(std::path::Path::new(lang.icon_file()), t.text_secondary, t).size(px(CHIP_ICON)))
                .child(
                    div()
                        .text_size(px(CHIP_TEXT))
                        .font_weight(if found.is_some() { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                        .text_color(if found.is_some() { t.text } else { t.text_secondary })
                        .child(lang.label()),
                )
                .when(found.is_some(), |chip| {
                    chip.child(Icon::new(IconName::Check).size(px(CHECK_SMALL)).text_color(t.accent))
                })
                .when(busy, |chip| chip.child(Spinner::new().xsmall().color(t.text_secondary)));
            chips = chips.child(chip);
        }
        let summary = match detection {
            None => h_flex()
                .gap(px(8.))
                .child(Spinner::new().xsmall().color(t.text_muted))
                .child(div().text_size(px(NOTE_SIZE)).text_color(t.text_muted).child("Looking for compilers and tools…")),
            Some(detection) if detection.summary.is_empty() => h_flex()
                .gap(px(8.))
                .child(Icon::new(IconName::CircleAlert).size(px(14.)).text_color(t.warning))
                .child(
                    div()
                        .text_size(px(NOTE_SIZE))
                        .text_color(t.text_secondary)
                        .child("No compilers found yet. Pick a language to install it."),
                ),
            Some(detection) => h_flex()
                .gap(px(8.))
                .child(Icon::new(IconName::CircleCheck).size(px(14.)).text_color(t.status_done))
                .child(
                    div()
                        .text_size(px(NOTE_SIZE))
                        .text_color(t.text_secondary)
                        .child(detection.summary.join(" · ")),
                ),
        };
        v_flex()
            .w_full()
            .gap(px(9.))
            .child(chips)
            .child(summary)
            .when_some(self.lang_error.clone(), |column, error| column.child(note_line(error, true, t)))
            .into_any_element()
    }

    fn render_themes(&self, window: &Window, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let selected = ThemeChoice::from_setting(self.settings.theme.as_deref());
        let system = ThemeChoice::System.resolve(window.appearance());
        let mut row = h_flex().gap(px(THEME_GAP)).items_start();
        for (ix, choice) in ThemeChoice::ALL.into_iter().enumerate() {
            let preview_tokens = match choice {
                ThemeChoice::Dusk => Tokens::dusk(),
                ThemeChoice::Ivory => Tokens::ivory(),
                ThemeChoice::System => match system {
                    crate::theme::ThemeId::Dusk => Tokens::dusk(),
                    crate::theme::ThemeId::Ivory => Tokens::ivory(),
                },
            };
            let active = choice == selected;
            let radio = if active {
                let fill = motion::duration(CHECK_IN, cx).max(Duration::from_millis(1));
                div()
                    .flex_none()
                    .size(px(RADIO))
                    .rounded_full()
                    .bg(t.accent)
                    .border(px(1.5))
                    .border_color(t.accent)
                    .with_animation(
                        ElementId::NamedInteger("first-run-theme-radio".into(), ix as u64),
                        Animation::new(fill),
                        |radio, t| radio.opacity(0.4 + 0.6 * t),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_none()
                    .size(px(RADIO))
                    .rounded_full()
                    .border(px(1.5))
                    .border_color(t.line_number)
                    .into_any_element()
            };
            let item = v_flex()
                .id(("first-run-theme", ix))
                .w(px(PREVIEW_WIDTH))
                .gap(px(7.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.choose_theme(choice, window, cx)))
                .child(theme_preview(&preview_tokens, active, t))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(radio)
                        .child(
                            div()
                                .text_size(px(NOTE_SIZE))
                                .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                .text_color(t.text)
                                .child(choice.label()),
                        ),
                );
            row = row.child(item);
        }
        row.into_any_element()
    }

    /// A segmented control whose highlight slides to the selected option.
    fn segmented(
        &self,
        id: &'static str,
        labels: &'static [&'static str],
        spans: Rc<[(Pixels, Pixels)]>,
        selected: usize,
        pick: fn(&mut Self, usize, &mut Window, &mut Context<Self>),
        tooltips: Option<fn(usize) -> &'static str>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shadow = t.shadow.opacity(SEG_SHADOW_OPACITY);
        let thumb_spans = spans.clone();
        h_flex()
            .relative()
            .flex_none()
            .p(px(SEG_PAD))
            .gap(px(SEG_GAP))
            .rounded(px(SEG_RADIUS))
            .bg(t.raised_bg)
            .child(
                div()
                    .absolute()
                    .top(px(SEG_PAD))
                    .bottom(px(SEG_PAD))
                    .rounded(px(SEG_THUMB_RADIUS))
                    .bg(t.panel_bg)
                    .shadow(vec![BoxShadow {
                        color: shadow,
                        offset: point(px(0.), px(1.)),
                        blur_radius: px(3.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .with_spring(
                        ElementId::Name(format!("{id}-thumb").into()),
                        SpringAnimation::new(motion::spring_move()).to(selected as f32),
                        move |thumb, position| {
                            let Some(last) = thumb_spans.len().checked_sub(1) else { return thumb };
                            let position = position.clamp(0., last as f32);
                            let low = position.floor() as usize;
                            let high = (low + 1).min(last);
                            let fraction = position - low as f32;
                            let (left0, width0) = thumb_spans[low];
                            let (left1, width1) = thumb_spans[high];
                            thumb.left(left0 + (left1 - left0) * fraction).w(width0 + (width1 - width0) * fraction)
                        },
                    ),
            )
            .children(labels.iter().enumerate().map(|(option, label)| {
                let active = option == selected;
                let width = spans.get(option).map_or(px(0.), |span| span.1);
                let hover_text = t.text_secondary;
                div()
                    .id(ElementId::NamedInteger(id.into(), option as u64))
                    .relative()
                    .w(width)
                    .py(px(SEG_PAD_Y))
                    .flex()
                    .justify_center()
                    .text_size(px(NOTE_SIZE))
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { t.text } else { t.text_muted })
                    .cursor_pointer()
                    .when(!active, |segment| segment.hover(move |style| style.text_color(hover_text)))
                    .when_some(tooltips, |segment, tooltips| {
                        let tip = tooltips(option);
                        segment.tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    })
                    // Picking the shown option confirms it too.
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| pick(this, option, window, cx)))
                    .child(*label)
            }))
    }

    fn render_actions(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let row = h_flex().w_full().gap(px(10.)).items_center();
        let import = self.vscode.as_ref().map(|_| {
            let accent = t.accent;
            div()
                .id("first-run-import-vscode")
                .flex_none()
                .text_size(px(SKIP_SIZE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(accent)
                .cursor_pointer()
                .hover(|style| style.opacity(0.75))
                .tooltip(|window, cx| {
                    Tooltip::new("Theme, smooth scrolling, the caret and VS Code's (or Vim's) keys").build(window, cx)
                })
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.import_vscode(window, cx)))
                .child("Import VS Code settings")
        });
        let row = match self.flow.start() {
            Start::Choose => row
                .child(
                    primary_button("first-run-open", IconName::FolderOpen, "Open a folder", t)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_folder(window, cx))),
                )
                .child(
                    outline_action("first-run-clone", IconName::GitFork, "Clone a repository", t)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.begin_clone(window, cx))),
                )
                .child(
                    outline_action("first-run-remote", IconName::Server, "Connect to a host", t)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.connect_host(cx))),
                )
                .child(div().flex_1())
                .children(import),
            Start::Clone | Start::Cloning => {
                let cloning = self.flow.start() == Start::Cloning;
                row.child(field(&self.url_field, IconName::GitFork, t))
                    .child(if cloning {
                        primary_shell("first-run-clone-go", t)
                            .child(Spinner::new().xsmall().color(t.on_primary))
                            .child("Cloning…")
                    } else {
                        primary_button("first-run-clone-go", IconName::ArrowDownToLine, "Clone", t)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit_clone(window, cx)))
                    })
                    .when(!cloning, |row| {
                        row.child(
                            outline_shell("first-run-clone-cancel", t)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel_start(window, cx)))
                                .child("Cancel"),
                        )
                    })
            }
        };

        let mut column = v_flex().w_full().gap(px(8.)).child(row);
        if let Some(error) = &self.start_error {
            column = column.child(note_line(error.clone(), true, t));
        }
        if let Some((note, error)) = &self.import_note {
            column = column.child(h_flex().w_full().child(div().flex_1()).child(note_line(note.clone(), *error, t)));
        }
        column.into_any_element()
    }
}

impl Render for FirstRun {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.restore_pending && self.visibility != Visibility::Open {
            self.restore_pending = false;
            if let Some(previous) = self.restore_focus.take() {
                let own = self.focus_handle.clone();
                window.defer(cx, move |window, cx| {
                    if own.contains_focused(window, cx) {
                        previous.focus(window, cx);
                    }
                });
            }
        }
        if self.visibility == Visibility::Hidden {
            return div().into_any_element();
        }

        let t = tokens(cx);
        let open = self.visibility == Visibility::Open;
        let viewport = window.viewport_size();
        let width = px(CARD_WIDTH).min(viewport.width - px(CARD_MARGIN * 2.)).max(px(0.));
        let height = px(CARD_HEIGHT).min(viewport.height - px(CARD_MARGIN * 2.)).max(px(0.));
        let pace_spans = self.pace_spans.get_or_insert_with(|| measure_segments(&PACE_LABELS, window, &t)).clone();
        let key_spans = self.key_spans.get_or_insert_with(|| measure_segments(&KEY_LABELS, window, &t)).clone();

        let agents = self.render_agents(&t, cx);
        let agents = self.step(
            Step::Agents,
            "Agents",
            Some("Flock is dove's agent. Sign it in to a provider or add an API key.".into()),
            agents,
            &t,
            cx,
        );
        let languages = self.step(Step::Languages, "Languages", None, self.render_langs(&t, cx), &t, cx);
        let themes = self.step(Step::Theme, "Theme", None, self.render_themes(window, &t, cx), &t, cx);
        let pace_ix = PACES.iter().position(|pace| *pace == self.settings.pace).unwrap_or(1);
        let pace = self.segmented("first-run-pace", &PACE_LABELS, pace_spans, pace_ix, Self::choose_pace, None, &t, cx);
        let pace = self.step(
            Step::Pace,
            "Pace",
            Some("Calm slows motion down; Fast makes it near instant.".into()),
            // In a row, so the track hugs its segments.
            h_flex().child(pace),
            &t,
            cx,
        );
        let keys_ix = Keymap::ALL.iter().position(|keymap| *keymap == self.settings.keymap).unwrap_or(0);
        let keys = self.segmented(
            "first-run-keys",
            &KEY_LABELS,
            key_spans,
            keys_ix,
            Self::choose_keys,
            Some(|ix| Keymap::ALL[ix].summary()),
            &t,
            cx,
        );
        let keys = self.step(Step::Keys, "Keys", Some("Start from shortcuts you know.".into()), h_flex().child(keys), &t, cx);
        let permissions = self.render_permissions(&t, cx).map(|rows| {
            self.step(
                Step::Permissions,
                "Permissions",
                Some("macOS asks before dove may use these. Change them later in Settings › Permissions.".into()),
                rows,
                &t,
                cx,
            )
        });

        // The steps scroll when they don't fit (an open sign-in strip, a
        // short window); the header and the ways in stay put.
        let steps = v_flex()
            .id(ElementId::NamedInteger("first-run-body".into(), self.generation))
            .w_full()
            .gap(px(SECTION_GAP))
            .child(self.enter(agents, 0, cx))
            .child(self.enter(languages, 1, cx))
            .child(self.enter(themes, 2, cx))
            .child(self.enter(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(30.))
                    .child(div().flex_1().min_w_0().child(pace))
                    .child(div().flex_1().min_w_0().child(keys)),
                3,
                cx,
            ))
            .when_some(permissions, |steps, permissions| steps.child(self.enter(permissions, 4, cx)))
            .overflow_y_scrollbar();
        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(div().absolute().inset_0().child(steps));

        let card = v_flex()
            .id("first-run-card")
            .relative()
            .w(width)
            .h(height)
            .gap(px(SECTION_GAP))
            .px(px(CARD_PAD_X))
            .py(px(CARD_PAD_Y))
            .rounded(px(CARD_RADIUS))
            .backdrop_blur(t.sheet_blur)
            .bg(t.sheet_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.sheet_shadows())
            .overflow_hidden()
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .line_height(relative(1.21))
            .when(open, |card| card.occlude())
            .child(self.render_header(&t, cx))
            .child(body)
            .child(self.enter(self.render_actions(&t, cx), 5, cx));

        let (rise, rise_from, spring) = if open {
            (px(0.), px(RISE_FROM), motion::spring_pop())
        } else {
            (px(RISE_FROM / 2.), px(0.), motion::spring_move())
        };
        let card = card.with_spring(
            ("first-run-rise", self.generation),
            SpringAnimation::new(spring).to(rise).from(rise_from),
            |card, top| card.top(top),
        );

        let fade = motion::duration(if open { FADE_IN } else { FADE_OUT }, cx).max(Duration::from_millis(1));
        div()
            .id("first-run-overlay")
            .absolute()
            .inset_0()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                // The window behind the card: the workspace blurred away
                // under the window's own glass, as on a fresh start.
                div()
                    .id("first-run-backdrop")
                    .absolute()
                    .inset_0()
                    .backdrop_blur(t.scrim_blur)
                    .bg(t.window_bg)
                    .when(open, |backdrop| backdrop.occlude()),
            )
            .child(backdrop_blobs(viewport, &t))
            .child(div().absolute().inset_0().flex().items_center().justify_center().child(card))
            .with_animation(("first-run-fade", self.generation), Animation::new(fade), move |overlay, t| {
                let eased = 1. - (1. - t).powi(5);
                overlay.opacity(if open { eased } else { 1. - eased })
            })
            .into_any_element()
    }
}

/// The frame's blurred blobs, placed as fractions of its 1600×1000 page:
/// clay bottom left, sage top right, sand bottom right.
pub(crate) fn backdrop_blobs(viewport: Size<Pixels>, t: &Tokens) -> impl IntoElement {
    let (w, h) = (f32::from(viewport.width), f32::from(viewport.height));
    let blob = |x: f32, y: f32, bw: f32, bh: f32, color: Hsla, blur: f32| {
        div()
            .absolute()
            .left(px(w * x / 1600.))
            .top(px(h * y / 1000.))
            .w(px(w * bw / 1600.))
            .h(px(h * bh / 1000.))
            .rounded_full()
            .shadow(vec![BoxShadow {
                color,
                offset: point(px(0.), px(0.)),
                blur_radius: px(blur),
                spread_radius: px(-blur / 2.),
                inset: false,
            }])
    };
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(blob(-120., 520., 760., 620., t.accent.opacity(0.32), BLOB_BLUR))
        .child(blob(1000., -200., 760., 600., t.status_done.opacity(0.32), BLOB_BLUR))
        .child(blob(900., 700., 500., 400., t.warning.opacity(0.22), BLOB_BLUR - 20.))
}

/// A miniature window in theme `p`: the desktop, the window with a focused
/// and a plain pane, and the dock. Bordered in the accent when `active`.
fn theme_preview(p: &Tokens, active: bool, t: &Tokens) -> impl IntoElement {
    let blob = if p.dark { p.git_conflict.opacity(0.35) } else { p.status_done.opacity(0.3) };
    let pane = |left: f32, width: f32| {
        div().absolute().left(px(left)).top(px(10.)).w(px(width)).h(px(46.)).rounded(px(5.)).bg(p.panel_bg)
    };
    let line = |top: f32, width: f32, color: Hsla| {
        div().absolute().left(px(12.)).top(px(top)).w(px(width)).h(px(4.)).rounded(px(2.)).bg(color)
    };
    let headline = if p.dark { p.syntax.keyword } else { p.accent };
    div()
        .relative()
        .w(px(PREVIEW_WIDTH))
        .h(px(PREVIEW_HEIGHT))
        .rounded(px(PREVIEW_RADIUS))
        .overflow_hidden()
        .bg(linear_gradient(117., linear_color_stop(p.hover_bg, 0.), linear_color_stop(p.window_bg.opacity(1.), 1.)))
        .map(|preview| {
            if active {
                preview.border_2().border_color(t.accent)
            } else {
                preview.border_1().border_color(t.border_strong)
            }
        })
        .child(
            div()
                .absolute()
                .left(px(100.))
                .top(px(-40.))
                .w(px(150.))
                .h(px(110.))
                .rounded_full()
                .shadow(vec![BoxShadow {
                    color: blob,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(20.),
                    spread_radius: px(0.),
                    inset: false,
                }]),
        )
        .child(
            div()
                .absolute()
                .left(px(14.))
                .top(px(12.))
                .w(px(172.))
                .h(px(80.))
                .rounded(px(7.))
                .bg(p.window_bg)
                .border_1()
                .border_color(p.glass_border)
                .child(pane(5., 100.).border_1().border_color(p.accent))
                .child(pane(110., 56.))
                .child(line(19., 50., headline))
                .child(line(27., 70., p.text_secondary))
                .child(
                    div()
                        .absolute()
                        .left(px(50.))
                        .top(px(63.))
                        .w(px(72.))
                        .h(px(10.))
                        .rounded(px(5.))
                        .bg(p.glass_bg)
                        .border_1()
                        .border_color(p.glass_border),
                ),
        )
}

/// `(left, width)` of each option of a segmented control inside its track,
/// measured from the labels so the highlight can slide between them.
fn measure_segments(labels: &[&str], window: &Window, t: &Tokens) -> Rc<[(Pixels, Pixels)]> {
    let label_font = Font { weight: FontWeight::MEDIUM, ..font(t.ui_font.clone()) };
    let mut left = px(SEG_PAD);
    labels
        .iter()
        .map(|label| {
            let run = TextRun {
                len: label.len(),
                font: label_font.clone(),
                color: t.text,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text_width = window
                .text_system()
                .shape_line(SharedString::from(label.to_string()), px(NOTE_SIZE), &[run], None)
                .width();
            let width = px(f32::from(text_width).ceil() + 2. * SEG_PAD_X);
            let span = (left, width);
            left += width + px(SEG_GAP);
            span
        })
        .collect()
}

/// A short status line: green when done, red for an error.
pub(crate) fn note_line(text: SharedString, error: bool, t: &Tokens) -> Div {
    div()
        .text_size(px(12.))
        .text_color(if error { t.danger } else { t.status_done })
        .child(text)
}

pub(crate) fn primary_shell(id: &'static str, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(8.))
        .px(px(16.))
        .py(px(9.))
        .rounded(px(BUTTON_RADIUS))
        .bg(t.primary)
        .text_size(px(BUTTON_TEXT))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.on_primary)
}

/// The filled button: Open a folder, Clone, Connect.
fn primary_button(id: &'static str, icon: IconName, label: &'static str, t: &Tokens) -> Stateful<Div> {
    let hover = t.primary.opacity(0.88);
    primary_shell(id, t)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(Icon::new(icon).size(px(BUTTON_ICON)).text_color(t.on_primary))
        .child(label)
}

pub(crate) fn outline_shell(id: &'static str, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(8.))
        .px(px(16.))
        .py(px(9.))
        .rounded(px(BUTTON_RADIUS))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .text_size(px(BUTTON_TEXT))
        .text_color(t.text)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
}

/// The bordered buttons: Clone a repository, Connect to a host.
fn outline_action(id: &'static str, icon: IconName, label: &'static str, t: &Tokens) -> Stateful<Div> {
    outline_shell(id, t)
        .child(Icon::new(icon).size(px(BUTTON_ICON)).text_color(t.text_secondary))
        .child(label)
}

/// The small bordered buttons of Flock's sign-in strip.
fn outline_button(id: &'static str, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(6.))
        .px(px(11.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .text_size(px(NOTE_SIZE))
        .text_color(t.text)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
}

pub(crate) fn text_button(id: &'static str, label: &'static str, t: &Tokens) -> Stateful<Div> {
    let hover = t.text;
    div()
        .id(id)
        .flex_none()
        .text_size(px(NOTE_SIZE))
        .text_color(t.text_secondary)
        .cursor_pointer()
        .hover(move |style| style.text_color(hover))
        .child(label)
}

/// A text field in the actions row, with its icon.
fn field(state: &Entity<InputState>, icon: IconName, t: &Tokens) -> impl IntoElement {
    h_flex()
        .flex_1()
        .min_w_0()
        .h(px(FIELD_HEIGHT))
        .gap(px(8.))
        .px(px(12.))
        .rounded(px(BUTTON_RADIUS))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .child(Icon::new(icon).size(px(BUTTON_ICON)).text_color(t.text_secondary))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(state).appearance(false).px_0().py_0().text_size(px(BUTTON_TEXT))),
        )
}
