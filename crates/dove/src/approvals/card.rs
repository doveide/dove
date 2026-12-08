//! The card of one request (sheet 149755, and the plan's Reviewer step in
//! 147773): who asks (outside a plan step), what it wants and since when,
//! what it names, why, what it would do and change, and its answers.

use dove_agents::{Approval, FactMark, PermissionRequest, RequestKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{At, Ui, ago, asker, choices, key, title, waited};
use crate::{
    agents::AgentSession,
    kit::{Control as _, role_icon},
    theme::{Tokens, tokens, with_alpha},
};

/// The hue a request is drawn in: yellow, red for an install, blue for a
/// push.
fn tone(kind: RequestKind, t: &Tokens) -> Hsla {
    match kind {
        RequestKind::Install => t.red,
        RequestKind::Push => t.blue,
        _ => t.yellow,
    }
}

fn kind_icon(kind: RequestKind) -> (IconName, f32) {
    match kind {
        RequestKind::Run | RequestKind::Other => (IconName::Terminal, 13.),
        RequestKind::Install => (IconName::Download, 15.),
        RequestKind::Edit => (IconName::Pencil, 13.),
        RequestKind::EditOutside => (IconName::FolderOpen, 14.),
        RequestKind::Delete => (IconName::Trash, 13.),
        RequestKind::Internet => (IconName::Globe, 15.),
        RequestKind::Push => (IconName::ArrowUp, 14.),
        RequestKind::Mcp => (IconName::Plug, 14.),
        RequestKind::Computer => (IconName::MousePointer, 14.),
    }
}

/// A short command or pattern as code, on a dark chip.
pub fn code_chip(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex_none()
        .py(px(1.))
        .px(px(6.))
        .rounded(px(4.))
        .bg(t.shade(0x4d))
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(t.text)
        .whitespace_nowrap()
        .child(text.into())
}

/// The command, address or path the request names.
fn subject(text: String, t: &Tokens) -> Div {
    div()
        .w_full()
        .py(px(5.))
        .px(px(8.))
        .rounded(px(6.))
        .bg(t.shade(0x47))
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .line_height(px(16.))
        .text_color(t.text)
        .child(text)
}

/// A dark box for what the call would change.
fn well(t: &Tokens) -> Div {
    div().w_full().flex().flex_col().rounded(px(6.)).bg(t.shade(0x40)).overflow_hidden()
}

fn fact_row(mark: FactMark, text: &str, warn: Hsla, t: &Tokens) -> Div {
    let (icon, size, color) = match mark {
        FactMark::Check => (IconName::Check, 14., t.green),
        FactMark::Clock => (IconName::Clock, 15., t.text_muted),
        FactMark::Offline => (IconName::WifiOff, 15., t.text_muted),
        FactMark::Online => (IconName::Wifi, 15., t.text_muted),
        FactMark::Lock => (IconName::Lock, 15., t.text_muted),
        FactMark::Warn => (IconName::TriangleAlert, 12., warn),
        FactMark::Download => (IconName::Download, 15., t.text_muted),
        FactMark::Undo => (IconName::RotateCcw, 13., t.text_muted),
        FactMark::Eye => (IconName::Eye, 15., t.text_muted),
    };
    h_flex()
        .w_full()
        .gap(px(6.))
        .child(div().flex_none().w(px(15.)).flex().justify_center().child(Icon::new(icon).size(px(size)).text_color(color)))
        .child(div().min_w_0().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_secondary).child(text.to_owned()))
}

