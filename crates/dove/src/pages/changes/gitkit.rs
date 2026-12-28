//! What the git views share (the editor's blame, the file and line
//! histories, the pull request's review comments): how ages read, who
//! made a commit in words, the small segmented filter of the sheet's
//! panels, and a line of code as the design draws it (number, bar, code).

use std::{ops::Range, rc::Rc, time::SystemTime};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Control as _, Role},
    theme::{Tokens, with_alpha},
};

/// Seconds since the Unix epoch, now.
pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// How many calendar days back the moment `seconds` ago falls, in local
/// time: 0 earlier today, 1 yesterday whatever the hour.
pub fn days_back(seconds: i64) -> i64 {
    days_back_from(&chrono::Local::now(), seconds)
}

/// [`days_back`] counted from `now` rather than the clock.
pub fn days_back_from<Tz: chrono::TimeZone>(now: &chrono::DateTime<Tz>, seconds: i64) -> i64 {
    crate::display_fmt::calendar_days_ago(now, std::time::Duration::from_secs(seconds.max(0) as u64))
}

/// A change's age where room is short (the blame column, history rows):
/// "now", "12 min", "2 h", "yesterday", "5 days", "3 weeks", "last month",
/// "4 months", "2 years".
pub fn short_age(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < MINUTE => "now".into(),
        s if s < HOUR => format!("{} min", s / MINUTE),
        s if s < DAY => format!("{} h", s / HOUR),
        s if s < 14 * DAY => match days_back(s) {
            ..=1 => "yesterday".into(),
            days => format!("{days} days"),
        },
        s if s < 31 * DAY => format!("{} weeks", s / (7 * DAY)),
        s if s < 62 * DAY => "last month".into(),
        s if s < 365 * DAY => format!("{} months", s / (30 * DAY)),
        s if s < 730 * DAY => "last year".into(),
        s => format!("{} years", s / (365 * DAY)),
    }
}

/// A change's age in a sentence: "just now", "an hour ago", "2 hours
/// ago", "5 days ago", "last month".
pub fn long_ago(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < MINUTE => "just now".into(),
        s if s < 2 * MINUTE => "a minute ago".into(),
        s if s < HOUR => format!("{} minutes ago", s / MINUTE),
        s if s < 2 * HOUR => "an hour ago".into(),
        s if s < DAY => format!("{} hours ago", s / HOUR),
        s if s < 14 * DAY => match days_back(s) {
            ..=1 => "yesterday".into(),
            days => format!("{days} days ago"),
        },
        s if s < 31 * DAY => format!("{} weeks ago", s / (7 * DAY)),
        s if s < 62 * DAY => "last month".into(),
        s if s < 365 * DAY => format!("{} months ago", s / (30 * DAY)),
        s if s < 730 * DAY => "last year".into(),
        s => format!("{} years ago", s / (365 * DAY)),
    }
}

/// The shortest age of all: "now", "5m", "2h", "3d", "6w", "1y" (a
/// comment's time).
pub fn tiny_age(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < MINUTE => "now".into(),
        s if s < HOUR => format!("{}m", s / MINUTE),
        s if s < DAY => format!("{}h", s / HOUR),
        s if s < 7 * DAY => format!("{}d", s / DAY),
        s if s < 365 * DAY => format!("{}w", s / (7 * DAY)),
        s => format!("{}y", s / (365 * DAY)),
    }
}

/// Who made a commit, as history rows say it: the agent that helped (named
/// by the commit's trailers) "kept by" its author, or the author alone
/// ("you" for your own).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// The first agent that helped, if one did.
    pub role: Option<Role>,
    pub author: String,
    pub mine: bool,
}

impl Who {
    pub fn of(author: &str, email: &str, me: Option<&str>, agents: Option<&Vec<String>>) -> Self {
        let mine = me.is_some_and(|me| me.eq_ignore_ascii_case(email));
        let role = agents.and_then(|agents| agents.first()).map(|agent| Role::of_agent(agent));
        Self { role, author: author.to_owned(), mine }
    }

    /// "you" or the author's name.
    pub fn author_words(&self) -> String {
        if self.mine { "you".into() } else { self.author.clone() }
    }

    /// "Worker, kept by you", "you", "Lena K".
    pub fn words(&self) -> String {
        match self.role {
            Some(role) => format!("{}, kept by {}", role.label(), self.author_words()),
            None => self.author_words(),
        }
    }

    /// The blame column's name: the agent, else the author.
    pub fn short(&self) -> String {
        match self.role {
            Some(role) => role.label().to_owned(),
            None => self.author_words(),
        }
    }
}

