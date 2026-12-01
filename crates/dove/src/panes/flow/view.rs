//! Drawing pieces the board and the card pane share: stage dots, label
//! chips, avatars, check dots and the card itself (frame 9791).

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    gh::{CheckState, PrState},
    model::{Card, Column, Person},
    store::Board,
};
use crate::{
    agents::{AgentSession, is_running},
    chrome::agent_stack::{agent_logo, session_color},
    panes::file_icon,
    theme::Tokens,
};

/// A stage's colour: its dot, its status pill.
pub fn stage_color(column: Column, t: &Tokens) -> Hsla {
    match column {
        Column::Backlog => t.line_number,
        Column::InProgress => t.link,
        Column::Review => t.warning,
        Column::Merged => t.status_done,
    }
}

pub fn dot(size: f32, color: Hsla) -> Div {
    div().flex_none().size(px(size)).rounded_full().bg(color)
}

/// A label's colour: well-known names keep theirs, others by name.
pub fn label_color(name: &str, t: &Tokens) -> Hsla {
    let palette = [
        t.accent,
        t.warning,
        t.syntax.type_,
        t.link,
        t.syntax.function,
        t.filetype.go,
        t.git_conflict,
        t.status_done,
    ];
    match name.to_ascii_lowercase().as_str() {
        "bug" | "render" | "regression" => t.accent,
        "perf" | "performance" => t.warning,
        "core" => t.syntax.type_,
        "docs" | "documentation" => t.link,
        "build" | "ci" => t.syntax.function,
        "api" => t.filetype.go,
        "enhancement" | "feature" => t.status_done,
        other => {
            let hash = other
                .bytes()
                .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3));
            palette[(hash % palette.len() as u64) as usize]
        }
    }
}

/// A label chip: `padding 1px 7px`, radius 5, 10.5px medium on its tint.
pub fn label_chip(name: &str, t: &Tokens) -> Div {
    let color = label_color(name, t);
    div()
        .flex_none()
        .px(px(7.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(color.opacity(0.133))
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(SharedString::from(name.to_string()))
}

/// A person's round avatar with their initial: you in the accent.
pub fn avatar(person: &Person, size: f32, t: &Tokens) -> Div {
    let palette = [t.status_done, t.git_conflict, t.link, t.syntax.type_, t.warning];
    let color = if person.you {
        t.accent
    } else {
        let hash = person.name.bytes().fold(7u32, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte as u32));
        palette[(hash % palette.len() as u32) as usize]
    };
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(color)
        .text_size(px(size * 0.475))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.on_primary)
        .child(SharedString::from(person.initial().to_string()))
}

pub fn check_color(state: CheckState, t: &Tokens) -> Hsla {
    match state {
        CheckState::Fail => t.danger,
        CheckState::Pending => t.warning,
        CheckState::Pass => t.status_done,
        CheckState::Neutral | CheckState::Skipped => t.line_number,
    }
}

pub fn check_icon(state: CheckState) -> IconName {
    match state {
        CheckState::Fail => IconName::CircleX,
        CheckState::Pending => IconName::Timer,
        CheckState::Pass => IconName::CircleCheck,
        CheckState::Neutral | CheckState::Skipped => IconName::CircleMinus,
    }
}

/// The icon at a card's top left: the language its work is in.
pub fn card_icon(card: &Card, board: &Board, t: &Tokens) -> AnyElement {
    let docs = card
        .labels
        .iter()
        .any(|label| matches!(label.to_ascii_lowercase().as_str(), "docs" | "documentation"));
    let file = card
        .icon_file
        .as_deref()
        .or(docs.then_some("README.md"))
        .or(board.sample_file.as_deref());
    match file {
        Some(file) => file_icon(Path::new(file), t.text_muted, t).size(px(13.)).into_any_element(),
        None => Icon::new(IconName::CircleDot)
            .size(px(13.))
            .text_color(t.text_muted)
            .into_any_element(),
    }
}