/// What the call would change: an edit's lines, a delete's files, a push.
fn changes(request: &PermissionRequest, t: &Tokens) -> Option<Div> {
    if !request.diff.is_empty() {
        return Some(well(t).children(request.diff.iter().map(|line| {
            let added = line.starts_with('+');
            div()
                .w_full()
                .py(px(3.))
                .px(px(8.))
                .bg(if added { with_alpha(t.green, 0x1f) } else { with_alpha(t.red, 0x1f) })
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .line_height(px(15.))
                .text_color(if added { t.added_ink } else { t.red })
                .whitespace_nowrap()
                .overflow_hidden()
                .child(line.clone())
        })));
    }
    if !request.files.is_empty() {
        // Files of one folder under its name, as the sheet lists them.
        let folder = common_folder(&request.files);
        let mut box_ = well(t).gap(px(4.)).py(px(7.)).px(px(8.));
        if let Some(folder) = &folder {
            box_ = box_.child(div().text_size(px(11.)).line_height(px(13.)).text_color(t.text_muted).child(format!("{folder}/")));
        }
        return Some(box_.children(request.files.iter().map(|file| {
            let shown = folder.as_deref().and_then(|folder| file.strip_prefix(folder)).map(|rest| rest.trim_start_matches('/')).unwrap_or(file);
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(Icon::new(IconName::FileText).size(px(13.)).text_color(t.text_muted))
                .child(div().min_w_0().truncate().font_family(t.mono_font.clone()).text_size(px(11.5)).line_height(px(15.)).text_color(t.text_secondary).child(shown.to_owned()))
        })));
    }
    let push = request.push.as_ref()?;
    Some(
        well(t)
            .gap(px(5.))
            .py(px(7.))
            .px(px(8.))
            .when(!push.target.is_empty(), |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_secondary))
                        .child(div().min_w_0().truncate().font_family(t.mono_font.clone()).text_size(px(11.5)).line_height(px(15.)).text_color(t.text).child(push.target.clone())),
                )
            })
            .children(push.stats.clone().map(|stats| div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(stats)))
            .children(push.pull_request.clone().map(|title| {
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(Icon::new(IconName::GitPullRequest).size(px(12.)).text_color(t.green))
                    .child(div().min_w_0().truncate().text_size(px(11.5)).line_height(px(14.)).text_color(t.text).child(title))
            })),
    )
}

/// The folder every file is in, when they share one.
fn common_folder(files: &[String]) -> Option<String> {
    let first = files.first()?;
    let folder = first.rsplit_once('/')?.0;
    files.iter().all(|file| file.rsplit_once('/').is_some_and(|(dir, _)| dir == folder)).then(|| folder.to_owned())
}

/// The key that answers like a button, on the button (174566: shown once
/// you use the keyboard): a mono chip, darker on the light answer.
fn key_chip(keys: SharedString, on_primary: Option<Hsla>, t: &Tokens) -> Div {
    let (bg, ink) = match on_primary {
        Some(ink) => (t.shade(0x1f), ink.opacity(0.8)),
        None => (t.veil(0x14), t.text_muted),
    };
    div()
        .flex_none()
        .h(px(13.))
        .px(px(4.))
        .rounded(px(3.))
        .bg(bg)
        .flex()
        .items_center()
        .font_family(t.mono_font.clone())
        .text_size(px(10.))
        .line_height(px(13.))
        .text_color(ink)
        .whitespace_nowrap()
        .child(keys)
}

/// `button` with its key after its words, padded as 174566 draws it.
fn keyed(button: Stateful<Div>, keys: Option<SharedString>, on_primary: Option<Hsla>, t: &Tokens) -> Stateful<Div> {
    match keys {
        Some(keys) => button.gap(px(6.)).pl(px(10.)).pr(px(8.)).aria_keyshortcuts(keys.clone()).child(key_chip(keys, on_primary, t)),
        None => button,
    }
}

/// An answer drawn as the design's outline button.
pub(super) fn outline(id: SharedString, label: impl Into<SharedString>, lit: bool, t: &Tokens) -> Stateful<Div> {
    let label = label.into();
    let hover = t.veil(0x0d);
    div()
        .id(id)
        .control(accesskit::Role::Button, label.clone(), t)
        .flex()
        .flex_none()
        .items_center()
        .py(px(3.))
        .px(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.veil(0x24))
        .when(lit, |this| this.bg(t.veil(0x14)))
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(t.text)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .child(label)
}

