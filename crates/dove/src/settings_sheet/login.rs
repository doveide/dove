//! A login driven from the settings sheet: the [`LoginUi`] that opens the
//! browser, shows a device code, reports progress and asks for values (the
//! redirect URL, an Enterprise domain, an account URL) in a field, the
//! thread the login runs on, and what the row under the login shows.
//!
//! Shared by the Providers sheet (every catalog login), the MCP page
//! (remote servers' OAuth) and the first run's Flock sign-in. A pending
//! prompt answers `None` once the login is cancelled or the sheet closes,
//! which cancels the login.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use dove_llm::{
    LoginUi,
    auth::{DeviceCode, LoginPrompt},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputState},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Tokens;

const TEXT_SIZE: f32 = 12.5;
const FIELD_HEIGHT: f32 = 32.;
/// A device code is read off the screen and typed elsewhere: big, in mono.
const CODE_SIZE: f32 = 22.;

/// What the login thread tells the sheet.
#[derive(Debug)]
pub(crate) enum LoginEvent {
    OpenUrl(String),
    /// A device login's code and the page to enter it at.
    DeviceCode(DeviceCode),
    /// What the login is doing now.
    Progress(String),
    /// Show the field with this prompt. `paste`: the redirect URL or code
    /// of a browser login, asked while the browser runs.
    Prompt { prompt: LoginPrompt, paste: bool },
    /// The browser answered first: hide the paste field.
    Dismissed,
    Finished(Result<(), String>),
}

/// The page a device code's Open page goes to: the one with the code
/// filled in, when the provider has one.
pub(crate) fn device_page(code: &DeviceCode) -> &str {
    code.verification_uri_complete.as_deref().unwrap_or(&code.verification_uri)
}

/// The [`LoginUi`] of a sheet login: events go to the sheet over a channel;
/// `prompt_paste` and `prompt` block the login's thread until the sheet
/// answers or closes.
pub(crate) struct Bridge {
    events: smol::channel::Sender<LoginEvent>,
    paste: Mutex<Paste>,
    wake: Condvar,
}

#[derive(Default)]
struct Paste {
    answer: Option<String>,
    /// The login was cancelled: every prompt answers `None`.
    closed: bool,
    /// The browser answered first: a pending or later paste prompt answers
    /// `None` (the login's other prompts still ask).
    dismissed: bool,
}

