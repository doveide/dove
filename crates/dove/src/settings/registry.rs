//! Every setting the Settings page shows, declared once: its id (the key in
//! `settings.json`, like `editor.tab_size`), the page and section it sits
//! in, its label, description and search words, its default, the control
//! that edits it, whether a project may override it and whether it needs a
//! restart. Each page declares its entries in its own file
//! (`pages/settings/<page>.rs`, a [`PageDef`]); [`pages`] lists the pages
//! in the navigation's order and [`find`] looks an id up.
//!
//! # Where values live
//!
//! - User values sit in `<config>/dove/settings.json` as flat dotted keys
//!   next to the older typed fields. A key is written only while it differs
//!   from its default: setting the default removes it.
//! - Project values sit in `<project root>/.dove/settings.json`, with the same
//!   keys, and are read only for settings declared [`Setting::project`].
//! - A value resolves as project, then user, then the registry's default. An
//!   entry that replaces an older typed field names it with
//!   [`Setting::legacy`] (a JSON pointer into `settings.json`), read while the
//!   dotted key is absent, so nobody loses their value.
//!
//! # Declaring a setting
//!
//! Each page file declares `pub const SETTINGS: &[Setting]`, built with
//! [`Setting::new`]`(id, page, section, label, default, control)` and any of
//! `.desc(..)`, `.words(..)` (extra search words), `.project()`,
//! `.restart()` (the page shows the restart banner while the value differs
//! from the one dove started with), `.legacy(..)`, `.on_change(..)` (runs
//! after every write) and `.when(..)` (the row shows only while it returns
//! true). Rows render in declaration order, sections in order of first
//! appearance. A [`Control::Custom`] draws its own control inside the
//! standard row; a [`Control::Block`] replaces the whole row and still shows
//! in search results when its words match.
//!
//! # Reading and writing
//!
//! Runtime code reads with `store::get::<T>(id, root)` (the default when the
//! stored JSON doesn't fit `T`) or `store::value`, writes with
//! `store::set(id, &scope, Some(value), cx)` (`None` resets), and observes
//! the `store::Changed` global, which fires after every write and reload.
//! Pass the project root wherever a project may override the value.

use std::{collections::HashMap, sync::LazyLock};

use gpui_kit::{AnyElement, App, Window, assets::IconName};
use serde_json::Value;

use crate::settings::store::RowCx;

/// The Settings page's pages, in the navigation's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    General,
    Notifications,
    /// macOS only ([`Page::shown`]).
    Permissions,
    Appearance,
    Editor,
    Terminal,
    Ai,
    Agents,
    Spending,
    Tools,
    Binary,
    Git,
    Keys,
    Projects,
    About,
}

impl Page {
    /// The page's declaration.
    pub fn def(self) -> &'static PageDef {
        pages().iter().find(|page| page.id == self).copied().expect("every page is declared")
    }

    /// Whether this Dove lists the page: Permissions only on macOS, where
    /// the OS asks the user for them.
    pub fn shown(self) -> bool {
        self != Page::Permissions || dove_os::privacy::supported()
    }
}

/// A default or a choice's value, in a form a `const` can hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Def {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(&'static str),
    Strs(&'static [&'static str]),
}

impl Def {
    /// As JSON.
    pub fn value(self) -> Value {
        match self {
            Def::Null => Value::Null,
            Def::Bool(on) => Value::Bool(on),
            Def::Int(n) => Value::from(n),
            Def::Float(n) => Value::from(n),
            Def::Str(text) => Value::from(text),
            Def::Strs(items) => Value::from(items.to_vec()),
        }
    }

    /// Whether `value` is this one (numbers compare by value: 1 and 1.0
    /// are the same choice).
    pub fn matches(self, value: &Value) -> bool {
        match (self, value) {
            (Def::Int(_) | Def::Float(_), Value::Number(n)) => n.as_f64() == self.value().as_f64(),
            _ => self.value() == *value,
        }
    }
}

/// What a risky choice asks before it is made ("Let agents delete files
/// without asking?").
#[derive(Debug, PartialEq)]
pub struct Confirm {
    pub title: &'static str,
    pub body: &'static str,
    /// The confirming button's label ("Allow").
    pub button: &'static str,
}

/// The hue of a choice's icon (the kit maps it to a token).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Green,
    Yellow,
    Red,
    /// The secondary text's grey (Settings › Binary analysis's choices).
    Muted,
}

/// One choice of a select or a segmented control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choice {
    pub value: Def,
    pub label: &'static str,
    /// What it means, under the label in the open list.
    pub description: &'static str,
    pub confirm: Option<&'static Confirm>,
    /// The icon before its label, in the select and the list.
    pub icon: Option<(IconName, Hue)>,
    /// Muted words after the label in the select's face ("/bin/zsh").
    pub detail: &'static str,
}

