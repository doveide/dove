//! A server that can't (cell 199763): the agent's notices about its MCP
//! servers drawn as cards that name the server and take you to the fix.
//! "GitHub needs sign-in" (Sign in, Open Settings › MCP); "Linear isn't
//! answering" with why (Retry, Go on without it: the card steps aside to
//! its plain line, as it does once a Retry has it answering again); a
//! project's server waiting for your OK to run its command (Allow it, Open
//! Settings › MCP).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use dove_agent::McpStatus;
use dove_agent::mcp::server_title;
use dove_agents::Item;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use super::settings_link;
use crate::kit::Btn;
use crate::panes::agents_panel::task_view::TaskView;
use crate::theme::{Tokens, with_alpha};

/// How often a Retry looks whether its server answers again, and how many
/// times before it gives up (the Retry comes back).
const RETRY_POLL: Duration = Duration::from_millis(250);
const RETRY_POLLS: u32 = 80;

/// What a notice says went wrong with a server, by its server's id.
#[derive(Debug, PartialEq)]
enum Trouble<'a> {
    SignIn(&'a str),
    Failed {
        server: &'a str,
        error: &'a str,
    },
    /// A project's local server you haven't allowed to run yet.
    Approve(&'a str),
}

/// The notices of the agent loop's MCP changes, read back.
fn trouble(text: &str) -> Option<Trouble<'_>> {
    if let Some(server) = text.strip_suffix(" needs sign-in — Settings → MCP") {
        return Some(Trouble::SignIn(server));
    }
    // Failing from the start, or dropped mid-session.
    let rest = text.strip_prefix("MCP server `");
    if let Some((server, error)) = rest.and_then(|rest| rest.split_once("` failed: ").or_else(|| rest.split_once("` stopped answering: ")))
    {
        return Some(Trouble::Failed { server, error });
    }
    let (server, _) = text.strip_prefix("This project's MCP server `")?.split_once("` runs a command on your machine")?;
    Some(Trouble::Approve(server))
}

