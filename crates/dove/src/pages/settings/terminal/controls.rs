//! Terminal's own controls: the shells found here, the extra environment's
//! editor, and the font list with "Same as code".

use std::{rc::Rc, sync::OnceLock, time::Duration};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::{
    pages::settings::{
        appearance::controls::{code_font_choices, dynamic_select},
        kit,
    },
    panes::terminal::{Shell, prefs, shells_found},
    settings::{
        TerminalShell,
        registry::{Choice, Def},
        store::{self, RowCx},
    },
    theme::tokens,
};

/// How a shell is told apart: its program and arguments.
fn command_line(program: &str, args: &[String]) -> String {
    std::iter::once(program).chain(args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
}

/// What the select shows after a shell's name: its program, or only the
/// program's file name when the path is long.
fn shown_program(program: &str) -> String {
    if program.chars().count() <= 32 {
        return program.to_string();
    }
    std::path::Path::new(program).file_name().map_or_else(|| program.to_string(), |name| name.to_string_lossy().into_owned())
}

/// The shells found here and the words their choices borrow: each shell's
/// command line (its key), name and shown program.
struct Found {
    shells: Vec<Shell>,
    words: Vec<[String; 3]>,
}

/// The shells found here (the system's default first), each a choice
/// keyed by its command line; `None` while they are still being looked
/// for. Found once: the list doesn't change while dove runs.
fn shell_choices() -> Option<(&'static [Choice], &'static [Shell])> {
    static FOUND: OnceLock<Found> = OnceLock::new();
    static CHOICES: OnceLock<Vec<Choice>> = OnceLock::new();
    let found = match FOUND.get() {
        Some(found) => found,
        None => {
            let shells = shells_found();
            if shells.is_empty() {
                return None;
            }
            FOUND.get_or_init(|| Found {
                words: shells
                    .iter()
                    .map(|shell| [command_line(&shell.program, &shell.args), shell.name.to_string(), shown_program(&shell.program)])
                    .collect(),
                shells,
            })
        }
    };
    let choices =
        CHOICES.get_or_init(|| found.words.iter().map(|[key, name, program]| Choice::new(Def::Str(key), name).detail(program)).collect());
    Some((choices, &found.shells))
}

/// Settings › Terminal › Shell: the shells found here; the first is the
/// system's default (the setting's default too).
pub fn shell(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let Some((choices, shells)) = shell_choices() else {
        crate::panes::terminal::warm_up_shells();
        let handle = window.window_handle();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = handle.update(cx, |_, window, _| window.refresh());
        })
        .detach();
        return div().text_size(px(12.5)).text_color(t.text_muted).child("Looking for shells…").into_any_element();
    };
    let chosen = serde_json::from_value::<TerminalShell>(row.value.clone()).ok();
    let key = chosen.as_ref().map(|shell| command_line(&shell.program, &shell.args));
    // Windows paths ignore case: "c:\windows\…\cmd.exe" is the found Command Prompt.
    let found = key.as_deref().and_then(|key| {
        choices.iter().position(|choice| choice.value.value().as_str().is_some_and(|found| found.eq_ignore_ascii_case(key)))
    });
    // A shell set that isn't found here still starts terminals: it shows
    // as a choice of its own, after the found ones.
    let (choices, current) = match (found, chosen) {
        (Some(ix), _) => (choices, choices[ix].value.value()),
        (None, Some(shell)) => {
            let with_stored = with_stored_shell(choices, shells, &shell);
            (with_stored, with_stored[choices.len()].value.value())
        }
        (None, None) => (choices, choices[0].value.value()),
    };
    let setting = row.setting;
    let scope = row.scope.clone();
    kit::select(
        "terminal-shell",
        choices,
        &current,
        None,
        &t,
        cx,
        Rc::new(move |picked: Value, _, _, cx: &mut App| {
            // The stored shell, after the found ones, is set already.
            let Some(ix) = choices.iter().position(|choice| choice.value.matches(&picked)).filter(|ix| *ix < shells.len()) else {
                return;
            };
            // The system's default is the default: choosing it again resets.
            let value = (ix > 0)
                .then(|| serde_json::to_value(TerminalShell { program: shells[ix].program.clone(), args: shells[ix].args.clone() }).ok())
                .flatten();
            store::set(setting.id, &scope, value, cx);
        }),
    )
}

