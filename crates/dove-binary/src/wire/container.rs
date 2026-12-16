//! What a container holds and how one member opens: the member list of a
//! ZIP package (APK, JAR, IPA, IPSW) or a disc image (`inspect_artifact`),
//! and a member made a binary of its own (`materialize_member`).
//!
//! Members are observed: names, sizes and indexes come from the
//! container's own directory.

use serde_json::{Value, json};

use super::common::{Status, page_number, reply_message};
use super::text;

/// Members per `inspect_artifact` page (the engine's most).
pub const MEMBER_PAGE: usize = 64;

/// The arguments for the member page at `offset`, optionally only names
/// containing `name_contains`.
pub fn members_arguments(binary_id: &str, offset: usize, name_contains: Option<&str>) -> Value {
    let mut arguments = json!({"binary_id": binary_id, "offset": offset, "limit": MEMBER_PAGE});
    if let Some(name) = name_contains {
        arguments["name_contains"] = json!(name);
    }
    arguments
}

/// One member of a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The index `materialize_member` takes.
    pub index: usize,
    /// Its path in the container, `/`-separated, as a label.
    pub name: String,
    pub size: u64,
    pub compressed_size: Option<u64>,
    pub is_directory: bool,
}

impl Member {
    /// The last part of the path.
    pub fn file_name(&self) -> &str {
        self.name.trim_end_matches('/').rsplit('/').next().unwrap_or(&self.name)
    }

    /// The folder it is in (`lib/arm64-v8a`), empty at the top.
    pub fn folder(&self) -> &str {
        let name = self.name.trim_end_matches('/');
        name.rfind('/').map_or("", |at| &name[..at])
    }
}

/// What a PlayStation 2 disc boots, as its SYSTEM.CNF declares it
/// (`iso9660.ps2_boot`): members by index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ps2Boot {
    pub system_cnf: usize,
    /// The program the BOOT2 line names, when the disc holds it.
    pub target: Option<usize>,
}

impl Ps2Boot {
    fn parse(boot: &Value) -> Option<Ps2Boot> {
        let system_cnf = page_number(&boot["system_cnf"]["index"])?;
        let target = (boot["status"] == "resolved").then(|| page_number(&boot["target"]["index"])).flatten();
        Some(Ps2Boot { system_cnf, target })
    }
}

/// One page of members.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MemberPage {
    /// `zip`, `iso9660`, …: the container's kind.
    pub kind: String,
    pub members: Vec<Member>,
    pub total: usize,
    pub next_offset: Option<usize>,
    /// The container file's size.
    pub size: Option<u64>,
    /// A PlayStation 2 disc's boot.
    pub ps2_boot: Option<Ps2Boot>,
}

impl MemberPage {
    pub fn parse(reply: &Value) -> Result<MemberPage, String> {
        let observed = &reply["observed"];
        if !observed.is_object() {
            return Err(reply_message(reply, "The engine did not list this file's contents."));
        }
        // A ZIP's list is `archive`; a disc's, a PKG's and an ar archive's
        // have the same rows under their own key.
        let list = ["archive", "disc", "iso9660", "xdvdfs", "pkg", "members"]
            .iter()
            .map(|key| &observed[*key])
            .find(|list| list["entries"].is_array() || list["members"].is_array());
        let Some(list) = list else {
            return Ok(MemberPage {
                kind: text::label(observed["kind"].as_str().unwrap_or_default()),
                size: observed["size"].as_u64(),
                ..MemberPage::default()
            });
        };
        let rows = list["entries"].as_array().or(list["members"].as_array()).cloned().unwrap_or_default();
        // A disc's paths are absolute, its files' names versioned
        // (`/SYSTEM.CNF;1`): shown as the disc's own software names them.
        let disc = !observed["iso9660"].is_null() || !observed["xdvdfs"].is_null();
        let members = rows
            .iter()
            .filter_map(|row| {
                let name = row["name"].as_str().or(row["path"].as_str())?;
                let name = if disc { disc_name(name) } else { name };
                Some(Member {
                    index: page_number(&row["index"])?,
                    name: text::label(name),
                    size: row["size"].as_u64().unwrap_or(0),
                    compressed_size: row["compressed_size"].as_u64(),
                    is_directory: row["is_directory"].as_bool().unwrap_or(false),
                })
            })
            .collect::<Vec<_>>();
        let total = page_number(&list["total_entries"]).or(page_number(&list["total"])).unwrap_or(members.len());
        Ok(MemberPage {
            kind: text::label(observed["kind"].as_str().unwrap_or_default()),
            members,
            total,
            next_offset: page_number(&list["next_offset"]),
            size: observed["size"].as_u64(),
            ps2_boot: Ps2Boot::parse(&list["ps2_boot"]),
        })
    }
}

