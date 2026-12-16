//! The Strings tab (B1, "Strings and the code that uses them"): the index's
//! counts ("1,840 strings · 1,212 UTF-16 · 628 ASCII"), the filter with
//! its `.*` toggle, the chips All / UTF-16 / ASCII / Used, the header
//! `N MATCHES ⌄ | USED BY`, then one row per string with its encoding and
//! how many functions use it, and the note on where that comes from.
//!
//! Strings come from `search_strings` a page at a time; who uses one comes
//! from `xrefs` on its address, asked for the rows in view (and, for the
//! Used chip, for every string). A click selects a string: the sidebar
//! tells the References pane, which lists its users. A double click goes
//! to its first use.

use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
    time::Duration,
};

use dove_binary::{
    Client,
    wire::strings::{Coverage, StringEncoding, StringPage, StringQuery, StringRow, Users},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::{ManagedTooltipExt as _, Tooltip};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    dropdown::{self, Item},
    fetch::{self, Source},
    paged::{Page, Paged},
    parts::{self, Needle, Notice},
};
use crate::{
    binary::session::{BinaryKey, BinarySession, Place, SessionEvent},
    kit::Control as _,
    panes::sidebar::parts::{skeleton_row, state_button, thousands},
    theme::{Tokens, tokens},
};

/// How long typing settles before the strings are asked for again.
const TYPING_SETTLE: Duration = Duration::from_millis(200);

/// Users asked for at once.
const COUNTING: usize = 4;

/// The note under the list.
const FOOTNOTE: &str = "Strings are read from the file. Who uses them comes from the references Dove found.";

/// The chips over the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Chip {
    #[default]
    All,
    Utf16,
    Ascii,
    Utf8,
    Used,
}

impl Chip {
    fn label(self) -> &'static str {
        match self {
            Chip::All => "All",
            Chip::Utf16 => "UTF-16",
            Chip::Ascii => "ASCII",
            Chip::Utf8 => "UTF-8",
            Chip::Used => "Used",
        }
    }

    /// The encoding the engine filters by.
    fn encoding(self) -> Option<StringEncoding> {
        match self {
            Chip::Utf16 => Some(StringEncoding::Utf16),
            Chip::Ascii => Some(StringEncoding::Ascii),
            Chip::Utf8 => Some(StringEncoding::Utf8),
            Chip::All | Chip::Used => None,
        }
    }

    /// The chips a binary shows: UTF-8 only when it has UTF-8 strings.
    pub(super) fn shown(coverage: Option<&Coverage>) -> Vec<Chip> {
        let mut chips = vec![Chip::All, Chip::Utf16, Chip::Ascii];
        if coverage.is_some_and(|coverage| coverage.utf8 > 0) {
            chips.push(Chip::Utf8);
        }
        chips.push(Chip::Used);
        chips
    }
}

/// The line of counts: every string, then each encoding the file has.
pub(super) fn counts_text(coverage: &Coverage) -> String {
    let mut text = format!("{} strings", thousands(coverage.strings));
    // The design names UTF-16 and ASCII; UTF-8 strings have their chip.
    for (count, label) in [(coverage.utf16, "UTF-16"), (coverage.ascii, "ASCII")] {
        if count > 0 {
            text.push_str(&format!(" · {} {label}", thousands(count)));
        }
    }
    text
}

/// A string as the row shows it: a C literal, `L"…"` for UTF-16.
pub(super) fn literal(row: &StringRow) -> String {
    let prefix = if row.encoding.starts_with("utf16") { "L" } else { "" };
    format!("{prefix}\"{}\"", row.text)
}

/// The encoding as a string's card names it.
fn encoding_name(encoding: &str) -> String {
    match encoding {
        "ascii" => "ASCII".to_owned(),
        "utf8" => "UTF-8".to_owned(),
        "utf16le" => "UTF-16 LE".to_owned(),
        "utf16be" => "UTF-16 BE".to_owned(),
        "utf16" => "UTF-16".to_owned(),
        other => other.to_uppercase(),
    }
}