impl Choice {
    pub const fn new(value: Def, label: &'static str) -> Self {
        Self { value, label, description: "", confirm: None, icon: None, detail: "" }
    }

    pub const fn detail(mut self, detail: &'static str) -> Self {
        self.detail = detail;
        self
    }

    pub const fn desc(mut self, description: &'static str) -> Self {
        self.description = description;
        self
    }

    /// Ask `confirm` before this choice is made.
    pub const fn confirm(mut self, confirm: &'static Confirm) -> Self {
        self.confirm = Some(confirm);
        self
    }

    pub const fn icon(mut self, icon: IconName, hue: Hue) -> Self {
        self.icon = Some((icon, hue));
        self
    }
}

/// Draws a custom control or block.
pub type Render = fn(&RowCx, &mut Window, &mut App) -> AnyElement;

/// How a setting is edited.
#[derive(Clone, Copy)]
pub enum Control {
    Toggle,
    /// A dropdown of described choices.
    Select(&'static [Choice]),
    Segmented(&'static [Choice]),
    /// A stepper with a unit; a typed value outside `min..=max` is refused
    /// inline and the old one stays.
    Number {
        min: f64,
        max: f64,
        step: f64,
        unit: &'static str,
    },
    /// A list of strings, each with ×, and Add (its field's placeholder).
    Chips {
        add: &'static str,
    },
    Text {
        placeholder: &'static str,
    },
    /// The page's own control in the standard row.
    Custom(Render),
    /// The page's own element in place of the whole row.
    Block(Render),
    /// The page's own element in place of its section's title row (the
    /// label is for search only).
    Header(Render),
    /// A muted line under its section's card (declared last in it).
    Note(&'static str),
    /// A note whose words depend on the app (None: no note).
    NoteWith(fn(&App) -> Option<String>),
}

/// One setting.
#[derive(Clone, Copy)]
pub struct Setting {
    pub id: &'static str,
    pub page: Page,
    pub section: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// More words search finds it by.
    pub words: &'static str,
    pub default: Def,
    pub control: Control,
    /// Whether a project's `.dove/settings.json` may set it.
    pub project: bool,
    /// Whether it takes effect only after dove restarts, and what the
    /// restart does ("switch the language"; empty: "apply the change").
    pub restart: Option<&'static str>,
    /// For a list a project may set: the project's items are added to the
    /// user's instead of replacing them.
    pub adds: bool,
    /// Where an older dove kept it in settings.json (a JSON pointer), read
    /// while the dotted key is missing.
    pub legacy: Option<&'static str>,
    /// Run after every write of it.
    pub on_change: Option<fn(&mut App)>,
    /// Shown only when this says so (a platform check).
    pub when: Option<fn(&App) -> bool>,
    /// The project marker's text while the project sets no value of its
    /// own ("from .editorconfig"); None: no marker.
    pub marker: Option<fn(&RowCx) -> Option<String>>,
    /// Drawn under the description while it gives something: what the
    /// value doesn't cover (the daily limit's models without a price).
    pub below: Option<fn(&RowCx, &mut App) -> Option<AnyElement>>,
    /// Draws the row in a project's scope instead of the kit's.
    pub project_row: Option<Render>,
    /// An icon before the label (the Agents page's permissions).
    pub icon: Option<IconName>,
}

impl Setting {
    pub const fn new(id: &'static str, page: Page, section: &'static str, label: &'static str, default: Def, control: Control) -> Self {
        Self {
            id,
            page,
            section,
            label,
            description: "",
            words: "",
            default,
            control,
            project: false,
            restart: None,
            adds: false,
            legacy: None,
            on_change: None,
            when: None,
            marker: None,
            below: None,
            project_row: None,
            icon: None,
        }
    }

    pub const fn desc(mut self, description: &'static str) -> Self {
        self.description = description;
        self
    }

    pub const fn words(mut self, words: &'static str) -> Self {
        self.words = words;
        self
    }

    pub const fn project(mut self) -> Self {
        self.project = true;
        self
    }

    pub const fn restart(mut self) -> Self {
        self.restart = Some("");
        self
    }

    /// A project's list adds to the user's.
    pub const fn adds(mut self) -> Self {
        self.adds = true;
        self
    }

    pub const fn legacy(mut self, pointer: &'static str) -> Self {
        self.legacy = Some(pointer);
        self
    }

    pub const fn on_change(mut self, run: fn(&mut App)) -> Self {
        self.on_change = Some(run);
        self
    }

    pub const fn when(mut self, shown: fn(&App) -> bool) -> Self {
        self.when = Some(shown);
        self
    }

    pub const fn below(mut self, below: fn(&RowCx, &mut App) -> Option<AnyElement>) -> Self {
        self.below = Some(below);
        self
    }

    pub const fn marker(mut self, marker: fn(&RowCx) -> Option<String>) -> Self {
        self.marker = Some(marker);
        self
    }

    pub const fn project_row(mut self, render: Render) -> Self {
        self.project_row = Some(render);
        self
    }

    pub const fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Whether it is a value at all (custom blocks and custom controls
    /// with no default keep their state elsewhere).
    pub fn has_value(&self) -> bool {
        !matches!(self.control, Control::Block(_) | Control::Header(_) | Control::Note(_) | Control::NoteWith(_))
            && self.default != Def::Null
    }

    /// Whether it shows in this app.
    pub fn shown(&self, cx: &App) -> bool {
        self.when.is_none_or(|shown| shown(cx))
    }

    /// The label of the choice `value` is, for selects and segmented
    /// controls.
    pub fn choice_label(&self, value: &Value) -> Option<&'static str> {
        match self.control {
            Control::Select(choices) | Control::Segmented(choices) => {
                choices.iter().find(|choice| choice.value.matches(value)).map(|choice| choice.label)
            }
            _ => None,
        }
    }

    /// The value as a few words ("300 ms", "On", "Reopen the last
    /// projects"), for the project markers and the Projects page.
    pub fn describe(&self, value: &Value) -> String {
        if let Some(label) = self.choice_label(value) {
            return label.to_string();
        }
        match (self.control, value) {
            (_, Value::Bool(on)) => if *on { "On" } else { "Off" }.to_string(),
            // As the stepper writes it: "10,000", "1,500 ms".
            (Control::Number { unit, .. }, Value::Number(n)) => {
                let n = n.as_f64().map_or_else(|| n.to_string(), grouped);
                if unit.is_empty() { n } else { format!("{n} {unit}") }
            }
            (_, Value::Number(n)) => number(n),
            (_, Value::String(text)) => text.clone(),
            (_, Value::Array(items)) if items.is_empty() => "none".to_string(),
            (_, Value::Array(items)) => {
                items.iter().map(|item| item.as_str().map_or_else(|| item.to_string(), str::to_string)).collect::<Vec<_>>().join(", ")
            }
            (_, value) => value.to_string(),
        }
    }
}

/// A number as people write it: whole numbers without ".0".
fn number(n: &serde_json::Number) -> String {
    match n.as_f64() {
        Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
        _ => n.to_string(),
    }
}

/// A number with thousands separated ("2,000").
pub fn grouped(n: f64) -> String {
    if n.fract() != 0.0 {
        return n.to_string();
    }
    let digits = format!("{}", n.abs() as i64);
    let mut out = String::new();
    for (ix, ch) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0.0 { format!("-{out}") } else { out }
}

/// One page: its navigation entry and header, and its settings.
pub struct PageDef {
    pub id: Page,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub icon: IconName,
    pub settings: &'static [Setting],
}

/// Every page's declaration, in the navigation's order.
pub fn pages() -> &'static [&'static PageDef] {
    crate::pages::settings::PAGES
}

/// Every setting of every page.
pub fn all() -> impl Iterator<Item = &'static Setting> {
    pages().iter().flat_map(|page| page.settings.iter())
}

static BY_ID: LazyLock<HashMap<&'static str, &'static Setting>> = LazyLock::new(|| all().map(|setting| (setting.id, setting)).collect());

/// The setting `id`.
pub fn find(id: &str) -> Option<&'static Setting> {
    BY_ID.get(id).copied()
}