/// The answer that goes ahead: light, or blue for a push.
pub(super) fn primary(id: SharedString, label: impl Into<SharedString>, blue: bool, t: &Tokens) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .control(accesskit::Role::Button, label.clone(), t)
        .flex()
        .flex_none()
        .items_center()
        .py(px(3.))
        .px(px(9.))
        .rounded(px(6.))
        .bg(if blue { t.blue } else { t.primary })
        .text_size(px(12.))
        .line_height(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if blue { gpui_kit::white() } else { t.on_primary })
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|this| this.opacity(0.88))
        .child(label)
}

/// The card of `approval` from `session`'s task, drawn `at` a place, or
/// `None` when it is no call asking permission.
pub fn card(session: &Entity<AgentSession>, approval: &Approval, at: At, cx: &mut App) -> Option<AnyElement> {
    let request = approval.request.as_deref()?.clone();
    let (standalone, keyboard, board) = match at {
        At::Panel { standalone, keyboard } => (standalone, keyboard, false),
        At::Board => (false, false, true),
    };
    let t = tokens(cx);
    let hue = tone(request.kind, &t);
    // The panel shows this card's task, so Alt A answers its first request
    // (`answered_by_keys`, which can't run here: it reads the task's view,
    // which is drawing this). Once shown, the keys stay until it is
    // answered: the press that turns the window to the mouse must not
    // re-lay the card out under the pointer (the release would land beside
    // the button pressed, and the click be lost).
    let this = key(session, approval);
    let first = session.read(cx).approval().is_some_and(|first| first.id == approval.id);
    let keys = first && {
        let keyed = &mut cx.default_global::<Ui>().keyed;
        if keyboard {
            keyed.insert(this.clone());
        }
        keyed.contains(&this)
    };
    let waited = waited(session, approval, cx).map(ago).map(|ago| if standalone || ago == "just now" { ago } else { format!("waiting {ago}") });
    let (role, name) = asker(session, approval, cx);
    let task = crate::tasks::title(session.read(cx));
    let ui = cx.default_global::<Ui>();
    let why_open = ui.why.as_ref().filter(|(open, on, _)| *open == this && *on == board).map(|(_, _, input)| input.clone());
    let menu_open = ui.menu.as_ref().is_some_and(|(open, on)| *open == this && *on == board);
    // Requests' ids repeat across tasks (a model's call ids): the task's
    // session makes the buttons' ids unique on a board of them.
    let id = format!("{}-{}", session.entity_id(), approval.id);
    let (kind_icon, icon_size) = kind_icon(request.kind);
    let header = h_flex()
        .w_full()
        .gap(px(6.))
        .child(Icon::new(kind_icon).size(px(icon_size)).text_color(hue))
        .child(div().min_w_0().truncate().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title(&request)))
        .child(div().flex_1().min_w(px(6.)))
        .children(waited.map(|waited| div().flex_none().text_size(px(11.)).line_height(px(13.)).text_color(t.text_muted).child(waited)));
    let shows_subject = !matches!(request.kind, RequestKind::Delete | RequestKind::Push) && !request.subject.is_empty();
    let why = request.why.clone().map(|why| {
        div().w_full().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(format!("\u{201c}{why}\u{201d}"))
    });
    let facts = (!request.facts.is_empty()).then(|| {
        let warn = if request.kind == RequestKind::Install { t.red } else { t.yellow };
        v_flex().w_full().gap(px(4.)).children(request.facts.iter().map(|fact| fact_row(fact.mark, &fact.text, warn, &t)))
    });
    let answers = match why_open {
        Some(input) => why_answers(session, approval, &input, &name, &t),
        None => answers(session, approval, &request, Shown { menu_open, keys, board }, &t, cx),
    };
    let body = v_flex()
        .w_full()
        .gap(px(8.))
        .p(px(10.))
        .rounded(px(8.))
        .bg(with_alpha(hue, 0x0f))
        .border_1()
        .border_color(with_alpha(hue, 0x59))
        .child(header)
        .when(shows_subject, |this| this.child(subject(request.subject.clone(), &t)))
        .children(why)
        .children(facts)
        .children(changes(&request, &t))
        .child(answers)
        .relative()
        .children(menu_open.then(|| {
            // Beside the card, its bottom with the answers': on the left in
            // the panel (147773), on the right of a board card.
            let menu = always_menu(session, approval, &request, &t, cx);
            let spot = div().absolute().bottom(px(6.));
            let (spot, anchor) = if board { (spot.right(px(-8.)), Anchor::BottomLeft) } else { (spot.left(px(-8.)), Anchor::BottomRight) };
            spot.child(deferred(anchored().anchor(anchor).snap_to_window_with_margin(px(8.)).child(menu)).with_priority(2))
        }));
    // Who asks, above a card no plan step holds (a plan step and a board
    // card's agent line name it themselves).
    let who = standalone.then(|| {
        h_flex()
            .gap(px(7.))
            .px(px(2.))
            .child(role_icon(role, if role == crate::kit::Role::Worker { 13. } else { 15. }, &t))
            .child(div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
            .child(div().min_w_0().truncate().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(format!("in {task}")))
    });
    Some(v_flex().id(SharedString::from(format!("request-{id}"))).w_full().gap(px(8.)).children(who).child(body).into_any_element())
}

