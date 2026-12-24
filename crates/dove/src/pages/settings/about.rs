//! Settings › About Dove (frame "Dove IDE · Settings · About Dove"): the
//! version and the update check, GitHub and Discord, reporting a bug or an
//! idea, the docs, and the licenses of everything dove is built from.

use std::time::SystemTime;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::kit;
use crate::{
    settings::{
        registry::{Control, Def, Page, PageDef, Setting},
        store::RowCx,
    },
    shell::updates::{self, InstallState, UpdateState},
    theme::{Tokens, tokens},
};

pub const PAGE: PageDef = PageDef { id: Page::About, title: "About Dove", subtitle: "", icon: IconName::Lightbulb, settings: SETTINGS };

pub const GITHUB: &str = "https://github.com/doveide/dove";
pub const DISCORD: &str = "https://discord.gg/doveai";
/// Dove's license (Apache-2.0), on GitHub.
pub const LICENSE: &str = "https://github.com/doveide/dove/blob/main/LICENSE";
const ISSUES_NEW: &str = "https://github.com/doveide/dove/issues/new";
const DISCUSSIONS: &str = "https://github.com/doveide/dove/discussions";
const GOOD_FIRST: &str = "https://github.com/doveide/dove/labels/good%20first%20issue";
const DOCS: &str = "https://github.com/doveide/dove/tree/main/docs";
const GITHUB_LOGO: &str = "icons/brand/github.svg";
const DISCORD_LOGO: &str = "icons/brand/discord.svg";

/// The packages dove is built from, with their versions and licenses
/// (written by build.rs from `cargo metadata`).
mod licenses {
    include!(concat!(env!("OUT_DIR"), "/licenses.rs"));
}

pub const SETTINGS: &[Setting] = &[
    Setting::new("about.version", Page::About, "", "Version", Def::Null, Control::Block(hero)).words("version update check release"),
    Setting::new("about.community", Page::About, "", "GitHub and Discord", Def::Null, Control::Block(community))
        .words("github discord community chat stars"),
    Setting::new("about.bug", Page::About, "Something wrong, or an idea?", "Report a bug", Def::Null, Control::Custom(report_bug))
        .desc("Opens a new GitHub issue with your Dove version and system filled in. You add logs only if you want to.")
        .words("issue crash problem feedback"),
    Setting::new(
        "about.idea",
        Page::About,
        "Something wrong, or an idea?",
        "Suggest an idea",
        Def::Null,
        Control::Custom(open_discussions),
    )
    .desc("GitHub Discussions, where features are planned in the open.")
    .words("feature request feedback discussions"),
    Setting::new(
        "about.contribute",
        Page::About,
        "Something wrong, or an idea?",
        "Contribute",
        Def::Null,
        Control::Custom(open_good_first),
    )
    .desc("Issues marked good first issue are a gentle start.")
    .words("help code pull request"),
    Setting::new("about.docs", Page::About, " ", "Docs", Def::Null, Control::Custom(open_docs)).words("documentation manual help"),
    Setting::new("about.licenses", Page::About, " ", "Licenses", Def::Null, Control::Block(licenses_row))
        .words("open source third party mit apache"),
];

/// The ↗ of Suggest an idea, Contribute and Docs.
fn open_discussions(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    external(DISCUSSIONS, cx)
}

fn open_good_first(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    external(GOOD_FIRST, cx)
}

fn open_docs(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    external(DOCS, cx)
}