impl Bridge {
    fn new(events: smol::channel::Sender<LoginEvent>) -> Self {
        Self { events, paste: Mutex::default(), wake: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Paste> {
        self.paste.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The user answered with `text`: the pending prompt returns it.
    pub(crate) fn answer(&self, text: String) {
        self.lock().answer = Some(text);
        self.wake.notify_all();
    }

    /// The sheet closed or the login ended: prompts return `None` from now on.
    pub(crate) fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_all();
    }

    /// Show `prompt` and wait for its answer; `paste` prompts also end when
    /// the browser answers first.
    fn ask(&self, prompt: LoginPrompt, paste: bool) -> Option<String> {
        let mut state = self.lock();
        state.answer = None;
        let ended = |state: &Paste| state.closed || (paste && state.dismissed);
        if ended(&state) {
            return None;
        }
        let _ = self.events.try_send(LoginEvent::Prompt { prompt, paste });
        loop {
            if ended(&state) {
                return None;
            }
            if let Some(answer) = state.answer.take() {
                return Some(answer);
            }
            state = self.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl LoginUi for Bridge {
    fn open_url(&self, url: &str) {
        let _ = self.events.try_send(LoginEvent::OpenUrl(url.to_owned()));
    }

    fn prompt_paste(&self, message: &str) -> Option<String> {
        self.ask(LoginPrompt { message: message.to_owned(), ..LoginPrompt::default() }, true)
    }

    fn dismiss_prompt(&self) {
        self.lock().dismissed = true;
        self.wake.notify_all();
        let _ = self.events.try_send(LoginEvent::Dismissed);
    }

    fn device_code(&self, code: &DeviceCode) {
        let _ = self.events.try_send(LoginEvent::DeviceCode(code.clone()));
    }

    fn progress(&self, message: &str) {
        let _ = self.events.try_send(LoginEvent::Progress(message.to_owned()));
    }

    fn prompt(&self, prompt: &LoginPrompt) -> Option<String> {
        self.ask(prompt.clone(), false)
    }

    fn cancelled(&self) -> bool {
        self.lock().closed
    }
}

/// Run `login` on its own thread (it blocks until the browser answers or
/// the paste is cancelled); its events, ending with
/// [`LoginEvent::Finished`], arrive on the returned channel.
pub(crate) fn spawn(
    name: &str,
    login: impl FnOnce(&dyn LoginUi) -> anyhow::Result<()> + Send + 'static,
) -> std::io::Result<(Arc<Bridge>, smol::channel::Receiver<LoginEvent>)> {
    let (events, rx) = smol::channel::unbounded();
    let bridge = Arc::new(Bridge::new(events.clone()));
    let ui = bridge.clone();
    std::thread::Builder::new().name(name.into()).spawn(move || {
        let result = login(&*ui).map_err(|err| format!("{err:#}"));
        let _ = events.try_send(LoginEvent::Finished(result));
    })?;
    Ok((bridge, rx))
}

/// What a running login shows, folded from its events.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LoginView {
    /// The browser page the login opened (Open the page again).
    pub url: Option<String>,
    pub device: Option<DeviceCode>,
    pub progress: Option<SharedString>,
    /// A question the login asks before it goes on (an Enterprise domain,
    /// an account URL): the field answers it.
    pub question: Option<LoginPrompt>,
    /// The paste a browser login accepts while it waits.
    pub paste: Option<LoginPrompt>,
    /// The device code went to the clipboard.
    pub copied: bool,
}

/// What the page does after an event.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    Nothing,
    /// Open this page in the browser.
    OpenBrowser(String),
    /// Show the field for this prompt and focus it.
    Ask(LoginPrompt),
    Finished(Result<(), String>),
}

impl LoginView {
    pub(crate) fn apply(&mut self, event: LoginEvent) -> Step {
        match event {
            LoginEvent::OpenUrl(url) => {
                self.url = Some(url.clone());
                Step::OpenBrowser(url)
            }
            // The page opens on Open page, after the code is read or copied.
            LoginEvent::DeviceCode(device) => {
                self.url = Some(device_page(&device).to_owned());
                self.device = Some(device);
                self.copied = false;
                Step::Nothing
            }
            LoginEvent::Progress(message) => {
                self.progress = Some(message.into());
                Step::Nothing
            }
            LoginEvent::Prompt { prompt, paste } => {
                if paste {
                    self.paste = Some(prompt.clone());
                } else {
                    self.question = Some(prompt.clone());
                }
                Step::Ask(prompt)
            }
            LoginEvent::Dismissed => {
                self.paste = None;
                Step::Nothing
            }
            LoginEvent::Finished(result) => Step::Finished(result),
        }
    }

    /// The field's prompt: the question, else the paste.
    pub(crate) fn field(&self) -> Option<&LoginPrompt> {
        self.question.as_ref().or(self.paste.as_ref())
    }

    /// The field was answered: hide it until the login asks again.
    pub(crate) fn answered(&mut self) {
        if self.question.take().is_none() {
            self.paste = None;
        }
    }

    /// The line over the login: the question, the device instructions,
    /// where to finish, or the latest progress.
    pub(crate) fn message(&self) -> SharedString {
        if let Some(question) = &self.question {
            return question.message.clone().into();
        }
        if let Some(device) = &self.device {
            return format!("Enter this code at {}", host(&device.verification_uri)).into();
        }
        if self.url.is_some() || self.paste.is_some() {
            return "Finish signing in in the browser that just opened.".into();
        }
        self.progress.clone().unwrap_or_else(|| "Starting the sign-in…".into())
    }
}

/// `github.com/login/device` from `https://github.com/login/device`.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.trim_end_matches('/')
}

/// The field under a prompt.
fn field_box(field: &Entity<InputState>, secret: bool, t: &Tokens) -> Div {
    h_flex()
        .flex_1()
        .min_w_0()
        .h(px(FIELD_HEIGHT))
        .gap(px(8.))
        .px(px(10.))
        .rounded(px(9.))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .when(secret, |row| row.child(Icon::new(IconName::Lock).size(px(13.)).text_color(t.text_muted)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(field).appearance(false).px_0().py_0().text_size(t.row_size)),
        )
}

/// The buttons a login panel needs from its page (they change the page).
pub(crate) struct PanelButtons {
    pub cancel: AnyElement,
    /// Continue, under a prompt.
    pub submit: AnyElement,
    /// Copy, beside a device code.
    pub copy: AnyElement,
}

/// What a running login shows under its row: a question with its field; a
/// device code with Copy and Open page; the wait for the browser with Open
/// the page again and, while the login takes one, the paste field; or the
/// login's progress.
pub(crate) fn panel(view: &LoginView, field: &Entity<InputState>, indent: f32, buttons: PanelButtons, t: &Tokens) -> Div {
    let message = div()
        .flex_1()
        .min_w_0()
        .text_size(px(TEXT_SIZE))
        .line_height(px(18.))
        .text_color(t.text_secondary)
        .child(view.message());
    let column = v_flex().flex_none().w_full().gap(px(8.)).pl(px(indent)).pr(px(12.)).pt(px(2.)).pb(px(10.));
    let PanelButtons { cancel, submit, copy } = buttons;
    let answer_row = |prompt: &LoginPrompt, cancel: AnyElement, submit: AnyElement| {
        h_flex().w_full().gap(px(8.)).child(field_box(field, prompt.secret, t)).child(cancel).child(submit)
    };
    if let Some(question) = &view.question {
        return column.child(h_flex().w_full().child(message)).child(answer_row(question, cancel, submit));
    }
    let waiting = |text: SharedString| {
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .child(Spinner::new().xsmall().color(t.text_muted))
            .child(div().truncate().text_size(px(12.)).text_color(t.text_muted).child(text))
    };
    if let Some(device) = &view.device {
        let page = device_page(device).to_owned();
        let code = div()
            .id("login-device-code")
            .flex_none()
            .px(px(14.))
            .py(px(6.))
            .rounded(px(9.))
            .bg(t.well_bg)
            .border_1()
            .border_color(t.border_strong)
            .font_family(t.mono_font.clone())
            .text_size(px(CODE_SIZE))
            .line_height(px(CODE_SIZE * 1.3))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text)
            .child(device.user_code.clone());
        let hover = t.hover_bg;
        let open = h_flex()
            .id("login-device-open")
            .flex_none()
            .gap(px(5.))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(7.))
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .text_size(px(12.))
            .text_color(t.text)
            .on_click(move |_, _, cx| crate::automation::open_url(&page, cx))
            .child(Icon::new(IconName::ExternalLink).size(px(12.)).text_color(t.text_secondary))
            .child("Open page");
        let progress = view.progress.clone().unwrap_or_else(|| "Waiting for you to enter the code".into());
        return column
            .child(h_flex().w_full().child(message))
            .child(h_flex().w_full().gap(px(8.)).child(code).child(copy).child(open))
            .child(h_flex().w_full().gap(px(8.)).child(waiting(progress)).child(cancel));
    }
    let reopen = view.url.clone().map(|url| {
        div()
            .id("login-reopen")
            .flex_none()
            .cursor_pointer()
            .hover(|style| style.opacity(0.75))
            .text_size(px(TEXT_SIZE))
            .text_color(t.link)
            .on_click(move |_, _, cx| crate::automation::open_url(&url, cx))
            .child("Open the page again")
    });
    let column = column.child(h_flex().w_full().gap(px(8.)).child(message).children(reopen));
    match &view.paste {
        Some(paste) => column
            .child(waiting(paste.message.clone().into()))
            .child(answer_row(paste, cancel, submit)),
        None => {
            let status = match (&view.url, &view.progress) {
                (_, Some(progress)) => progress.clone(),
                (Some(_), None) => "Waiting for the browser".into(),
                (None, None) => "Starting".into(),
            };
            column.child(h_flex().w_full().gap(px(8.)).child(waiting(status)).child(cancel))
        }
    }
}