/// How a card's answers show: Always allow's menu open, with the keys
/// that answer them, on a board card.
#[derive(Clone, Copy)]
struct Shown {
    menu_open: bool,
    keys: bool,
    board: bool,
}

/// Deny, the middle answer (Always allow and its menu, Install without
/// scripts, See the changes) and the one that goes ahead.
fn answers(session: &Entity<AgentSession>, approval: &Approval, request: &PermissionRequest, shown: Shown, t: &Tokens, cx: &mut App) -> AnyElement {
    use crate::actions::{AllowRequest, AlwaysAllowRequest, DenyRequest};
    let shortcut = |action: &dyn Action| shown.keys.then(|| crate::palette::keys_for(action, cx)).flatten();
    let (deny_keys, always_keys, allow_keys) = (shortcut(&DenyRequest), shortcut(&AlwaysAllowRequest), shortcut(&AllowRequest));
    let id = format!("{}-{}", session.entity_id(), approval.id);
    let deny = {
        let (session, approval) = (session.clone(), approval.clone());
        keyed(outline(format!("deny-{id}").into(), "Deny", false, t), deny_keys, None, t).on_click(move |_, window, cx| {
            cx.stop_propagation();
            super::ask_why(&session, &approval, shown.board, window, cx);
        })
    };
    let middle: Option<AnyElement> = match request.kind {
        RequestKind::Install => request.safer.clone().map(|safer| {
            let (session, approval) = (session.clone(), approval.clone());
            outline(format!("safer-{id}").into(), "Install without scripts", false, t)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    super::allow_with(&session, &approval, &safer, cx);
                })
                .into_any_element()
        }),
        RequestKind::Push => {
            let session = session.clone();
            Some(
                outline(format!("changes-{id}").into(), "See the changes", false, t)
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        see_changes(&session, window, cx);
                    })
                    .into_any_element(),
            )
        },
        _ => Some(always_button(session, approval, shown, always_keys, t).into_any_element()),
    };
    let go = match request.kind {
        RequestKind::Delete if request.files.len() == 1 => "Delete it".to_owned(),
        RequestKind::Delete => "Delete them".to_owned(),
        RequestKind::Install => "Install".to_owned(),
        RequestKind::Push => match request.push.as_ref().map(|push| (!push.target.is_empty(), push.pull_request.is_some())) {
            Some((true, true)) => "Push and open PR".to_owned(),
            Some((false, true)) => "Open PR".to_owned(),
            Some((true, false)) => "Push".to_owned(),
            _ => "Publish".to_owned(),
        },
        _ => "Allow once".to_owned(),
    };
    let allow = {
        let (session, approval) = (session.clone(), approval.clone());
        let blue = request.kind == RequestKind::Push;
        let ink = if blue { gpui_kit::white() } else { t.on_primary };
        keyed(primary(format!("allow-{id}").into(), go, blue, t), allow_keys, Some(ink), t).on_click(move |_, _, cx| {
            cx.stop_propagation();
            super::allow(&session, &approval, cx);
        })
    };
    // Deny on the left, the rest on the right; on a card too narrow for one
    // line (a board column squeezed by the open task) the right ones wrap
    // under, still on the right.
    h_flex()
        .w_full()
        .flex_wrap()
        .gap(px(6.))
        .child(deny)
        .child(h_flex().ml_auto().flex_wrap().justify_end().gap(px(6.)).children(middle).child(allow))
        .into_any_element()
}