/// The encoding's tag.
fn encoding_tag(encoding: &str) -> String {
    match encoding {
        "ascii" => "ASCII".to_owned(),
        "utf8" => "UTF-8".to_owned(),
        "utf16le" | "utf16" => "UTF-16".to_owned(),
        other => other.to_uppercase(),
    }
}

/// How many functions use a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Count {
    Asking,
    Known(usize),
    Failed,
}

/// The rows the chip and filter keep, by index: `used` counts each row's
/// users once known; the Used chip keeps only rows used at least once.
pub(super) fn kept(rows: &[StringRow], chip: Chip, needle: &Needle, local: bool, used: impl Fn(u64) -> Option<usize>) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| !local || needle.matches([row.text.as_str()]))
        .filter(|(_, row)| chip != Chip::Used || row.address.and_then(&used).is_some_and(|count| count > 0))
        .map(|(ix, _)| ix)
        .collect()
}

/// One binary's strings.
struct Strings {
    id: String,
    client: Client,
    query: StringQuery,
    table: Paged<StringRow, usize>,
    coverage: Option<Coverage>,
    counts: HashMap<u64, Count>,
    /// Strings whose users are asked for next, the rows in view first.
    queue: VecDeque<u64>,
    asking: usize,
    selected: Option<u64>,
}

pub struct StringsTab {
    session: Entity<BinarySession>,
    filter: Entity<InputState>,
    filters: parts::FilterMemory<BinaryKey>,
    regex: bool,
    chip: Chip,
    min_length: Option<usize>,
    binaries: HashMap<BinaryKey, Strings>,
    scroll: UniformListScrollHandle,
    typing: Option<Task<()>>,
    menu: dropdown::Open,
    _subscriptions: Vec<Subscription>,
}