/// An error as a sentence: its first letter a capital, a full stop after.
fn sentence(error: &str) -> String {
    let error = error.trim();
    let mut chars = error.chars();
    let Some(first) = chars.next() else { return String::new() };
    let mut out: String = first.to_uppercase().chain(chars).collect();
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// What you did about notices, by session and item.
#[derive(Default)]
struct Answered {
    set_aside: HashSet<(EntityId, usize)>,
    retried: HashSet<(EntityId, usize)>,
    allowed: HashSet<(EntityId, usize)>,
    /// The command line a project's server waits to run, as last read
    /// (`None`: it waits for nothing now), and the notices reading it.
    lines: HashMap<(EntityId, usize), Option<String>>,
    looking: HashSet<(EntityId, usize)>,
    /// Notices whose server's command changed before you allowed it.
    changed: HashSet<(EntityId, usize)>,
}

impl Global for Answered {}

fn answered(cx: &App, key: (EntityId, usize), pick: fn(&Answered) -> &HashSet<(EntityId, usize)>) -> bool {
    cx.try_global::<Answered>().is_some_and(|answered| pick(answered).contains(&key))
}

/// The card of notice `item` (row `row` of the chat shown), when it is about
/// an MCP server; `None` draws it as a plain notice.
pub(in crate::panes::agents_panel) fn notice(
    view: &TaskView,
    row: usize,
    item: usize,
    t: &Tokens,
    cx: &mut Context<TaskView>,
) -> Option<AnyElement> {
    let session = view.shown().clone();
    let text = match session.read(cx).items().get(item) {
        Some(Item::Notice { text, .. }) => text.clone(),
        _ => return None,
    };
    let key = (session.entity_id(), item);
    let id = |what: &str| SharedString::from(format!("chat-mcp-{what}-{item}"));
    match trouble(&text)? {
        Trouble::SignIn(server) => {
            let title = server_title(server);
            let server = server.to_string();
            let sign_in = Btn::new(id("sign-in"), "Sign in").on_click(move |_, window, cx| {
                window.dispatch_action(Box::new(crate::actions::OpenMcpSettings), cx);
                crate::ai::mcp::sign_in(server.clone(), window, cx);
            });
            let actions = h_flex().w_full().gap(px(6.)).child(sign_in).child(div().flex_1()).child(settings_link(id("settings"), t));
            Some(card(t.yellow, IconName::Key, format!("{title} needs sign-in"), "Its tools wait until you sign in.".into(), actions, t))
        }
        Trouble::Failed { server, error } => {
            if answered(cx, key, |answered| &answered.set_aside) {
                return None;
            }
            let title = server_title(server);
            let retried = answered(cx, key, |answered| &answered.retried);
            let server = server.to_string();
            let retry = Btn::new(id("retry"), if retried { "Retrying…" } else { "Retry" }).disabled(retried).on_click(cx.listener(
                move |_, _, _, cx| {
                    cx.default_global::<Answered>().retried.insert(key);
                    let server = server.clone();
                    cx.spawn(async move |this, cx| {
                        let retried = server.clone();
                        cx.background_executor()
                            .spawn(async move {
                                if let Err(error) = dove_agents::native::mcp_retry(&retried) {
                                    log::warn!("retrying the MCP server {retried}: {error:#}");
                                }
                            })
                            .await;
                        // It answers once connected; failing again (or gone)
                        // gives the Retry back.
                        let mut answers = false;
                        for _ in 0..RETRY_POLLS {
                            cx.background_executor().timer(RETRY_POLL).await;
                            match dove_agents::native::mcp_status(&server) {
                                Ok(Some(McpStatus::Connected)) => answers = true,
                                Ok(Some(McpStatus::Connecting | McpStatus::Disconnected(_))) => continue,
                                _ => {}
                            }
                            break;
                        }
                        let _ = this.update(cx, |this, cx| {
                            let answered = cx.default_global::<Answered>();
                            answered.retried.remove(&key);
                            if answers {
                                answered.set_aside.insert(key);
                            }
                            if row < this.rows.len() {
                                this.list.remeasure_items(row..row + 1);
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                    cx.notify();
                },
            ));
            let set_aside = Btn::new(id("without"), "Go on without it").on_click(cx.listener(move |this, _, _, cx| {
                cx.default_global::<Answered>().set_aside.insert(key);
                if row < this.rows.len() {
                    this.list.remeasure_items(row..row + 1);
                }
                cx.notify();
            }));
            let actions = h_flex().w_full().gap(px(6.)).child(retry).child(set_aside);
            Some(card(t.red, IconName::Unplug, format!("{title} isn't answering"), sentence(error), actions, t))
        }
        Trouble::Approve(server) => {
            let cwd = session.read(cx).cwd().to_path_buf();
            let line = waiting_line(key, row, &cwd, server, cx);
            let allowed = answered(cx, key, |answered| &answered.allowed);
            let changed = answered(cx, key, |answered| &answered.changed);
            let shown = line.clone().flatten();
            let (title, text) = approve_copy(server, allowed, changed, shown.is_some());
            let (tone, icon) = if allowed { (t.green, IconName::Check) } else { (t.yellow, IconName::Plug) };
            let server = server.to_string();
            let allow = shown.clone().map(|line| {
                Btn::new(id("allow"), if allowed { "Allowed" } else { "Allow it" }).disabled(allowed).on_click(cx.listener(
                    move |_, _, _, cx| {
                        cx.default_global::<Answered>().allowed.insert(key);
                        let (cwd, server, line) = (cwd.clone(), server.clone(), line.clone());
                        cx.spawn(async move |this, cx| {
                            let allowing = server.clone();
                            let done =
                                cx.background_executor().spawn(async move { dove_agents::native::mcp_allow(&cwd, &allowing, &line) }).await;
                            let Err(error) = done else { return };
                            log::warn!("allowing the MCP server {server}: {error:#}");
                            // Its command is no longer the one shown: read it
                            // again, and allow nothing until you look.
                            let _ = this.update(cx, |this, cx| {
                                let answered = cx.default_global::<Answered>();
                                answered.allowed.remove(&key);
                                answered.lines.remove(&key);
                                answered.changed.insert(key);
                                if row < this.rows.len() {
                                    this.list.remeasure_items(row..row + 1);
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                        cx.notify();
                    },
                ))
            });
            let command = shown.map(|line| {
                div()
                    .w_full()
                    .py(px(5.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .bg(t.shade(0x4d))
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(t.text)
                    .child(SharedString::from(line))
            });
            let buttons = h_flex().w_full().gap(px(6.)).children(allow).child(div().flex_1()).child(settings_link(id("settings"), t));
            let actions = v_flex().w_full().gap(px(8.)).children(command).child(buttons);
            Some(card(tone, icon, title, text.into(), actions, t))
        }
    }
}

/// The command line `server` (configured for `cwd`) waits to run, for
/// notice `key` (row `row`): `None` while it is being read.
fn waiting_line(
    key: (EntityId, usize),
    row: usize,
    cwd: &std::path::Path,
    server: &str,
    cx: &mut Context<TaskView>,
) -> Option<Option<String>> {
    if let Some(line) = cx.try_global::<Answered>().and_then(|answered| answered.lines.get(&key)) {
        return Some(line.clone());
    }
    if !cx.default_global::<Answered>().looking.insert(key) {
        return None;
    }
    let (cwd, server) = (cwd.to_path_buf(), server.to_string());
    cx.spawn(async move |this, cx| {
        let read = server.clone();
        let line = cx.background_executor().spawn(async move { dove_agents::native::mcp_waiting(&cwd, &read) }).await;
        let line = line.unwrap_or_else(|error| {
            log::warn!("reading the MCP server {server}: {error:#}");
            None
        });
        let _ = this.update(cx, |this, cx| {
            let answered = cx.default_global::<Answered>();
            answered.looking.remove(&key);
            answered.lines.insert(key, line);
            if row < this.rows.len() {
                this.list.remeasure_items(row..row + 1);
            }
            cx.notify();
        });
    })
    .detach();
    None
}

/// Title and body for a project MCP server's approval card.
fn approve_copy(server: &str, allowed: bool, changed: bool, has_line: bool) -> (String, &'static str) {
    if allowed {
        return (format!("This project's server {server} is allowed"), "Allowed. Its tools are ready to use.");
    }
    let text = if changed {
        "Its command changed since this card showed it. Allow it to run this one instead:"
    } else if has_line {
        "This project's server runs this command on your machine. Allow it to use its tools:"
    } else {
        "This project's server runs a command on your machine. Settings › MCP shows it."
    };
    (format!("This project's server {server} waits for your OK"), text)
}

/// A notice's card in `tone`: its icon and title, what happened, what to do.
fn card(tone: Hsla, icon: IconName, title: String, text: String, actions: Div, t: &Tokens) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(6.))
        .py(px(8.))
        .px(px(10.))
        .rounded(px(8.))
        .bg(with_alpha(tone, 0x12))
        .border_1()
        .border_color(with_alpha(tone, 0x4d))
        .child(
            h_flex().w_full().gap(px(7.)).child(Icon::new(icon).size(px(15.)).text_color(tone)).child(
                div()
                    .min_w_0()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(SharedString::from(title)),
            ),
        )
        .child(
            div()
                .w_full()
                .line_clamp(3)
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(t.text_secondary)
                .child(SharedString::from(text)),
        )
        .child(actions.pt(px(2.)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn notices_about_servers_say_what_went_wrong() {
        assert_eq!(trouble("apollo needs sign-in — Settings → MCP"), Some(Trouble::SignIn("apollo")));
        assert_eq!(
            trouble("MCP server `linear` failed: connection refused after 3 tries"),
            Some(Trouble::Failed { server: "linear", error: "connection refused after 3 tries" })
        );
        assert_eq!(
            trouble("MCP server `linear` stopped answering: connection closed"),
            Some(Trouble::Failed { server: "linear", error: "connection closed" })
        );
        assert_eq!(
            trouble("This project's MCP server `notes` runs a command on your machine; allow it in Settings → MCP to use it"),
            Some(Trouble::Approve("notes"))
        );
        assert_eq!(trouble("Compacted the conversation"), None);
        assert_eq!(trouble("apollo needs sign-in"), None, "only the agent's own wording");
    }

    #[test]
    fn an_error_reads_as_a_sentence() {
        assert_eq!(sentence("connection refused after 3 tries"), "Connection refused after 3 tries.");
        assert_eq!(sentence("Timed out!"), "Timed out!");
        assert_eq!(sentence("  "), "");
    }

    #[test]
    fn an_allowed_server_card_no_longer_says_it_waits() {
        let (waiting_title, _) = approve_copy("fs", false, false, true);
        assert_eq!(waiting_title, "This project's server fs waits for your OK");
        let (allowed_title, allowed_body) = approve_copy("fs", true, false, true);
        assert_eq!(allowed_title, "This project's server fs is allowed");
        assert!(allowed_body.starts_with("Allowed"));
    }
}