fn external(url: &'static str, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    div()
        .id(ElementId::Name(format!("open-{url}").into()))
        .p(px(4.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .on_click(move |_, _, cx| cx.open_url(url))
        .child(Icon::new(IconName::ExternalLink).size(px(14.)).text_color(t.text_muted))
        .into_any_element()
}

/// "checked 2 hours ago".
fn checked_ago(checked: SystemTime) -> String {
    let secs = SystemTime::now().duration_since(checked).map_or(0, |elapsed| elapsed.as_secs() as i64);
    let now = crate::projects::status::now_secs();
    crate::projects::model::ago(now - secs, now)
}

/// The update line under the version: what the last check or install attempt found.
fn update_line(state: &UpdateState, install: &InstallState, t: &Tokens) -> (Option<(IconName, Hsla)>, String) {
    if let InstallState::Failed { error, .. } = install {
        return (Some((IconName::TriangleAlert, t.yellow)), error.clone());
    }
    match state {
        UpdateState::Unknown => (None, "Not checked yet".to_string()),
        UpdateState::Checking => (Some((IconName::RefreshCw, t.text_muted)), "Checking for updates\u{2026}".to_string()),
        UpdateState::UpToDate { checked } => {
            (Some((IconName::CircleCheck, t.green)), format!("Up to date \u{b7} checked {}", checked_ago(*checked)))
        }
        UpdateState::Newer { version, .. } => (Some((IconName::CircleArrowUp, t.blue)), format!("Dove {version} is out")),
        UpdateState::Failed(why) => (Some((IconName::TriangleAlert, t.yellow)), why.clone()),
    }
}

fn hero(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let state = updates::state(cx);
    let install = updates::install_state(cx);
    let can_install = updates::can_install_in_app(cx);
    let (icon, line) = update_line(&state, &install, &t);
    let checking = matches!(state, UpdateState::Checking);
    let newer_version = match &state {
        UpdateState::Newer { version, .. } => Some(version.clone()),
        _ => None,
    };
    let newer = newer_version.is_some();
    let update_action: Option<AnyElement> = match &install {
        InstallState::Downloading { downloaded, total, .. } => {
            let progress = updates::install::format_bytes_progress(*downloaded, *total);
            Some(
                kit::outline_button("about-downloading", format!("Downloading ({progress})"), &t, |window, cx| {
                    updates::open_available_update(window, cx);
                })
                .into_any_element(),
            )
        }
        InstallState::Ready(staged) => Some(
            kit::primary_button("about-restart-update", staged.kind.restart_label(), &t, |_, cx| {
                updates::apply_staged(cx);
            })
            .into_any_element(),
        ),
        InstallState::Applying { .. } => Some(
            kit::outline_button("about-applying", "Installing\u{2026}", &t, |window, cx| {
                updates::open_available_update(window, cx);
            })
            .into_any_element(),
        ),
        InstallState::Idle | InstallState::Failed { .. } => newer_version.map(|version| {
            if can_install {
                let label =
                    if matches!(install, InstallState::Failed { .. }) { "Retry update".to_owned() } else { format!("Update to {version}") };
                kit::primary_button("about-update-now", label, &t, |window, cx| {
                    updates::open_available_update(window, cx);
                    updates::start_update(cx);
                })
                .into_any_element()
            } else {
                kit::outline_button("about-view-update", format!("View {version}"), &t, |window, cx| {
                    updates::open_available_update(window, cx);
                })
                .into_any_element()
            }
        }),
    };
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .w_full()
        .py(px(4.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(56.))
                .rounded(px(14.))
                .border_1()
                .border_color(t.border_subtle)
                .bg(t.raised_bg)
                .child(
                    div().flex().items_center().justify_center().size(px(34.)).rounded(px(6.)).bg(t.mark_bg).child(crate::kit::dove_mark(
                        22.7,
                        crate::kit::Ground::Light,
                        &t,
                    )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(17.))
                                .line_height(px(21.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(format!("Dove {}", updates::VERSION)),
                        )
                        .when_some(updates::build_meta(), |this, meta| {
                            this.child(
                                div()
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.5))
                                    .line_height(px(15.))
                                    .text_color(t.text_muted)
                                    .child(meta),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(15.))
                        .text_color(t.text_secondary)
                        .child("Free and open source \u{b7} Apache-2.0 license"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .when_some(icon, |this, (icon, color)| this.child(Icon::new(icon).size(px(12.)).text_color(color)))
                        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(line))
                        .when(newer, |this| {
                            this.child(kit::link("see-release", "See what's new", 12., &t, |window, cx| {
                                updates::open_available_update(window, cx);
                            }))
                        }),
                ),
        )
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .children(update_action)
                .child(kit::outline_button("about-whats-new", "What's new", &t, |window, cx| updates::open_whats_new(window, cx)))
                .child(kit::outline_button("check-now", if checking { "Checking\u{2026}" } else { "Check now" }, &t, |_, cx| {
                    updates::check_now(cx)
                })),
        )
        .into_any_element()
}

fn community_card(
    id: &'static str,
    logo: &'static str,
    logo_color: Hsla,
    title: &'static str,
    body: &'static str,
    link: &'static str,
    url: &'static str,
    t: &Tokens,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(8.))
        .pt(px(14.))
        .px(px(14.))
        .pb(px(12.))
        .rounded(px(10.))
        .border_1()
        .border_color(t.border_subtle)
        .bg(t.surface_step(0.027))
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .on_click(move |_, _, cx| cx.open_url(url))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(Icon::default().path(logo).size(px(14.)).text_color(logo_color))
                .child(div().text_size(px(13.5)).line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                .child(div().flex_1())
                .child(Icon::new(IconName::ExternalLink).size(px(14.)).text_color(t.text_muted)),
        )
        .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_muted).child(body))
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.blue).child(link))
        .into_any_element()
}

fn community(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    div()
        .flex()
        .gap(px(12.))
        .w_full()
        .child(community_card(
            "about-github",
            GITHUB_LOGO,
            t.text,
            "GitHub",
            "The code, releases, and every issue. Stars help other people find Dove.",
            "github.com/doveide/dove",
            GITHUB,
            &t,
        ))
        .child(community_card(
            "about-discord",
            DISCORD_LOGO,
            t.indigo,
            "Discord",
            "Ask questions, share what you built, and talk to the people making Dove.",
            "Join the server",
            DISCORD,
            &t,
        ))
        .into_any_element()
}

