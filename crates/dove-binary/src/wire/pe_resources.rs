//! A PE file's resources as the Overview tells them (`read_pe_resources`
//! with `decode`): its version (description and company), string tables,
//! dialogs by title, menus, icons, and its MUI arrangement: a
//! language-neutral file keeps its strings, dialogs and menus in a
//! `<name>.mui` beside it under a language folder (`en-US\editor.exe.mui`),
//! which Zword links when the file is read by path.
//!
//! Resource bytes are observed; the decoded structures are parsed from them.

use serde_json::{Value, json};

use super::common::{BinaryRef, page_number, reply_message};
use super::text;

/// Entries per page (the engine's most).
pub const PAGE: usize = 256;

/// Predefined resource types by number.
const RT_MENU: u64 = 4;
const RT_DIALOG: u64 = 5;
const RT_STRING: u64 = 6;
const RT_GROUP_ICON: u64 = 14;
const RT_VERSION: u64 = 16;

/// Decoded items per entry: the version's strings (about ten) all, a
/// string table's sixteen; an entry reports how many it holds either way.
const ITEMS: usize = 16;

/// `read_pe_resources` arguments: every entry from `offset`, decoded.
pub fn arguments(binary: &BinaryRef, offset: usize) -> Value {
    let mut arguments = json!({"decode": true, "items": ITEMS, "limit": PAGE, "offset": offset});
    binary.insert(&mut arguments);
    arguments
}

/// The MUI file a language-neutral file links to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedMui {
    /// `en-US`.
    pub language: Option<String>,
    /// Its path, as the engine opened it (without `\\?\`).
    pub path: String,
    /// Its checksum matches the file's.
    pub matches: bool,
}

/// What the resources hold, over every page read so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceFacts {
    /// `VS_VERSION_INFO` strings: `FileDescription`, `CompanyName`,
    /// `ProductName`, and the fixed file version.
    pub description: Option<String>,
    pub company: Option<String>,
    pub product: Option<String>,
    pub file_version: Option<String>,
    pub string_tables: usize,
    pub strings: usize,
    /// Each dialog's title (empty for an untitled one).
    pub dialogs: Vec<String>,
    pub menus: usize,
    pub icons: usize,
    /// Language IDs of the entries, first-seen order.
    pub languages: Vec<u32>,
    /// The file keeps its language resources in a `.mui` file.
    pub language_neutral: bool,
    /// Resource types (by number) the `.mui` holds.
    pub mui_types: Vec<u64>,
    pub linked: Vec<LinkedMui>,
    /// Where the next page starts.
    pub next_offset: Option<usize>,
}

fn label(value: &Value) -> Option<String> {
    value.as_str().filter(|text| !text.is_empty()).map(text::label)
}

/// A resource type as a number, from its number or its predefined name.
fn type_number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| match value.as_str()? {
        "RT_MENU" => Some(RT_MENU),
        "RT_DIALOG" => Some(RT_DIALOG),
        "RT_STRING" => Some(RT_STRING),
        "RT_GROUP_ICON" => Some(RT_GROUP_ICON),
        "RT_VERSION" => Some(RT_VERSION),
        _ => None,
    })
}