/// What a card shows besides its item, computed by the board.
pub struct CardExtras<'a> {
    pub age: Option<String>,
    pub checks: &'a [super::gh::Check],
    pub agents: Vec<Entity<AgentSession>>,
    pub busy: Option<SharedString>,
}

/// The card: top row (icon, id, age, avatar), title, labels, and the git
/// row (branch or PR, agents, check dots).
pub fn card_body(card: &Card, board: &Board, extras: &CardExtras, t: &Tokens, cx: &App) -> Div {
    let top = h_flex()
        .w_full()
        .gap(px(6.))
        .child(card_icon(card, board, t))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.text_muted)
                .child(SharedString::from(card.id.clone())),
        )
        .child(div().flex_1())
        .when_some(extras.age.clone(), |this, age| {
            this.child(div().flex_none().text_size(px(11.)).text_color(t.text_muted).child(age))
        })
        .when_some(card.person.as_ref(), |this, person| this.child(avatar(person, 20., t)));

    let title = div()
        .w_full()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .line_height(px(18.))
        .text_color(t.text)
        .child(SharedString::from(card.title.clone()));

    let labels = (!card.labels.is_empty()).then(|| {
        h_flex()
            .gap(px(4.))
            .flex_wrap()
            .children(card.labels.iter().take(4).map(|label| label_chip(label, t)))
    });

    let git = git_row(card, extras, t, cx);

    v_flex()
        .gap(px(8.))
        .child(top)
        .child(title)
        .children(labels)
        .children(git)
}

fn git_row(card: &Card, extras: &CardExtras, t: &Tokens, cx: &App) -> Option<Div> {
    let (icon, text, mono): (IconName, String, bool) = match (&card.pr, &card.branch_name) {
        (Some(pr), _) => {
            let failing = extras.checks.iter().filter(|check| check.state == CheckState::Fail).count();
            let passing = extras.checks.iter().filter(|check| check.state == CheckState::Pass).count();
            let mut text = format!("#{}", pr.number);
            if pr.state == PrState::Open && pr.draft {
                text.push_str(" · draft");
            }
            if failing > 0 {
                text.push_str(&format!(" · {failing} ✗"));
            } else if passing > 0 {
                text.push_str(&format!(" · {passing} ✓"));
            }
            (IconName::GitPullRequest, text, false)
        }
        (None, Some(branch)) => {
            let mut text = branch.clone();
            if card.dirty > 0 && card.branch.is_none() {
                text.push_str(&format!(" · {} changed", card.dirty));
            }
            (IconName::GitBranch, text, true)
        }
        (None, None) => {
            if extras.agents.is_empty() && extras.busy.is_none() {
                return None;
            }
            (IconName::GitBranch, String::new(), true)
        }
    };
    let agents = extras.agents.iter().take(3).map(|session| {
        let session = session.read(cx);
        let ring = session_color(session, t);
        div()
            .flex_none()
            .p(px(1.))
            .rounded_full()
            .border_1()
            .border_color(if is_running(session.status()) { ring } else { t.border })
            .child(agent_logo(session.info(), px(14.), t))
    });
    Some(
        h_flex()
            .w_full()
            .gap(px(6.))
            .when(!text.is_empty(), |this| {
                this.child(Icon::new(icon).size(px(12.)).text_color(t.text_muted)).child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(mono, |this| this.font_family(t.mono_font.clone()))
                        .text_size(px(11.))
                        .text_color(t.text_secondary)
                        .child(SharedString::from(text)),
                )
            })
            .child(h_flex().flex_none().gap(px(-4.)).children(agents))
            .child(div().flex_1())
            .map(|this| match &extras.busy {
                Some(busy) => this.child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(t.accent)
                        .child(SharedString::from(format!("{busy}…"))),
                ),
                None => this.child(
                    h_flex()
                        .flex_none()
                        .gap(px(6.))
                        .children(extras.checks.iter().take(3).map(|check| dot(7., check_color(check.state, t)))),
                ),
            }),
    )
}