impl StringsTab {
    pub fn new(session: Entity<BinarySession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter strings"));
        let subscriptions = vec![
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.typed(cx),
                InputEvent::PressEnter { .. } => this.requery(cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
            }),
            cx.subscribe_in(&session, window, |this, _, event: &SessionEvent, window, cx| match *event {
                SessionEvent::Ready(_) | SessionEvent::Activated(_) => {
                    this.show_filter(window, cx);
                    this.requery(cx);
                }
                SessionEvent::Closed(key) => {
                    this.binaries.remove(&key);
                    this.filters.forget(|shown| *shown == key);
                }
                _ => {}
            }),
        ];
        let mut this = Self {
            session,
            filter,
            filters: parts::FilterMemory::new(),
            regex: false,
            chip: Chip::All,
            min_length: None,
            binaries: HashMap::new(),
            scroll: UniformListScrollHandle::new(),
            typing: None,
            menu: None,
            _subscriptions: subscriptions,
        };
        this.show_filter(window, cx);
        this.requery(cx);
        this
    }

    /// Put the active binary's own filter in the field.
    fn show_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.session.read(cx).active_key() {
            parts::show_filter(&mut self.filters, &self.filter, key, window, cx);
        }
    }

    fn needle(&self, cx: &App) -> Needle {
        Needle::new(&self.filter.read(cx).value(), self.regex)
    }

    /// The rows are filtered here, not by the engine: a regular
    /// expression, or the Used chip. Every page is then read.
    fn local(&self) -> bool {
        self.regex || self.chip == Chip::Used
    }

    /// What the engine is asked for.
    fn query(&self, cx: &App) -> StringQuery {
        let text = if self.regex { String::new() } else { self.filter.read(cx).value().trim().to_owned() };
        StringQuery { text, encoding: self.chip.encoding(), min_length: self.min_length }
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        if self.regex {
            cx.notify();
            return;
        }
        self.typing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_SETTLE).await;
            let _ = this.update(cx, |this, cx| this.requery(cx));
        }));
    }

    fn set_chip(&mut self, chip: Chip, cx: &mut Context<Self>) {
        self.chip = chip;
        self.requery(cx);
    }

    fn set_min_length(&mut self, min_length: Option<usize>, cx: &mut Context<Self>) {
        self.min_length = min_length;
        self.requery(cx);
    }

    fn toggle_regex(&mut self, cx: &mut Context<Self>) {
        self.regex = !self.regex;
        self.requery(cx);
    }

    /// Ask the active binary for the strings the query keeps, unless its
    /// list already answers them.
    fn requery(&mut self, cx: &mut Context<Self>) {
        self.typing = None;
        let Some(source) = Source::active(&self.session, cx) else {
            return;
        };
        let query = self.query(cx);
        let strings = self.binaries.entry(source.key).or_insert_with(|| Strings {
            id: source.id.clone(),
            client: source.client.clone(),
            query: query.clone(),
            table: Paged::new(0),
            coverage: None,
            counts: HashMap::new(),
            queue: VecDeque::new(),
            asking: 0,
            selected: None,
        });
        if strings.query != query || strings.table.error.is_some() {
            strings.query = query;
            strings.table = Paged::new(0);
            strings.queue.clear();
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.load_more(source.key, cx);
        cx.notify();
    }

    fn load_more(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(strings) = self.binaries.get_mut(&key) else {
            return;
        };
        let Some(&offset) = strings.table.wants() else {
            return;
        };
        let arguments = strings.query.arguments(&strings.id, offset);
        let client = strings.client.clone();
        let query = strings.query.clone();
        strings.table.loading = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let reply = fetch::call(&client, "search_strings", arguments, &executor, |preparing| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(strings) = this.binaries.get_mut(&key) {
                        strings.table.preparing = Some(preparing.unwrap_or_default());
                        cx.notify();
                    }
                });
            })
            .await;
            let page = reply.and_then(|reply| StringPage::parse(&reply));
            let _ = this.update(cx, |this, cx| {
                let local = this.local();
                let Some(strings) = this.binaries.get_mut(&key).filter(|strings| strings.query == query) else {
                    return;
                };
                let page = page.map(|page| {
                    if page.coverage.is_some() {
                        strings.coverage = page.coverage;
                    }
                    Page { rows: page.rows, total: page.total, next: page.next_offset, status: page.status, notes: page.warnings }
                });
                strings.table.receive(page, &offset);
                if local {
                    let addresses: Vec<u64> = strings.table.rows.iter().filter_map(|row| row.address).collect();
                    this.count(key, addresses, false, cx);
                    this.load_more(key, cx);
                }
                cx.notify();
            });
        }));
    }

    /// Ask who uses the strings at `addresses`; `first` puts them before
    /// the strings already waiting (the rows in view).
    fn count(&mut self, key: BinaryKey, addresses: Vec<u64>, first: bool, cx: &mut Context<Self>) {
        let Some(strings) = self.binaries.get_mut(&key) else {
            return;
        };
        let new: Vec<u64> = addresses.into_iter().filter(|address| !strings.counts.contains_key(address)).collect();
        for address in &new {
            strings.counts.insert(*address, Count::Asking);
        }
        if first {
            for address in new.into_iter().rev() {
                strings.queue.push_front(address);
            }
        } else {
            strings.queue.extend(new);
        }
        self.pump(key, cx);
    }

    /// Keep [`COUNTING`] user queries running while strings wait.
    fn pump(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(strings) = self.binaries.get_mut(&key) else {
            return;
        };
        while strings.asking < COUNTING {
            let Some(address) = strings.queue.pop_front() else {
                break;
            };
            strings.asking += 1;
            let client = strings.client.clone();
            let arguments = Users::arguments(&strings.id, address);
            cx.spawn(async move |this, cx| {
                let executor = cx.background_executor().clone();
                let users = fetch::call(&client, "xrefs", arguments, &executor, |_| {}).await.and_then(|reply| Users::parse(&reply));
                let _ = this.update(cx, |this, cx| {
                    if let Some(strings) = this.binaries.get_mut(&key) {
                        strings.asking -= 1;
                        let count = match users {
                            Ok(users) => Count::Known(users.functions.iter().filter(|user| user.address.is_some()).count()),
                            Err(_) => Count::Failed,
                        };
                        strings.counts.insert(address, count);
                        this.pump(key, cx);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn select(&mut self, key: BinaryKey, row: usize, double: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(strings) = self.binaries.get_mut(&key) else {
            return;
        };
        let Some(row) = strings.table.rows.get(row) else {
            return;
        };
        let Some(address) = row.address else {
            return;
        };
        strings.selected = Some(address);
        let text = SharedString::from(literal(row));
        let string = double.then(|| crate::binary::session::StringUse {
            site: 0,
            address,
            literal: text.clone(),
            encoding: encoding_name(&row.encoding).into(),
            section: row.section.clone().map(Into::into),
            size: row.byte_length,
        });
        // The References pane follows the session's selected address.
        self.session.update(cx, |session, cx| session.select(key, address, cx));
        // References comes forward with its users and the strings near it.
        crate::pages::binary::references::show_string(&self.session, key, address, text, window, cx);
        if let Some(string) = string {
            self.go_first_use(key, string, cx);
        }
        cx.notify();
    }

    /// Go to the first function that uses `string`; the line there shows
    /// it in its card.
    fn go_first_use(&mut self, key: BinaryKey, string: crate::binary::session::StringUse, cx: &mut Context<Self>) {
        let Some(strings) = self.binaries.get(&key) else {
            return;
        };
        let client = strings.client.clone();
        let arguments = Users::arguments(&strings.id, string.address);
        let session = self.session.downgrade();
        cx.spawn(async move |_, cx| {
            let executor = cx.background_executor().clone();
            let Ok(users) = fetch::call(&client, "xrefs", arguments, &executor, |_| {}).await.and_then(|reply| Users::parse(&reply)) else {
                return;
            };
            let Some(user) = users.functions.into_iter().find(|user| user.address.is_some()) else {
                return;
            };
            let site = user.sites.first().copied();
            let place = Place { function: user.address, address: site, name: user.name.map(Into::into) };
            let _ = session.update(cx, |session, cx| match site {
                Some(site) => session.navigate_to_string_use(key, place, crate::binary::session::StringUse { site, ..string }, cx),
                None => session.navigate(key, place, cx),
            });
        })
        .detach();
    }

    fn retry(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if let Some(strings) = self.binaries.get_mut(&key) {
            strings.table.error = None;
        }
        self.load_more(key, cx);
        cx.notify();
    }

    fn open_length_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let items = [
            (None, "Any length"),
            (Some(8), "8 characters or more"),
            (Some(16), "16 characters or more"),
            (Some(32), "32 characters or more"),
        ]
        .into_iter()
        .map(|(length, label)| {
            let this = this.clone();
            Item::new(label).checked(self.min_length == length).on_select(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.set_min_length(length, cx));
            })
        })
        .collect();
        let below = point(position.x - px(4.), position.y + px(10.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 220., below, window, cx));
        cx.notify();
    }

    fn render_row(&self, key: BinaryKey, ix: usize, row: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(strings) = self.binaries.get(&key) else {
            return div().into_any_element();
        };
        let Some(string) = strings.table.rows.get(row) else {
            return div().into_any_element();
        };
        let selected = string.address.is_some() && strings.selected == string.address;
        let count = string.address.and_then(|address| strings.counts.get(&address)).map(|count| match count {
            Count::Known(count) => thousands(*count),
            Count::Asking => String::new(),
            Count::Failed => "?".to_owned(),
        });
        let tip = match (&string.section, string.address) {
            (Some(section), Some(address)) => format!("{section} · {address:x}"),
            (None, Some(address)) => format!("{address:x}"),
            (_, None) => "Outside the loaded image: no code can use it.".to_owned(),
        };
        parts::row_frame(("binary-string", ix), 0., selected, t)
            .control(accesskit::Role::ListItem, string.text.clone(), t)
            .aria_selected(selected)
            .child(Icon::new(IconName::Quote).flex_none().size(px(12.)).text_color(t.text_muted))
            .child(parts::mono_cell(literal(string), if selected { t.text } else { t.syntax.literal }, false, t))
            .child(parts::tag(encoding_tag(&string.encoding), t))
            .child(div().flex_1())
            .children(count.map(|count| parts::count_cell(count, t)))
            .managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| this.select(key, row, event.click_count() >= 2, window, cx)))
            .into_any_element()
    }
}

impl Render for StringsTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(key) = self.session.read(cx).active_key() else {
            return div().into_any_element();
        };
        let needle = self.needle(cx);
        let local = self.local();
        let chip = self.chip;
        let focused = self.filter.read(cx).focus_handle(cx).is_focused(window);
        let regex = parts::regex_toggle("binary-strings-regex", self.regex, &t, cx.listener(|this, _, _, cx| this.toggle_regex(cx)));
        let field = parts::filter_field(&self.filter, focused, Some(regex), &t);
        let Some(strings) = self.binaries.get(&key) else {
            return v_flex().size_full().child(parts::status_line(None, "Reading strings…", &t)).child(field).into_any_element();
        };
        let lines = kept(&strings.table.rows, chip, &needle, local, |address| match strings.counts.get(&address) {
            Some(Count::Known(count)) => Some(*count),
            _ => None,
        });
        let shown = lines.len();
        let table = &strings.table;
        let status = parts::status_line(
            Some(parts::status_icon(IconName::Quote, 12., t.text_muted)),
            strings.coverage.as_ref().map_or_else(|| "Reading strings…".to_owned(), counts_text),
            &t,
        );
        let this = cx.weak_entity();
        let options: Vec<(Chip, SharedString)> =
            Chip::shown(strings.coverage.as_ref()).into_iter().map(|chip| (chip, chip.label().into())).collect();
        let chips = h_flex().flex_none().w_full().px(px(10.)).pb(px(6.)).child(parts::segments(
            "binary-strings-chips",
            &options,
            chip,
            &t,
            move |chip, _, cx| {
                let _ = this.update(cx, |this, cx| this.set_chip(chip, cx));
            },
        ));
        let text_filtered = !needle.is_empty();
        let total = if local { shown } else { table.total.unwrap_or(shown) };
        let (label, count) = match (text_filtered, chip) {
            (true, _) => (parts::matches(total), None),
            (false, Chip::All) => ("All strings".to_owned(), Some(thousands(total))),
            (false, chip) => (chip.label().to_owned(), Some(thousands(total))),
        };
        let header = parts::list_header(
            parts::header_menu(label, count, &t)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| this.open_length_menu(event.position, window, cx)),
                )
                .into_any_element(),
            Some("Used by"),
            &t,
        );
        let notice = match (&table.error, &table.preparing, &needle) {
            (_, _, Needle::Invalid(message)) => Some(parts::notice("binary-strings-notice", Notice::Failed(message.clone()), &t)),
            (Some(error), _, _) => Some(parts::notice("binary-strings-notice", Notice::Failed(error.clone()), &t)),
            (None, Some(preparing), _) => {
                Some(parts::notice("binary-strings-notice", Notice::Preparing(fetch::preparing_text(Some(preparing), "the strings")), &t))
            }
            (None, None, _) if !table.notes.is_empty() => {
                Some(parts::notice("binary-strings-notice", Notice::Partial(table.notes.clone()), &t))
            }
            _ => None,
        };
        let failed = table.error.is_some();
        let more = table.next.is_some() && !failed;
        let counting = chip == Chip::Used && (strings.asking > 0 || !strings.queue.is_empty());
        let empty: Option<AnyElement> = if shown > 0 {
            None
        } else if !table.loaded && !failed {
            Some(
                v_flex()
                    .children((0..6).map(|ix| skeleton_row(("binary-string-skeleton", ix), 0., 110. + 13. * (ix % 3) as f32, 0x0f, &t, cx)))
                    .into_any_element(),
            )
        } else if failed {
            None
        } else if more || counting {
            Some(parts::footnote("Looking for strings code uses…", 10., &t).into_any_element())
        } else {
            Some(parts::footnote(if text_filtered { "No string matches." } else { "No strings here." }, 10., &t).into_any_element())
        };
        let list_view = (shown > 0).then(|| {
            uniform_list(
                "binary-strings",
                shown,
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    let t = tokens(cx);
                    let Some(strings) = this.binaries.get(&key) else {
                        return Vec::new();
                    };
                    let rows: Vec<usize> = range.clone().filter_map(|ix| lines.get(ix).copied()).collect();
                    let visible: Vec<u64> = rows.iter().filter_map(|&row| strings.table.rows.get(row)?.address).collect();
                    if range.end > 0 && !this.local() && parts::wants_more(range.end - 1, strings.table.rows.len()) {
                        this.load_more(key, cx);
                    }
                    this.count(key, visible, true, cx);
                    rows.into_iter()
                        .zip(range)
                        .map(|(row, ix)| {
                            div().w_full().pb(px(parts::ROW_GAP)).child(this.render_row(key, ix, row, &t, cx)).into_any_element()
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .size_full()
            .track_scroll(&self.scroll)
        });
        let menu = self.menu.as_ref().map(|(menu, _)| dropdown::overlay(menu, cx));
        v_flex()
            .id("binary-strings-tab")
            .size_full()
            .child(status)
            .child(field)
            .child(chips)
            .children(notice)
            .when(failed, |this| {
                this.child(div().px(px(10.)).pb(px(6.)).child(state_button(
                    "binary-strings-retry",
                    Some(IconName::RotateCcw),
                    "Try again",
                    &t,
                    cx.listener(move |this, _, _, cx| this.retry(key, cx)),
                )))
            })
            .child(header)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_h_0()
                            .max_h_full()
                            .w_full()
                            .px(px(6.))
                            .when(shown > 0, |this| this.h(px(25. * shown as f32)))
                            .children(empty)
                            .children(list_view),
                    )
                    .child(parts::footnote(FOOTNOTE, 14., &t)),
            )
            .children(menu)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn string(address: u64, text: &str, encoding: &str) -> StringRow {
        StringRow {
            address: Some(address),
            file_offset: address,
            byte_length: text.len() as u64,
            text: text.to_owned(),
            raw_text: None,
            text_truncated: false,
            encoding: encoding.to_owned(),
            section: Some(".rdata".to_owned()),
            confidence: Some("high".to_owned()),
        }
    }

    #[test]
    fn the_counts_line_names_each_encoding_the_file_has() {
        let coverage = Coverage { strings: 1840, ascii: 628, utf8: 0, utf16: 1212 };
        assert_eq!(counts_text(&coverage), "1,840 strings · 1,212 UTF-16 · 628 ASCII");
        assert_eq!(Chip::shown(Some(&coverage)), [Chip::All, Chip::Utf16, Chip::Ascii, Chip::Used]);
        let with_utf8 = Coverage { utf8: 17, ..coverage };
        assert_eq!(counts_text(&with_utf8), "1,840 strings · 1,212 UTF-16 · 628 ASCII");
        assert_eq!(Chip::shown(Some(&with_utf8)), [Chip::All, Chip::Utf16, Chip::Ascii, Chip::Utf8, Chip::Used]);
    }

    #[test]
    fn chips_ask_the_engine_for_an_encoding_and_used_is_counted_here() {
        assert_eq!(Chip::Utf16.encoding(), Some(StringEncoding::Utf16));
        assert_eq!(Chip::Used.encoding(), None);
        let rows = [string(0x10, "UTF-8 with BOM", "utf16le"), string(0x20, "ANSI", "utf16le"), string(0x30, "unused", "ascii")];
        let used = |address: u64| match address {
            0x10 => Some(2),
            0x30 => Some(0),
            _ => None,
        };
        let none = Needle::new("", false);
        assert_eq!(kept(&rows, Chip::All, &none, false, used), [0, 1, 2]);
        assert_eq!(kept(&rows, Chip::Used, &none, true, used), [0], "unknown and unused strings are left out");
        assert_eq!(kept(&rows, Chip::All, &Needle::new("^U", true), true, used), [0, 2]);
        // A text filter the engine applied is not applied again.
        assert_eq!(kept(&rows, Chip::All, &Needle::new("zzz", false), false, used), [0, 1, 2]);
    }

    #[test]
    fn rows_read_as_c_literals() {
        assert_eq!(literal(&string(0x10, "UTF-8", "utf16le")), "L\"UTF-8\"");
        assert_eq!(literal(&string(0x10, "%s\\n", "ascii")), "\"%s\\n\"");
        assert_eq!(encoding_tag("utf16le"), "UTF-16");
        assert_eq!(encoding_name("utf16le"), "UTF-16 LE");
        assert_eq!(encoding_name("ascii"), "ASCII");
    }
}