fn report_bug(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    div()
        .id("report-bug")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .pl(px(9.))
        .pr(px(8.))
        .py(px(3.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .on_click(|_, _, cx| cx.open_url(&issue_url("", &bug_body())))
        .child(Icon::default().path(GITHUB_LOGO).size(px(14.)).text_color(t.text))
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child("Open on GitHub"))
        .into_any_element()
}

/// The licenses row, and the list under it once opened.
fn licenses_row(_: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let open = window.use_keyed_state("about-licenses-open", cx, |_, _| false);
    let shown = *open.read(cx);
    let count = licenses::PACKAGES.len();
    let summary = if count == 0 {
        "Dove is Apache-2.0. The list of the packages it uses wasn't built into this copy.".to_string()
    } else {
        format!("Dove is Apache-2.0. It uses {count} other open source packages.")
    };
    let toggle = open.clone();
    div()
        .flex()
        .flex_col()
        .w_full()
        .child(
            div()
                .id("about-licenses")
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    toggle.update(cx, |open, cx| {
                        *open = !*open;
                        cx.notify();
                    })
                })
                .child(kit::plain_row(
                    "Licenses",
                    Some(summary.into()),
                    Some(
                        Icon::new(if shown { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(px(14.))
                            .text_color(t.text_muted)
                            .into_any_element(),
                    ),
                    &t,
                )),
        )
        .when(shown && count > 0, |this| {
            this.child(
                div().id("about-license-list").flex().flex_col().max_h(px(320.)).overflow_y_scroll().px(px(14.)).pb(px(10.)).children(
                    licenses::PACKAGES.iter().map(|(name, version, license)| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .h(px(22.))
                            .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text).child(*name))
                            .child(div().text_size(px(11.5)).text_color(t.text_faint).child(*version))
                            .child(div().flex_1())
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(*license))
                    }),
                ),
            )
        })
        .into_any_element()
}

/// What a bug report starts with: dove's version and the system it runs on.
pub fn bug_body() -> String {
    format!("**What happened**\n\n\n**What you expected**\n\n\n**Steps**\n1. \n\n---\n{}", system())
}

/// Dove's version and the system it runs on, as reports end.
pub fn system() -> String {
    format!("Dove {}\n{} {} ({})\n", crate::crash::VERSION, std::env::consts::OS, os_version(), std::env::consts::ARCH)
}

/// The operating system's version, when the system says it.
fn os_version() -> String {
    sysinfo::System::long_os_version().or_else(sysinfo::System::os_version).unwrap_or_default()
}

/// A new GitHub issue with `title` and `body` filled in. A body too long
/// for a link is cut on a character so the whole link, encoded, stays
/// under what GitHub opens (about 8,000 characters).
pub fn issue_url(title: &str, body: &str) -> String {
    const MAX_URL: usize = 7000;
    let title = if title.is_empty() { String::new() } else { format!("&title={}", encode(title)) };
    let mut encoded = encode(body);
    let fixed = ISSUES_NEW.len() + "?body=".len() + title.len();
    if fixed + encoded.len() > MAX_URL {
        let note = encode("\n\u{2026} (cut: attach the whole log if you can)\n");
        let budget = MAX_URL.saturating_sub(fixed + note.len());
        encoded.clear();
        for ch in body.chars() {
            let one = encode(ch.encode_utf8(&mut [0; 4]));
            if encoded.len() + one.len() > budget {
                break;
            }
            encoded.push_str(&one);
        }
        encoded.push_str(&note);
    }
    format!("{ISSUES_NEW}?body={encoded}{title}")
}

/// Percent-encode `text` for a URL's query.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn issue_links_carry_their_text_encoded() {
        let url = issue_url("Dove closed: a & b", "line 1\nline 2 ü");
        assert!(url.starts_with("https://github.com/doveide/dove/issues/new?body=line%201%0Aline%202%20%C3%BC"));
        assert!(url.ends_with("&title=Dove%20closed%3A%20a%20%26%20b"));
    }

    #[test]
    fn long_bodies_are_cut_on_a_character() {
        let body = "é".repeat(5000);
        let url = issue_url("Crash: a long one", &body);
        assert!(url.len() <= 7000, "{}", url.len());
        assert!(url.contains("%E2%80%A6") && url.ends_with("&title=Crash%3A%20a%20long%20one"));
    }

    #[test]
    fn a_bug_report_names_the_version_and_system() {
        let body = bug_body();
        assert!(body.contains(crate::crash::VERSION));
        assert!(body.contains(std::env::consts::OS));
    }

    /// A build with cargo's packages at hand (every test run) carries the
    /// list; build.rs fails a release build that doesn't.
    #[test]
    fn the_licenses_list_is_built_in() {
        assert!(licenses::PACKAGES.len() > 100, "{} packages", licenses::PACKAGES.len());
        assert!(licenses::PACKAGES.iter().any(|(name, _, license)| *name == "serde" && license.contains("Apache-2.0")));
        assert!(licenses::PACKAGES.iter().all(|(name, version, _)| !name.is_empty() && !version.is_empty() && *name != "dove"));
    }
}