/// The small segmented filter of the sheet's panels (All / Agents /
/// People, Mine / To review / All, Conversation / Files / Checks): 12px
/// labels, the picked one filled.
pub fn seg(
    id: impl Into<ElementId>,
    labels: &[SharedString],
    picked: usize,
    t: &Tokens,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let on_pick = Rc::new(on_pick);
    div().id(id).flex().flex_none().items_center().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle).children(
        labels.iter().enumerate().map(|(ix, label)| {
            let on = ix == picked;
            let on_pick = on_pick.clone();
            div()
                .id(ix)
                .control(accesskit::Role::Tab, label.clone(), t)
                .aria_selected(on)
                .flex()
                .items_center()
                .py(px(3.))
                .px(px(10.))
                .rounded(px(5.))
                .text_size(px(12.))
                .line_height(px(15.))
                .whitespace_nowrap()
                .cursor_pointer()
                .when(on, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!on, |this| this.text_color(t.text_secondary).hover(|this| this.text_color(t.text)))
                .on_click(move |_, window, cx| on_pick(ix, window, cx))
                .child(label.clone())
        }),
    )
}

/// How a line of code is marked in a snippet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Plain,
    Removed,
    Added,
    /// The line a review comment is on.
    Commented,
}

/// One 20px line of code as the design draws it: the number right-aligned
/// in a 44px column (12px to spare), a 3px bar, 10px, then the code.
pub fn code_row(number: Option<u32>, text: SharedString, highlights: Vec<(Range<usize>, HighlightStyle)>, mark: Mark, t: &Tokens) -> Div {
    let (tint, bar) = match mark {
        Mark::Plain => (None, None),
        Mark::Removed => (Some(with_alpha(t.red, 0x1c)), Some(t.red)),
        Mark::Added => (Some(with_alpha(t.green, 0x1c)), Some(t.green)),
        Mark::Commented => (Some(with_alpha(t.yellow, 0x1a)), Some(t.yellow)),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(20.))
        .w_full()
        .overflow_hidden()
        .when_some(tint, |this, tint| this.bg(tint))
        .child(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .w(px(44.))
                .pr(px(12.))
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.line_number)
                .children(number.map(|number| number.to_string())),
        )
        .child(div().flex_none().w(px(3.)).h_full().when_some(bar, |this, bar| this.bg(bar)))
        .child(div().flex_none().w(px(10.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .font_family(t.mono_font.clone())
                .text_size(px(12.5))
                .line_height(px(17.))
                .text_color(t.code_text)
                .child(StyledText::new(text).with_highlights(highlights)),
        )
}

/// `lines` of `language` highlighted, tabs as four spaces, each with its
/// highlights.
pub fn highlighted(lines: &[String], language: &str, cx: &App) -> Vec<(SharedString, Vec<(Range<usize>, HighlightStyle)>)> {
    let theme = gpui_kit::component::ActiveTheme::theme(cx).highlight_theme.clone();
    crate::chrome::hover_card::highlight_lines(&lines.join("\n"), language, &theme)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn ages_read_short_long_and_tiny() {
        assert_eq!(short_age(2 * HOUR + 5), "2 h");
        assert_eq!(short_age(5 * DAY), "5 days");
        assert_eq!(short_age(21 * DAY), "3 weeks");
        assert_eq!(short_age(40 * DAY), "last month");
        assert_eq!(long_ago(2 * HOUR), "2 hours ago");
        assert_eq!(long_ago(HOUR + 1), "an hour ago");
        assert_eq!(long_ago(5 * DAY), "5 days ago");
        assert_eq!(tiny_age(3 * HOUR), "3h");
        assert_eq!(tiny_age(-5), "now");
    }

    #[test]
    fn days_count_by_the_calendar_and_years_read_in_words() {
        use chrono::TimeZone as _;
        let wednesday_9 = chrono::Utc.with_ymd_and_hms(2026, 3, 4, 9, 0, 0).unwrap();
        // Monday 10:00 is two days back on Wednesday 09:00, not "yesterday".
        assert_eq!(days_back_from(&wednesday_9, 47 * HOUR), 2);
        assert_eq!(days_back_from(&wednesday_9, 10 * HOUR), 1);
        assert_eq!(days_back_from(&wednesday_9, 8 * HOUR), 0);
        assert_eq!(days_back_from(&wednesday_9, i64::MIN), 0);
        let before_epoch = chrono::Utc.with_ymd_and_hms(1969, 12, 31, 0, 1, 0).unwrap();
        assert_eq!(days_back_from(&before_epoch, i64::MAX), 96_465_291);
        assert_eq!(long_ago(400 * DAY), "last year");
        assert_eq!(long_ago(800 * DAY), "2 years ago");
    }

    #[test]
    fn who_names_the_agent_kept_by_its_author() {
        let agents = vec!["Worker".to_owned()];
        let kept = Who::of("Sam", "sam@dove.dev", Some("SAM@dove.dev"), Some(&agents));
        assert_eq!(kept.words(), "Worker, kept by you");
        assert_eq!(kept.short(), "Worker");
        let theirs = Who::of("Lena K", "lena@dove.dev", Some("sam@dove.dev"), None);
        assert_eq!((theirs.words(), theirs.short()), ("Lena K".to_owned(), "Lena K".to_owned()));
        assert_eq!(Who::of("Sam", "sam@dove.dev", Some("sam@dove.dev"), None).words(), "you");
    }
}