impl ResourceFacts {
    /// Add one `read_pe_resources` page to what is known.
    pub fn receive(&mut self, reply: &Value) -> Result<(), String> {
        let entries = reply["entries"].as_array().ok_or_else(|| reply_message(reply, "The reply has no resources."))?;
        for entry in entries {
            if let Some(language) = entry["language"].as_u64().and_then(|language| u32::try_from(language).ok())
                && !self.languages.contains(&language)
            {
                self.languages.push(language);
            }
            let decoded = &entry["decoded"];
            match type_number(&entry["type"]) {
                Some(RT_VERSION) => self.version(decoded),
                Some(RT_STRING) => {
                    self.string_tables += 1;
                    self.strings += decoded["items_seen"].as_u64().unwrap_or(0) as usize;
                }
                Some(RT_DIALOG) => self.dialogs.push(decoded["title"].as_str().map(text::label).unwrap_or_default()),
                Some(RT_MENU) => self.menus += 1,
                Some(RT_GROUP_ICON) => self.icons += 1,
                _ => {}
            }
        }
        let mui = &reply["mui"];
        if mui.is_object() {
            self.language_neutral = mui["file_type_name"] == "language_neutral_main";
            self.mui_types = mui["mui_id_types"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
        }
        for link in reply["linkage"].as_array().into_iter().flatten() {
            let Some(path) = link["path"].as_str() else {
                continue;
            };
            let path = text::label(path.strip_prefix(r"\\?\").unwrap_or(path));
            if self.linked.iter().any(|linked| linked.path == path) {
                continue;
            }
            self.linked.push(LinkedMui {
                language: label(&link["language"]),
                path,
                matches: link["checksum_matches"].as_bool().unwrap_or(false),
            });
        }
        self.next_offset = page_number(&reply["next_offset"]);
        Ok(())
    }

    fn version(&mut self, decoded: &Value) {
        for item in decoded["strings"].as_array().into_iter().flatten() {
            let value = label(&item["value"]);
            match item["key"].as_str() {
                Some("FileDescription") => self.description = self.description.take().or(value),
                Some("CompanyName") => self.company = self.company.take().or(value),
                Some("ProductName") => self.product = self.product.take().or(value),
                _ => {}
            }
        }
        self.file_version = self.file_version.take().or_else(|| label(&decoded["fixed"]["file_version"]));
    }

    /// The language resources of the linked `.mui` (read by its path): its
    /// strings, dialogs and menus, and the version it states when the file
    /// states none.
    pub fn merge_mui(&mut self, mui: &ResourceFacts) {
        self.string_tables += mui.string_tables;
        self.strings += mui.strings;
        self.dialogs.extend(mui.dialogs.iter().cloned());
        self.menus += mui.menus;
        self.description = self.description.take().or_else(|| mui.description.clone());
        self.company = self.company.take().or_else(|| mui.company.clone());
        self.product = self.product.take().or_else(|| mui.product.clone());
    }

    /// `Example Editor · Example Corp`: the description and the company.
    pub fn version_label(&self) -> Option<String> {
        let name = self.description.clone().or_else(|| self.product.clone()).or_else(|| self.file_version.clone());
        match (name, self.company.clone()) {
            (Some(name), Some(company)) => Some(format!("{name} · {company}")),
            (one, other) => one.or(other),
        }
    }

    /// The `.mui` holds resources of type `kind` that this file lacks.
    pub fn in_mui(&self, kind: u64) -> bool {
        self.language_neutral && self.mui_types.contains(&kind)
    }

    pub fn strings_in_mui(&self) -> bool {
        self.in_mui(RT_STRING)
    }

    pub fn dialogs_in_mui(&self) -> bool {
        self.in_mui(RT_DIALOG)
    }

    pub fn menus_in_mui(&self) -> bool {
        self.in_mui(RT_MENU)
    }

    /// The linked `.mui` to read, the one whose checksum matches first.
    pub fn mui_to_read(&self) -> Option<&LinkedMui> {
        self.linked.iter().find(|linked| linked.matches).or(self.linked.first())
    }

    /// Dialog titles as one line: `Font, Go To, Page Setup` (the `&` of an
    /// access key dropped, untitled and repeated ones left out).
    pub fn dialog_titles(&self) -> String {
        let mut titles: Vec<String> = Vec::new();
        for title in &self.dialogs {
            let title = access_key_free(title);
            if !title.is_empty() && !titles.contains(&title) {
                titles.push(title);
            }
        }
        titles.join(", ")
    }
}

/// `Fi&nd` → `Find`; `&&` stays one `&`.
fn access_key_free(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut chars = title.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_owned()
}

/// A Windows language ID as its tag: `1033` → `en-US`; others as
/// `0x0409`-style numbers.
pub fn language_tag(id: u32) -> String {
    let tag = match id {
        0 => "neutral",
        1025 => "ar-SA",
        1028 => "zh-TW",
        1029 => "cs-CZ",
        1030 => "da-DK",
        1031 => "de-DE",
        1032 => "el-GR",
        1033 => "en-US",
        1035 => "fi-FI",
        1036 => "fr-FR",
        1037 => "he-IL",
        1038 => "hu-HU",
        1040 => "it-IT",
        1041 => "ja-JP",
        1042 => "ko-KR",
        1043 => "nl-NL",
        1044 => "nb-NO",
        1045 => "pl-PL",
        1046 => "pt-BR",
        1049 => "ru-RU",
        1053 => "sv-SE",
        1055 => "tr-TR",
        1058 => "uk-UA",
        2052 => "zh-CN",
        2057 => "en-GB",
        2070 => "pt-PT",
        3082 => "es-ES",
        _ => return format!("0x{id:04x}"),
    };
    tag.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic reply in the engine's shape: a language-neutral file with
    /// its version, icons and the MUI configuration, linked to its en-US
    /// `.mui`.
    fn neutral() -> Value {
        json!({
            "counts": {"MUI": 1, "RT_GROUP_ICON": 4, "RT_ICON": 22, "RT_MANIFEST": 1, "RT_VERSION": 1},
            "entries": [
                {"type": 3, "language": 1033, "decoded": {"kind": "icon"}},
                {"type": 14, "language": 1033, "decoded": {"kind": "group_icon", "items_seen": 8}},
                {"type": 14, "language": 1033, "decoded": {"kind": "group_icon", "items_seen": 3}},
                {"type": 16, "language": 1033, "decoded": {
                    "kind": "version",
                    "fixed": {"file_version": "1.2.3.4"},
                    "strings": [
                        {"key": "CompanyName", "table": "040904B0", "value": "Example Corp"},
                        {"key": "FileDescription", "table": "040904B0", "value": "Example Editor"},
                        {"key": "ProductName", "table": "040904B0", "value": "Example Suite"}
                    ]
                }},
                {"type": "MUI", "language": 1033, "decoded": {"kind": "mui"}}
            ],
            "linkage": [{
                "checksum_matches": true,
                "file_type": 18,
                "language": "en-US",
                "path": "\\\\?\\C:\\project\\en-US\\editor.exe.mui"
            }],
            "mui": {"file_type_name": "language_neutral_main", "mui_id_types": [4, 5, 6, 9, 16], "ultimate_fallback_language": "en-US"},
            "next_offset": null,
            "state": "complete"
        })
    }

    /// A synthetic reply for its `.mui`: string tables, dialogs, a menu.
    fn language_mui() -> Value {
        json!({
            "entries": [
                {"type": 4, "language": 1033, "decoded": {"kind": "menu"}},
                {"type": 5, "language": 1033, "decoded": {"kind": "dialog", "title": "Editor"}},
                {"type": 5, "language": 1033, "decoded": {"kind": "dialog", "title": "Print"}},
                {"type": 5, "language": 1033, "decoded": {"kind": "dialog", "title": "Go To"}},
                {"type": 5, "language": 1033, "decoded": {"kind": "dialog", "title": ""}},
                {"type": 5, "language": 1033, "decoded": {"kind": "dialog", "title": "Fi&nd"}},
                {"type": 6, "language": 1033, "decoded": {"kind": "string_table", "items_seen": 15}},
                {"type": 6, "language": 1033, "decoded": {"kind": "string_table", "items_seen": 16}}
            ],
            "mui": {"file_type_name": "language_specific_mui", "mui_id_types": []},
            "next_offset": null
        })
    }

    #[test]
    fn a_language_neutral_file_reads_its_version_and_points_at_its_mui() {
        let mut facts = ResourceFacts::default();
        facts.receive(&neutral()).unwrap();
        assert_eq!(facts.version_label().as_deref(), Some("Example Editor · Example Corp"));
        assert_eq!((facts.icons, facts.strings, facts.menus), (2, 0, 0));
        assert!(facts.language_neutral && facts.strings_in_mui() && facts.dialogs_in_mui() && facts.menus_in_mui());
        let mui = facts.mui_to_read().unwrap();
        assert_eq!((mui.language.as_deref(), mui.path.as_str(), mui.matches), (Some("en-US"), r"C:\project\en-US\editor.exe.mui", true));
        assert_eq!(facts.languages, vec![1033]);
        assert_eq!(facts.next_offset, None);
    }

    #[test]
    fn the_mui_brings_the_strings_dialogs_and_menus() {
        let mut facts = ResourceFacts::default();
        facts.receive(&neutral()).unwrap();
        let mut mui = ResourceFacts::default();
        mui.receive(&language_mui()).unwrap();
        assert!(!mui.language_neutral);
        facts.merge_mui(&mui);
        assert_eq!((facts.string_tables, facts.strings, facts.menus, facts.dialogs.len()), (2, 31, 1, 5));
        assert_eq!(facts.dialog_titles(), "Editor, Print, Go To, Find");
    }

    #[test]
    fn a_failed_reply_is_an_error() {
        let mut facts = ResourceFacts::default();
        assert_eq!(facts.receive(&json!({"status": "failed", "message": "not a PE file"})), Err("not a PE file".to_owned()));
    }

    #[test]
    fn titles_and_languages_read_plainly() {
        assert_eq!(access_key_free("Save &As && Close"), "Save As & Close");
        assert_eq!(language_tag(1033), "en-US");
        assert_eq!(language_tag(0x0c0a), "es-ES");
        assert_eq!(language_tag(0x0481), "0x0481");
    }
}