/// The found shells' `choices` and, last, `shell`: one list per stored
/// shell, made once (the select takes static choices). A stored shell
/// whose program is a found one's (`cmd.exe /k …`) goes by that shell's
/// name ("Command Prompt"), its command line beside it.
fn with_stored_shell(choices: &'static [Choice], shells: &[Shell], shell: &TerminalShell) -> &'static [Choice] {
    static LISTS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, &'static [Choice]>>> =
        std::sync::LazyLock::new(Default::default);
    let key = command_line(&shell.program, &shell.args);
    let mut lists = LISTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(list) = lists.get(&key).copied() {
        return list;
    }
    let line: &'static str = command_line(&shown_program(&shell.program), &shell.args).leak();
    let stored = match shells.iter().find(|found| same_program(&found.program, &shell.program)) {
        Some(found) => Choice::new(Def::Str(key.clone().leak()), found.name.to_string().leak()).detail(line),
        None => Choice::new(Def::Str(key.clone().leak()), line),
    };
    let list: &'static [Choice] = choices.iter().copied().chain(std::iter::once(stored)).collect::<Vec<_>>().leak();
    lists.insert(key, list);
    list
}

/// Whether `a` and `b` name the same program: the same path, or the same
/// file name when either is bare (`cmd.exe`, `C:\Windows\System32\cmd.exe`);
/// Windows names ignore case and `.exe`.
fn same_program(a: &str, b: &str) -> bool {
    let name = |program: &str| {
        let name =
            std::path::Path::new(program).file_name().map_or_else(|| program.to_string(), |name| name.to_string_lossy().into_owned());
        let name = name.to_ascii_lowercase();
        name.strip_suffix(".exe").map(str::to_string).unwrap_or(name)
    };
    let bare = |program: &str| !program.contains(['/', '\\']);
    a.eq_ignore_ascii_case(b) || ((bare(a) || bare(b)) && name(a) == name(b))
}

/// The font choices: the code font, then every code font installed here.
fn font_choices(cx: &App) -> &'static [Choice] {
    static CHOICES: OnceLock<Vec<Choice>> = OnceLock::new();
    CHOICES
        .get_or_init(|| std::iter::once(Choice::new(Def::Str(""), "Same as code")).chain(code_font_choices(cx).iter().copied()).collect())
}

/// Settings › Terminal › Font.
pub fn font(row: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    dynamic_select(row, font_choices(cx), cx)
}

/// The environment lines worth keeping, as `NAME=value`: malformed ones
/// dropped, a name set again replacing its earlier value.
fn tidy(lines: Vec<String>) -> Vec<String> {
    let mut kept: Vec<(String, String)> = Vec::new();
    for (name, value) in prefs::env_pairs(&lines) {
        kept.retain(|(earlier, _)| *earlier != name);
        kept.push((name, value));
    }
    kept.into_iter().map(|(name, value)| format!("{name}={value}")).collect()
}

/// Settings › Terminal › Extra environment: "Edit · N set", opening a card
/// of `NAME=value` entries with × and Add.
pub fn environment(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let lines: Vec<String> = serde_json::from_value(row.value.clone()).unwrap_or_default();
    let count = prefs::env_pairs(&lines).len();
    let open = window.use_keyed_state("terminal-env-open", cx, |_, _| false);
    let is_open = *open.read(cx);
    let set_open = |open: Entity<bool>, value: bool| {
        move |cx: &mut App| {
            open.update(cx, |open, _| *open = value);
            cx.refresh_windows();
        }
    };
    let opener = set_open(open.clone(), true);
    let button = kit::outline_button(
        "terminal-env",
        if count == 0 { "Edit".to_string() } else { format!("Edit · {count} set") },
        &t,
        move |_, cx| opener(cx),
    )
    .when(is_open, |this| this.border_color(t.blue));
    let card = is_open.then(|| {
        let setting = row.setting;
        let scope = row.scope.clone();
        let closer = set_open(open.clone(), false);
        let list = kit::chips(
            "terminal-env",
            &lines,
            "NAME=value",
            window,
            cx,
            Rc::new(move |next: Vec<String>, _, cx: &mut App| {
                let next = tidy(next);
                store::set(setting.id, &scope, (!next.is_empty()).then(|| Value::from(next)), cx);
            }),
        );
        kit::popup_card(&t)
            .id("terminal-env-card")
            .w(px(380.))
            .px(px(14.))
            .py(px(12.))
            .gap(px(8.))
            .on_mouse_down_out(move |_, _, cx| closer(cx))
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Extra environment"),
            )
            .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_muted).child(
                "One NAME=value each. New terminals and agents' commands get them; a terminal already open keeps what it started with.",
            ))
            // The list (and its Add) at the card's right edge, under the
            // Edit that opened it.
            .child(div().w_full().flex().justify_end().child(list))
    });
    div().relative().flex_none().child(button).when_some(card, |this, card| this.child(kit::drop_down(card))).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn environment_entries_are_tidied() {
        let lines = ["A=1", "broken", "B = two", "A=3"].map(String::from).to_vec();
        assert_eq!(tidy(lines), vec!["B= two".to_string(), "A=3".to_string()]);
    }

    #[test]
    fn a_long_program_path_shows_its_file_name() {
        assert_eq!(shown_program("/bin/zsh"), "/bin/zsh");
        // A path of this OS: Windows' `\` is part of a file name elsewhere.
        let (long, name) = if cfg!(windows) {
            (r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe", "powershell.exe")
        } else {
            ("/usr/local/microsoft/powershell/7/bin/pwsh", "pwsh")
        };
        assert_eq!(shown_program(long), name);
    }
}