/// The field that says why, then Cancel and Say no.
fn why_answers(session: &Entity<AgentSession>, approval: &Approval, input: &Entity<gpui_kit::component::input::TextareaState>, name: &str, t: &Tokens) -> AnyElement {
    let id = format!("{}-{}", session.entity_id(), approval.id);
    let cancel = {
        let (session, approval) = (session.clone(), approval.clone());
        outline(format!("why-cancel-{id}").into(), "Cancel", false, t).on_click(move |_, _, cx| {
            cx.stop_propagation();
            super::clear(&session, &approval, cx);
        })
    };
    let say_no = {
        let (session, approval, input) = (session.clone(), approval.clone(), input.clone());
        primary(format!("why-say-{id}").into(), "Say no", false, t).on_click(move |_, _, cx| {
            cx.stop_propagation();
            let reason = input.read(cx).value().to_string();
            super::deny(&session, &approval, Some(&reason), cx);
        })
    };
    v_flex()
        .w_full()
        .gap(px(8.))
        .child(
            v_flex()
                .w_full()
                .gap(px(6.))
                .pt(px(8.))
                .border_t_1()
                .border_color(t.veil(0x12))
                .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_secondary).child(format!("Tell {name} why (optional)")))
                .child(
                    div()
                        .w_full()
                        .py(px(7.))
                        .px(px(9.))
                        .rounded(px(7.))
                        .bg(t.input_bg)
                        .border(px(1.5))
                        .border_color(t.blue)
                        // The input's own 4px padding and 10px caret margin sit
                        // outside the text: reach past both, as the board's
                        // reason field does, so the text starts 9px in.
                        .child(div().ml(px(-4.)).mr(px(-14.)).child(Textarea::new(input).appearance(false).xsmall().text_size(px(12.)).line_height(px(17.)))),
                ),
        )
        .child(h_flex().w_full().gap(px(6.)).child(div().flex_1()).child(cancel).child(say_no))
        .into_any_element()
}

/// Always allow: opens and closes its menu (drawn beside the card).
fn always_button(session: &Entity<AgentSession>, approval: &Approval, shown: Shown, keys: Option<SharedString>, t: &Tokens) -> Stateful<Div> {
    let id = format!("{}-{}", session.entity_id(), approval.id);
    let this = (key(session, approval), shown.board);
    keyed(outline(format!("always-{id}").into(), "Always allow", shown.menu_open, t), keys, None, t).on_click(move |_, _, cx| {
        cx.stop_propagation();
        let ui = cx.default_global::<Ui>();
        // The press that lands here already closed it (a press outside the
        // menu): that click closes, not reopens.
        let just_closed = ui.closed.take().is_some_and(|(closed, at)| closed == this && at.elapsed() < std::time::Duration::from_millis(500));
        ui.menu = if just_closed || ui.menu.as_ref() == Some(&this) { None } else { Some(this.clone()) };
        cx.refresh_windows();
    })
}

