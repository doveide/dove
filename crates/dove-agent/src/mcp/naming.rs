//! The names MCP tools get in dove's tool list: `mcp__<server>_<tool>`.
//!
//! Names are persisted indirectly (approval rules, flow report
//! destinations, transcripts), so the shape is stable. Providers accept tool
//! names of at most [`MAX_NAME`] characters from `[a-zA-Z0-9_-]`; a longer
//! name keeps its first characters and ends in a digest of the whole name.

use xxhash_rust::xxh64::xxh64;

/// The longest tool name providers accept.
const MAX_NAME: usize = 64;
/// Base-36 digits of the digest that ends an overlong name.
const DIGEST_DIGITS: usize = 8;

/// How an MCP server is named to people: `ida-pro` and `ida-mcp` are IDA,
/// `github` GitHub, a short name in capitals, else its first letter capital.
pub fn server_title(server: &str) -> String {
    let lower = server.to_ascii_lowercase();
    let base = ["-mcp-server", "_mcp_server", "-mcp", "_mcp", "-server", "_server", "-pro", "_pro"]
        .iter()
        .find_map(|suffix| lower.ends_with(suffix).then(|| &server[..server.len() - suffix.len()]))
        .filter(|base| !base.is_empty())
        .unwrap_or(server);
    match base.to_ascii_lowercase().as_str() {
        "github" => "GitHub".into(),
        short if short.chars().count() <= 3 => base.to_uppercase(),
        _ => {
            let mut chars = base.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

/// How an MCP tool is named to people: `create_issue`, `create-issue`,
/// `create.issue` and `createIssue` read "create issue"; a word with
/// capitals after its first letter keeps them ("list PRs", "get URL").
pub fn tool_words(tool: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut last: Option<char> = None;
    for c in tool.chars() {
        if !c.is_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            last = None;
            continue;
        }
        if c.is_uppercase() && last.is_some_and(|last| last.is_lowercase() || last.is_ascii_digit()) {
            words.push(std::mem::take(&mut word));
        }
        word.push(c);
        last = Some(c);
    }
    if !word.is_empty() {
        words.push(word);
    }
    if words.is_empty() {
        return tool.to_owned();
    }
    let words: Vec<String> =
        words.into_iter().map(|word| if word.chars().skip(1).any(char::is_uppercase) { word } else { word.to_lowercase() }).collect();
    words.join(" ")
}

/// The tool name dove gives `tool` of the MCP server `server`.
///
/// Both parts are lowercased and reduced to `a-z`, `0-9` and single `_`
/// (an empty part becomes `server` or `tool`); a tool part that repeats the
/// server's (`flock` / `flock_status`) drops it. A result longer than
/// 64 characters becomes its first 55 characters, `_`, and 8 base-36 digits
/// of the XXH64 (seed 0) of the full name, modulo 36^8.
pub fn mcp_tool_name(server: &str, tool: &str) -> String {
    let server = part(server, "server");
    let tool = part(tool, "tool");
    let tool = tool.strip_prefix(server.as_str()).and_then(|rest| rest.strip_prefix('_')).unwrap_or(&tool);
    let name = format!("mcp__{server}_{tool}");
    if name.len() <= MAX_NAME {
        return name;
    }
    // Every character is ASCII here, so bytes are characters.
    let keep = MAX_NAME - 1 - DIGEST_DIGITS;
    format!("{}_{}", &name[..keep], digest(&name))
}

/// `text` lowercased, every character outside `a-z0-9_` as `_`, runs of `_`
/// as one, no `_` at either end; `fallback` when nothing is left.
fn part(text: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() { c } else { '_' };
        if c == '_' && (out.is_empty() || out.ends_with('_')) {
            continue;
        }
        out.push(c);
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() { fallback.to_owned() } else { out }
}

/// A server's name as its tools' names carry it.
pub(super) fn server_part(server: &str) -> String {
    part(server, "server")
}

/// [`DIGEST_DIGITS`] base-36 digits of `name`'s XXH64.
fn digest(name: &str) -> String {
    let modulus = 36u64.pow(DIGEST_DIGITS as u32);
    let mut value = xxh64(name.as_bytes(), 0) % modulus;
    let mut digits = [b'0'; DIGEST_DIGITS];
    for slot in digits.iter_mut().rev() {
        *slot = b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize];
        value /= 36;
    }
    String::from_utf8_lossy(&digits).into_owned()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn servers_read_as_names() {
        assert_eq!(server_title("ida"), "IDA");
        assert_eq!(server_title("ida-pro"), "IDA");
        assert_eq!(server_title("ghidra-mcp"), "Ghidra");
        assert_eq!(server_title("github"), "GitHub");
        assert_eq!(server_title("slack"), "Slack");
        assert_eq!(server_title("-pro"), "-pro");
    }

    #[test]
    fn tools_read_as_words() {
        assert_eq!(tool_words("create_issue"), "create issue");
        assert_eq!(tool_words("create-issue"), "create issue");
        assert_eq!(tool_words("createIssue"), "create issue");
        assert_eq!(tool_words("Create_Issue"), "create issue");
        assert_eq!(tool_words("listPRs"), "list PRs");
        assert_eq!(tool_words("get_URL"), "get URL");
        assert_eq!(tool_words("browser.navigate__v2"), "browser navigate v2");
        assert_eq!(tool_words("___"), "___", "nothing to read: as it is");
    }

    #[test]
    fn names() {
        assert_eq!(mcp_tool_name("github", "create_issue"), "mcp__github_create_issue");
        assert_eq!(mcp_tool_name("flock", "flock_status"), "mcp__flock_status");
        assert_eq!(mcp_tool_name("My Server", "Get-Thing.v2"), "mcp__my_server_get_thing_v2");
        assert_eq!(mcp_tool_name("__a  b__", "--x__y--"), "mcp__a_b_x_y");
        assert_eq!(mcp_tool_name("s3", "list2"), "mcp__s3_list2");
        assert_eq!(mcp_tool_name("", "!!"), "mcp__server_tool");
        // The prefix test runs on the cleaned parts.
        assert_eq!(mcp_tool_name("Dove Notes", "dove-notes.append"), "mcp__dove_notes_append");
        // A tool that is only the server's name keeps it.
        assert_eq!(mcp_tool_name("git", "git"), "mcp__git_git");
        // Unicode lowercasing first, then replacement: `Ä` → `ä` → `_`.
        assert_eq!(mcp_tool_name("ÄB", "Straße"), "mcp__b_stra_e");
    }

    #[test]
    fn long_names_end_in_a_digest() {
        let server = "a".repeat(30);
        let one = mcp_tool_name(&server, &format!("{}_one", "t".repeat(40)));
        let two = mcp_tool_name(&server, &format!("{}_two", "t".repeat(40)));
        assert_eq!(one.len(), 64);
        assert_eq!(two.len(), 64);
        assert_ne!(one, two, "names sharing a long prefix stay distinct");
        assert_eq!(one, mcp_tool_name(&server, &format!("{}_one", "t".repeat(40))), "stable");
        assert_eq!(&one[..55], &two[..55]);
        assert_eq!(&one[55..56], "_");
        // Exactly 64 characters is left alone.
        let exact = mcp_tool_name("s", &"x".repeat(64 - "mcp__s_".len()));
        assert_eq!(exact.len(), 64);
        assert!(exact.ends_with('x'));
    }

    #[test]
    fn digest_reference_vectors() {
        // XXH64 with seed 0, modulo 36^8, as 8 base-36 digits.
        assert_eq!(xxh64(b"", 0), 0xef46_db37_51d8_e999);
        assert_eq!(digest(""), base36(0xef46_db37_51d8_e999 % 36u64.pow(8)));
        assert_eq!(digest("abc").len(), 8);
        assert_eq!(digest("mcp__x_y"), digest("mcp__x_y"));
        assert_ne!(digest("mcp__x_y"), digest("mcp__x_z"));
    }

    fn base36(mut value: u64) -> String {
        let mut out = Vec::new();
        for _ in 0..8 {
            out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize]);
            value /= 36;
        }
        out.reverse();
        String::from_utf8(out).unwrap()
    }
}