/// The strip under a row a login (or key entry) is open for: `message`,
/// "Open the page again" when there is a `reopen` URL, then the `field`
/// (when it is asked for) and `cancel`.
pub(crate) fn strip(
    message: SharedString,
    field: Option<&Entity<InputState>>,
    reopen: Option<String>,
    indent: f32,
    cancel: impl IntoElement,
    t: &Tokens,
) -> Div {
    let link = t.link;
    let has_field = field.is_some();
    v_flex()
        .flex_none()
        .w_full()
        .gap(px(8.))
        .pl(px(indent))
        .pr(px(12.))
        .pt(px(2.))
        .pb(px(10.))
        .child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(TEXT_SIZE))
                        .line_height(px(18.))
                        .text_color(t.text_secondary)
                        .child(message),
                )
                .children(reopen.map(|url| {
                    div()
                        .id("login-reopen")
                        .flex_none()
                        .cursor_pointer()
                        .hover(|style| style.opacity(0.75))
                        .text_size(px(TEXT_SIZE))
                        .text_color(link)
                        .on_click(move |_, _, cx| crate::automation::open_url(&url, cx))
                        .child("Open the page again")
                })),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .children(field.map(|field| field_box(field, false, t)))
                .when(!has_field, |row| row.child(div().flex_1()))
                .child(cancel),
        )
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    fn asked(event: Result<LoginEvent, smol::channel::RecvError>) -> LoginPrompt {
        match event {
            Ok(LoginEvent::Prompt { prompt, .. }) => prompt,
            other => panic!("expected a prompt, got {other:?}"),
        }
    }

    #[test]
    fn a_pasted_answer_reaches_the_login_and_closing_cancels_it() {
        let (events, rx) = smol::channel::unbounded();
        let bridge = Arc::new(Bridge::new(events));

        let ui = bridge.clone();
        let waiting = thread::spawn(move || ui.prompt_paste("Paste the redirect URL"));
        assert_eq!(asked(rx.recv_blocking()).message, "Paste the redirect URL");
        bridge.answer("code#state".to_string());
        assert_eq!(waiting.join().unwrap(), Some("code#state".to_string()));

        let ui = bridge.clone();
        let waiting = thread::spawn(move || ui.prompt_paste("again"));
        asked(rx.recv_blocking());
        bridge.close();
        assert_eq!(waiting.join().unwrap(), None);
        // Once closed, a later prompt answers at once, and polling stops.
        assert!(bridge.cancelled());
        assert_eq!(bridge.prompt_paste("late"), None);
        assert_eq!(bridge.prompt(&LoginPrompt { message: "late".into(), ..LoginPrompt::default() }), None);
    }

    #[test]
    fn dismissing_the_paste_returns_none_but_later_questions_still_ask() {
        let (events, rx) = smol::channel::unbounded();
        let bridge = Arc::new(Bridge::new(events));
        let ui = bridge.clone();
        let waiting = thread::spawn(move || ui.prompt_paste("paste"));
        asked(rx.recv_blocking());
        bridge.dismiss_prompt();
        assert_eq!(waiting.join().unwrap(), None);
        assert!(matches!(rx.recv_blocking(), Ok(LoginEvent::Dismissed)));
        assert_eq!(bridge.prompt_paste("again"), None, "the browser answered: no paste");

        // An after-exchange question (a project, a region) still asks.
        let ui = bridge.clone();
        let waiting = thread::spawn(move || {
            ui.prompt(&LoginPrompt { message: "Region".into(), placeholder: Some("intl".into()), ..LoginPrompt::default() })
        });
        let prompt = asked(rx.recv_blocking());
        assert_eq!((prompt.message.as_str(), prompt.placeholder.as_deref()), ("Region", Some("intl")));
        bridge.answer("cn".into());
        assert_eq!(waiting.join().unwrap(), Some("cn".into()));
    }

    #[test]
    fn a_spawned_login_ends_when_the_sheet_cancels_its_paste() {
        let (bridge, rx) = spawn("test-login", |ui| {
            ui.open_url("https://example.invalid/authorize");
            match ui.prompt_paste("paste") {
                Some(_) => Ok(()),
                None => anyhow::bail!("login cancelled"),
            }
        })
        .unwrap();
        assert!(matches!(rx.recv_blocking(), Ok(LoginEvent::OpenUrl(url)) if url.contains("authorize")));
        asked(rx.recv_blocking());
        bridge.close();
        assert!(matches!(rx.recv_blocking(), Ok(LoginEvent::Finished(Err(err))) if err == "login cancelled"));
    }

    /// A device flow as the device engine drives it: the code, progress,
    /// then the token; the view shows the code and never opens a browser
    /// on its own.
    #[test]
    fn a_device_login_shows_its_code_until_it_finishes() {
        let (_bridge, rx) = spawn("test-device", |ui| {
            ui.progress("Requesting device authorization…");
            ui.device_code(&DeviceCode {
                user_code: "WDJB-MJHT".into(),
                verification_uri: "https://github.com/login/device".into(),
                ..DeviceCode::default()
            });
            ui.progress("Waiting for device authorization…");
            Ok(())
        })
        .unwrap();
        let mut view = LoginView::default();
        let mut steps = Vec::new();
        while let Ok(event) = rx.recv_blocking() {
            let step = view.apply(event);
            let done = matches!(step, Step::Finished(_));
            steps.push(step);
            if done {
                break;
            }
            if view.device.is_some() {
                assert_eq!(view.message(), "Enter this code at github.com/login/device");
            }
        }
        assert_eq!(steps, [Step::Nothing, Step::Nothing, Step::Nothing, Step::Finished(Ok(()))]);
        let device = view.device.as_ref().unwrap();
        assert_eq!((device.user_code.as_str(), device_page(device)), ("WDJB-MJHT", "https://github.com/login/device"));
        assert_eq!(view.progress.as_deref(), Some("Waiting for device authorization…"));
    }

    /// A browser login as the PKCE engine drives it: the page opens and the
    /// paste field waits beside it until the callback arrives.
    #[test]
    fn a_browser_login_waits_with_the_paste_field_until_the_callback() {
        let (callback, arrived) = std::sync::mpsc::channel::<()>();
        let (_bridge, rx) = spawn("test-pkce", move |ui| {
            ui.open_url("https://claude.ai/oauth/authorize?code=true");
            std::thread::scope(|scope| {
                let paste = scope.spawn(|| ui.prompt_paste("Or paste the redirect URL"));
                // The loopback callback arrives first.
                arrived.recv().unwrap();
                ui.dismiss_prompt();
                assert_eq!(paste.join().unwrap(), None);
            });
            Ok(())
        })
        .unwrap();
        let mut view = LoginView::default();
        assert_eq!(view.message(), "Starting the sign-in…");
        assert_eq!(view.apply(rx.recv_blocking().unwrap()), Step::OpenBrowser("https://claude.ai/oauth/authorize?code=true".into()));
        assert!(matches!(view.apply(rx.recv_blocking().unwrap()), Step::Ask(_)));
        assert_eq!(view.paste.as_ref().map(|paste| paste.message.as_str()), Some("Or paste the redirect URL"));
        assert_eq!(view.message(), "Finish signing in in the browser that just opened.");
        callback.send(()).unwrap();
        assert_eq!(view.apply(rx.recv_blocking().unwrap()), Step::Nothing);
        assert_eq!(view.paste, None, "the callback hides the paste field");
        assert_eq!(view.apply(rx.recv_blocking().unwrap()), Step::Finished(Ok(())));
    }

    /// A hook that asks first (GitHub Copilot's Enterprise domain), then
    /// runs a browser login.
    #[test]
    fn a_hook_question_then_the_browser() {
        let (bridge, rx) = spawn("test-hook", |ui| {
            let domain = ui
                .prompt(&LoginPrompt {
                    message: "GitHub Enterprise address (leave empty for github.com)".into(),
                    placeholder: Some("company.ghe.com".into()),
                    allow_empty: true,
                    ..LoginPrompt::default()
                })
                .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
            ui.open_url(&format!("https://{}/login", if domain.is_empty() { "github.com" } else { &domain }));
            Ok(())
        })
        .unwrap();
        let mut view = LoginView::default();
        let Step::Ask(prompt) = view.apply(rx.recv_blocking().unwrap()) else { panic!("asks first") };
        assert!(prompt.allow_empty);
        assert_eq!(view.message(), "GitHub Enterprise address (leave empty for github.com)");
        assert_eq!(view.field(), Some(&prompt));
        bridge.answer("acme.ghe.com".into());
        view.answered();
        assert_eq!(view.field(), None);
        assert_eq!(view.apply(rx.recv_blocking().unwrap()), Step::OpenBrowser("https://acme.ghe.com/login".into()));
        assert_eq!(view.message(), "Finish signing in in the browser that just opened.");
        assert_eq!(view.apply(rx.recv_blocking().unwrap()), Step::Finished(Ok(())));
    }
}