/// A disc path without its leading `/` and its file version (`;1`).
fn disc_name(path: &str) -> &str {
    let path = path.trim_start_matches('/');
    match path.rsplit_once(';') {
        Some((name, version)) if !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => path,
    }
}

/// The arguments of `decode_ps_tim` / `decode_ps_vag`: the record at the
/// start of stored binary `binary_id` (a member made a binary).
pub fn decode_arguments(binary_id: &str) -> Value {
    json!({"binary_id": binary_id, "offset": 0})
}

/// A texture or a sound decoded into a picture or audio of its own: the
/// stored PNG or WAV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub binary_id: String,
    /// `image/png`, `audio/wav`.
    pub media_type: String,
}

impl Decoded {
    pub fn parse(reply: &Value) -> Result<Decoded, String> {
        let id = reply["binary_id"].as_str().filter(|id| super::common::valid_binary_id(id));
        match id {
            Some(id) if reply["status"] == "complete" => {
                Ok(Decoded { binary_id: id.to_owned(), media_type: reply["media_type"].as_str().unwrap_or_default().to_owned() })
            }
            _ => Err(reply_message(reply, "The engine could not decode this file.")),
        }
    }

    /// The file extension its media type takes.
    pub fn extension(&self) -> &'static str {
        match self.media_type.as_str() {
            "image/png" => "png",
            "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
            _ => "bin",
        }
    }
}

/// The arguments of `materialize_member`.
pub fn materialize_arguments(binary_id: &str, index: usize) -> Value {
    json!({"binary_id": binary_id, "index": index})
}

/// A member made a binary of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Materialized {
    pub binary_id: String,
    /// What the engine recognised it as: `dex`, `elf`, `macho`, `img4`,
    /// `unknown`…
    pub kind: String,
    pub size: u64,
    pub name: Option<String>,
    pub index: Option<usize>,
}

impl Materialized {
    pub fn parse(reply: &Value) -> Result<Materialized, String> {
        let status = Status::parse(&reply["status"]);
        let id = reply["binary_id"].as_str().filter(|id| super::common::valid_binary_id(id));
        match id {
            Some(id) if status.has_answer() => Ok(Materialized {
                binary_id: id.to_owned(),
                kind: text::label(reply["kind"].as_str().unwrap_or("unknown")),
                size: reply["size"].as_u64().unwrap_or(0),
                name: reply["zip_member"]["name"].as_str().or(reply["member"]["name"].as_str()).map(text::label),
                index: page_number(&reply["index"]),
            }),
            _ => Err(reply_message(reply, "The engine could not open this part of the file.")),
        }
    }
}

/// The arguments for a stored binary's bytes from file offset `offset`
/// (`read_artifact_bytes`, 4 KiB at most a page).
pub fn bytes_arguments(binary_id: &str, offset: usize) -> Value {
    json!({"binary_id": binary_id, "offset": offset, "length": 4096})
}

/// A page of bytes, and whether more follow.
pub fn parse_bytes(reply: &Value) -> Result<(Vec<u8>, bool), String> {
    use base64::Engine as _;
    let data = reply["data_base64"].as_str().ok_or_else(|| reply_message(reply, "The engine could not read the file's bytes."))?;
    let bytes =
        base64::engine::general_purpose::STANDARD.decode(data).map_err(|error| format!("The engine sent unreadable bytes: {error}."))?;
    let more = !reply["next_offset"].is_null() && !bytes.is_empty();
    Ok((bytes, more))
}