fn always_menu(session: &Entity<AgentSession>, approval: &Approval, request: &PermissionRequest, t: &Tokens, cx: &mut App) -> AnyElement {
    let (scope, choices) = choices(session, request, cx);
    let width = if request.kind == RequestKind::Internet { 300. } else { 320. };
    let item_hover = t.veil(0x17);
    let item = |id: SharedString, icon: IconName, icon_size: f32, label: String, detail: Option<String>| {
        let label = SharedString::from(label);
        div()
            .id(id)
            .control(accesskit::Role::MenuItem, label.clone(), t)
            .flex()
            .items_center()
            .gap(px(9.))
            .w_full()
            .h(px(26.))
            .px(px(9.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |this| this.bg(item_hover))
            .child(Icon::new(icon).size(px(icon_size)).text_color(t.text_secondary))
            .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).whitespace_nowrap().child(label))
            .children(detail.map(|detail| div().min_w_0().truncate().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(detail)))
    };
    let separator = || div().w_full().py(px(4.)).px(px(6.)).child(div().w_full().h(px(1.)).bg(t.veil(0x14)));
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut task_shown = false;
    for (ix, choice) in choices.into_iter().enumerate() {
        if matches!(choice.action, super::ChoiceAction::Task) && ix > 0 && !task_shown {
            rows.push(separator().into_any_element());
        }
        task_shown |= matches!(choice.action, super::ChoiceAction::Task);
        let size = if choice.icon == IconName::Terminal { 13. } else { 15. };
        let (session, approval, picked) = (session.clone(), approval.clone(), choice.clone());
        rows.push(
            item(format!("always-{}-{ix}", approval.id).into(), choice.icon, size, choice.label, choice.detail)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    super::always(&session, &approval, &picked, window, cx);
                })
                .into_any_element(),
        );
    }
    rows.push(separator().into_any_element());
    rows.push(
        item(format!("always-rules-{}", approval.id).into(), IconName::Settings, 19., "See all permission rules".to_owned(), None)
            .on_click(|_, window, cx| {
                cx.stop_propagation();
                cx.default_global::<Ui>().menu = None;
                crate::pages::settings::rules::open(None, window, cx);
            })
            .into_any_element(),
    );
    v_flex()
        .id("always-menu")
        .occlude()
        .w(px(width))
        .gap(px(1.))
        .p(px(5.))
        .rounded(px(10.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.veil(0x1f))
        .shadow(vec![t.drop_shadow(14., 36., 0xb0)])
        .on_mouse_down_out(|_, _, cx| {
            let ui = cx.default_global::<Ui>();
            ui.closed = ui.menu.take().map(|menu| (menu, std::time::Instant::now()));
            cx.refresh_windows();
        })
        .child(
            h_flex()
                .w_full()
                .gap(px(7.))
                .pt(px(6.))
                .pb(px(5.))
                .px(px(9.))
                .child(div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Always allow, without asking"))
                .children(scope.map(|scope| div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(scope))),
        )
        .children(rows)
        .into_any_element()
}

/// The Changes view, reviewing what `session`'s task changed.
fn see_changes(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    window.dispatch_action(Box::new(crate::actions::ShowChangesView), cx);
    let session = session.clone();
    window.defer(cx, move |window, cx| crate::pages::changes::review_task(session, None, window, cx));
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn files_of_one_folder_go_under_it() {
        let files = ["crates/dove/src/settings_v1/mod.rs".to_owned(), "crates/dove/src/settings_v1/load.rs".to_owned()];
        assert_eq!(common_folder(&files).as_deref(), Some("crates/dove/src/settings_v1"));
        assert_eq!(common_folder(&["a/x.rs".to_owned(), "b/y.rs".to_owned()]), None);
        assert_eq!(common_folder(&["x.rs".to_owned()]), None);
    }
}