/// The sections of `settings` in order of first appearance, each with its
/// settings in declaration order.
pub fn sections<'a>(settings: impl IntoIterator<Item = &'a Setting>) -> Vec<(&'static str, Vec<&'a Setting>)> {
    let mut sections: Vec<(&'static str, Vec<&'a Setting>)> = Vec::new();
    for setting in settings {
        match sections.iter_mut().find(|(title, _)| *title == setting.section) {
            Some((_, rows)) => rows.push(setting),
            None => sections.push((setting.section, vec![setting])),
        }
    }
    sections
}

/// Whether `setting` (on page `page_title`) matches every word of `query`,
/// case-insensitively, in its label, description, words, section or page.
pub fn matches(setting: &Setting, page_title: &str, query: &str) -> bool {
    let haystack = format!("{} {} {} {} {} {}", setting.label, setting.description, setting.words, setting.section, page_title, setting.id)
        .to_lowercase();
    let mut words = query.split_whitespace().peekable();
    words.peek().is_some() && words.all(|word| haystack.contains(&word.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn ids_are_unique_dotted_and_defaults_fit_their_controls() {
        let mut seen = std::collections::HashSet::new();
        for setting in all() {
            assert!(seen.insert(setting.id), "{} is declared twice", setting.id);
            assert!(setting.id.contains('.'), "{} needs a dot (settings.json keeps dotted ids)", setting.id);
            match setting.control {
                Control::Toggle => assert!(matches!(setting.default, Def::Bool(_)), "{}", setting.id),
                Control::Select(choices) | Control::Segmented(choices) => assert!(
                    setting.default == Def::Null || choices.iter().any(|choice| choice.value == setting.default),
                    "{}'s default is none of its choices",
                    setting.id
                ),
                Control::Number { min, max, .. } => {
                    let n = setting.default.value().as_f64().unwrap_or_else(|| panic!("{} is a number", setting.id));
                    assert!((min..=max).contains(&n), "{}'s default is out of range", setting.id);
                }
                Control::Chips { .. } => assert!(matches!(setting.default, Def::Strs(_)), "{}", setting.id),
                _ => {}
            }
            assert_eq!(setting.page.def().id, setting.page);
            assert!(setting.page.def().settings.iter().any(|own| own.id == setting.id), "{} is on another page's list", setting.id);
        }
    }

    #[test]
    fn pages_are_listed_once_in_the_navigations_order() {
        use Page::*;
        let order = [
            General,
            Notifications,
            Permissions,
            Appearance,
            Editor,
            Terminal,
            Ai,
            Agents,
            Spending,
            Tools,
            Binary,
            Git,
            Keys,
            Projects,
            About,
        ];
        assert_eq!(pages().iter().map(|page| page.id).collect::<Vec<_>>(), order.to_vec());
    }

    #[test]
    fn numbers_match_across_int_and_float() {
        assert!(Def::Int(1).matches(&serde_json::json!(1.0)));
        assert!(!Def::Int(1).matches(&serde_json::json!(2)));
        assert!(Def::Str("a").matches(&serde_json::json!("a")));
    }

    #[test]
    fn search_needs_every_word_somewhere() {
        let setting = Setting::new("files.auto_save", Page::General, "Files", "Save automatically", Def::Bool(true), Control::Toggle)
            .words("autosave delay");
        assert!(matches(&setting, "General", "delay"));
        assert!(matches(&setting, "General", "SAVE general"));
        assert!(!matches(&setting, "General", "save tabs"));
        assert!(!matches(&setting, "General", "  "));
    }

    #[test]
    fn values_read_as_the_row_says_them() {
        let stepper =
            Setting::new("a.b", Page::Editor, "", "", Def::Int(300), Control::Number { min: 0., max: 2000., step: 50., unit: "ms" });
        assert_eq!(stepper.describe(&serde_json::json!(300.0)), "300 ms");
        assert_eq!(stepper.describe(&serde_json::json!(1500)), "1,500 ms");
        let lines = Setting::new(
            "a.e",
            Page::Terminal,
            "",
            "",
            Def::Int(10_000),
            Control::Number { min: 100., max: 100_000., step: 1_000., unit: "" },
        );
        assert_eq!(lines.describe(&serde_json::json!(10_000)), "10,000");
        let chips = Setting::new("a.f", Page::Agents, "", "", Def::Strs(&[]), Control::Chips { add: "" });
        assert_eq!(chips.describe(&serde_json::json!([])), "none");
        let toggle = Setting::new("a.c", Page::Editor, "", "", Def::Bool(true), Control::Toggle);
        assert_eq!(toggle.describe(&serde_json::json!(false)), "Off");
        const CHOICES: &[Choice] = &[Choice::new(Def::Str("x"), "Ex")];
        let select = Setting::new("a.d", Page::Editor, "", "", Def::Str("x"), Control::Select(CHOICES));
        assert_eq!(select.describe(&serde_json::json!("x")), "Ex");
    }

    #[test]
    fn sections_keep_first_appearance_order() {
        let a = Setting::new("p.a", Page::General, "One", "", Def::Null, Control::Toggle);
        let b = Setting::new("p.b", Page::General, "Two", "", Def::Null, Control::Toggle);
        let c = Setting::new("p.c", Page::General, "One", "", Def::Null, Control::Toggle);
        let grouped = sections([&a, &b, &c]);
        assert_eq!(grouped.iter().map(|(title, rows)| (*title, rows.len())).collect::<Vec<_>>(), vec![("One", 2), ("Two", 1)]);
    }
}