/// `4,210`: a count with thousands separators.
pub fn count_label(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_apks_members_read_from_its_zip_directory() {
        // `inspect_artifact` of a real APK (org.xapek.andiodine 1.7), cut.
        let reply = json!({"binary_id": "fd1d6320de402ca2d7b67fe18856cc1287ffd917bb389ef7b13437243dd4e288", "observed": {"archive": {"entries": [
            {"compressed_size": 20973, "index": 2, "is_directory": false, "name": "classes.dex", "size": 47548},
            {"compressed_size": 67544, "index": 3, "is_directory": false, "name": "lib/arm64-v8a/libiodine-client.so", "size": 67544},
            {"compressed_size": 0, "index": 4, "is_directory": true, "name": "res/"},
        ], "has_more": false, "next_offset": null, "offset": 0, "total_entries": 35}, "kind": "zip", "size": 383112}, "status": "complete"});
        let page = MemberPage::parse(&reply).unwrap();
        assert_eq!((page.kind.as_str(), page.total, page.next_offset, page.size), ("zip", 35, None, Some(383112)));
        assert_eq!(page.members[1].file_name(), "libiodine-client.so");
        assert_eq!(page.members[1].folder(), "lib/arm64-v8a");
        assert_eq!(page.members[0].folder(), "");
        assert!(page.members[2].is_directory);
        assert_eq!(page.members[2].file_name(), "res");
        assert!(MemberPage::parse(&json!({"status": "failed", "message": "no"})).is_err());
    }

    #[test]
    fn a_ps2_discs_files_read_by_name_with_what_it_boots() {
        // `inspect_artifact` of our own disc (assets of the design audit), cut.
        let reply = json!({"binary_id": "1d1d6320de402ca2d7b67fe18856cc1287ffd917bb389ef7b13437243dd4e288", "observed": {"iso9660": {
            "entries": [
                {"index": 0, "path": "/SLUS_201.44;1", "size": 432, "is_directory": false},
                {"index": 1, "path": "/SND00.VAG;1", "size": 560, "is_directory": false},
                {"index": 2, "path": "/SYSTEM.CNF;1", "size": 56, "is_directory": false},
                {"index": 3, "path": "/DATA", "size": 2048, "is_directory": true},
            ],
            "next_offset": null, "total_entries": 4,
            "ps2_boot": {"status": "resolved", "system_cnf": {"index": 2, "path": "/SYSTEM.CNF;1"}, "target": {"index": 0, "path": "/SLUS_201.44;1"}},
        }, "kind": "iso9660", "size": 1019904}, "status": "complete"});
        let page = MemberPage::parse(&reply).unwrap();
        let names: Vec<&str> = page.members.iter().map(|member| member.name.as_str()).collect();
        assert_eq!(names, ["SLUS_201.44", "SND00.VAG", "SYSTEM.CNF", "DATA"]);
        assert_eq!(page.members[0].folder(), "");
        assert_eq!(page.ps2_boot, Some(Ps2Boot { system_cnf: 2, target: Some(0) }));
        // BOOT2 names a file the disc doesn't hold: SYSTEM.CNF alone.
        let mut unresolved = reply.clone();
        unresolved["observed"]["iso9660"]["ps2_boot"]["status"] = json!("unresolved");
        assert_eq!(MemberPage::parse(&unresolved).unwrap().ps2_boot, Some(Ps2Boot { system_cnf: 2, target: None }));
        assert_eq!(disc_name("/DIR/FILE.TXT;12"), "DIR/FILE.TXT");
        assert_eq!(disc_name("/NAME;"), "NAME;", "a version is digits");
    }

    #[test]
    fn a_decoded_texture_is_a_png_of_its_own() {
        let reply = json!({"binary_id": "2d1d6320de402ca2d7b67fe18856cc1287ffd917bb389ef7b13437243dd4e288", "media_type": "image/png",
            "parent_binary_id": "3d1d6320de402ca2d7b67fe18856cc1287ffd917bb389ef7b13437243dd4e288", "status": "complete", "size": 120});
        let decoded = Decoded::parse(&reply).unwrap();
        assert_eq!(decoded.extension(), "png");
        assert!(Decoded::parse(&json!({"status": "unsupported", "message": "TIM pixel mode is unsupported"})).is_err());
    }

    #[test]
    fn a_materialized_member_is_a_binary() {
        let reply = json!({"binary_id": "5787d472b339515b6623f4572e8c697849babe056c151e4f1fb7597f427b581a", "index": 2, "kind": "dex",
            "size": 47548, "status": "complete", "zip_member": {"name": "classes.dex"}});
        let member = Materialized::parse(&reply).unwrap();
        assert_eq!((member.kind.as_str(), member.size, member.name.as_deref(), member.index), ("dex", 47548, Some("classes.dex"), Some(2)));
        assert!(Materialized::parse(&json!({"status": "failed", "message": "too big"})).is_err());
    }

    #[test]
    fn counts_read_as_the_design_writes_them() {
        assert_eq!(count_label(4210), "4,210");
        assert_eq!(count_label(558), "558");
        assert_eq!(count_label(1_234_567), "1,234,567");
    }

    #[test]
    fn bytes_pages_decode_and_say_when_they_end() {
        let (bytes, more) =
            parse_bytes(&json!({"byte_count": 3, "data_base64": "AwAIAA==", "next_offset": 4, "status": "complete"})).unwrap();
        assert_eq!((bytes, more), (vec![3, 0, 8, 0], true));
        let (_, more) = parse_bytes(&json!({"data_base64": "", "next_offset": null})).unwrap();
        assert!(!more);
        assert!(parse_bytes(&json!({"status": "failed", "message": "gone"})).is_err());
    }
}
