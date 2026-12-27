//! The session's scratch folder, `<system temp>/dove/<session>`.
//!
//! The commands the session runs (bash, services) get it as `TMPDIR`, `TMP`
//! and `TEMP`; the file tools read a path starting with one of those
//! variables as below it. On Windows it is also what `/tmp` means: to the
//! file tools, which would otherwise read it as `C:\tmp`, and to Git Bash,
//! whose own `/tmp` is one folder every program of the user shares (its
//! mount table is shared by all of the user's MSYS processes, so it can't be
//! pointed elsewhere per session): `/tmp` paths in a command line are
//! rewritten before Git Bash sees them. The folder is made by the first
//! command and removed when the session closes. Writing in it is in scope
//! for the guards and needs no approval.

use std::{
    borrow::Cow,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use super::util;

/// Characters that may come right before a `/tmp` that starts a path: a
/// word's start in shell syntax, or an assignment (`--out=/tmp/x`).
const BEFORE: &[u8] = b" \t\r\n'\"=<>(;|&`{,";
/// Characters that may come right after it: the path goes on, or ends.
const AFTER: &[u8] = b"/ \t\r\n'\";|&)<>`},:";

#[derive(Debug)]
pub struct Scratch {
    dir: PathBuf,
    /// `dir` with forward slashes, as it is written into Git Bash lines.
    slashed: String,
    /// `/dove/<session>`: how Git Bash names the folder below its own
    /// `/tmp` (the user's temp folder, where the folder lives), so a path it
    /// printed (`pwd`) maps back to the folder like `/tmp` itself.
    below_tmp: String,
}

impl Scratch {
    /// The folder for session `name` under `temp` (the system's temp
    /// folder); nothing is made yet. Unsafe session names are hashed to a
    /// safe single segment so the folder never escapes `temp/dove`.
    pub fn new(temp: &Path, name: &str) -> Self {
        let safe = util::safe_session_dir_name(name);
        let dir = temp.join("dove").join(&*safe);
        Self { slashed: util::slash(&dir), below_tmp: format!("/dove/{safe}"), dir }
    }

    /// The folder for session `name` under the system's temp folder.
    pub fn for_session(name: &str) -> Self {
        Self::new(&std::env::temp_dir(), name)
    }

    /// An isolated ephemeral folder beside session `name` under `temp`, used
    /// when another live process already owns `name`'s session lock so closing
    /// this process removes only its own scratch folder.
    pub fn ephemeral_beside(temp: &Path, name: &str) -> Self {
        Self::new(temp, &format!("{name}-elsewhere-{}", uuid::Uuid::now_v7()))
    }

    /// An isolated ephemeral folder beside session `name` under the system's
    /// temp folder.
    pub fn for_elsewhere_session(name: &str) -> Self {
        Self::ephemeral_beside(&std::env::temp_dir(), name)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Makes the folder (if it isn't there yet); `false` when it can't be,
    /// and commands then keep the system's temp folder.
    pub fn ensure(&self) -> bool {
        fs::create_dir_all(&self.dir).is_ok()
    }

    /// The variables that point commands at the folder.
    pub fn env(&self) -> impl Iterator<Item = (&'static str, &Path)> {
        ["TMPDIR", "TMP", "TEMP"].into_iter().map(|key| (key, self.dir.as_path()))
    }

    /// `raw` (a path a model wrote) as the folder's path when it starts
    /// with `$TMPDIR` (`${TMPDIR}`, `$TMP`, `$TEMP`), or, on Windows only,
    /// where `/tmp` is no folder of its own, when it is `/tmp` or below it,
    /// exactly when Git Bash lines get the same rewrite.
    pub fn map_path(&self, raw: &str) -> Option<String> {
        let below = |rest: &str| rest.is_empty() || rest.starts_with(['/', '\\']);
        for variable in ["$TMPDIR", "${TMPDIR}", "$TMP", "${TMP}", "$TEMP", "${TEMP}"] {
            if let Some(rest) = raw.strip_prefix(variable).filter(|rest| below(rest)) {
                return Some(format!("{}{rest}", self.slashed));
            }
        }
        if !dove_os::shells::MSYS || !self.writable_in_lines() {
            return None;
        }
        let rest = raw.strip_prefix("/tmp").filter(|rest| below(rest))?;
        let rest = match rest.strip_prefix(self.below_tmp.as_str()) {
            Some(after) if below(after) => after,
            _ => rest,
        };
        Some(format!("{}{rest}", self.slashed))
    }

    /// Whether `path` (absolute, folded) is the folder or inside it.
    pub fn holds(&self, path: &Path) -> bool {
        let key = |p: &Path| {
            let text = util::slash(p).trim_end_matches('/').to_owned();
            dove_os::paths::fold_ascii_case_for(&self.dir, text)
        };
        let (path, dir) = (key(path), key(&self.dir));
        path.strip_prefix(&dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }

    /// `line` for Git Bash: the variables set again in its own syntax (it
    /// turns `TMP`, `TEMP` and `TMPDIR` into `/tmp/...` paths of its shared
    /// mount), and every `/tmp` path pointed at the folder.
    pub fn git_bash_line(&self, line: &str) -> String {
        let quoted = format!("'{}'", self.slashed.replace('\'', r"'\''"));
        format!("export TMPDIR={quoted} TMP={quoted} TEMP={quoted}; {}", self.rewrite_tmp(line))
    }

    /// Every `/tmp` that starts a path in `line` (a word, or after `=`)
    /// replaced with the folder: as is inside quotes, single-quoted outside
    /// them when its path has a blank or another character the shell reads.
    fn rewrite_tmp<'l>(&self, line: &'l str) -> Cow<'l, str> {
        if !self.writable_in_lines() {
            return Cow::Borrowed(line);
        }
        let plain = self.slashed.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/:._~+-".contains(&byte));
        let bytes = line.as_bytes();
        let ends_path = |at: usize| at == bytes.len() || AFTER.contains(&bytes[at]);
        let mut out = String::new();
        let mut copied = 0;
        let mut quote = None;
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            match quote {
                // An escaped character, whatever it is.
                None | Some(b'"') if byte == b'\\' => {
                    at += 2;
                    continue;
                }
                None if byte == b'\'' || byte == b'"' => quote = Some(byte),
                Some(open) if byte == open => quote = None,
                _ if bytes[at..].starts_with(b"/tmp") && (at == 0 || BEFORE.contains(&bytes[at - 1])) && ends_path(at + 4) => {
                    let mut end = at + "/tmp".len();
                    if bytes[end..].starts_with(self.below_tmp.as_bytes()) && ends_path(end + self.below_tmp.len()) {
                        end += self.below_tmp.len();
                    }
                    out.push_str(&line[copied..at]);
                    if quote.is_none() && !plain {
                        out.push('\'');
                        out.push_str(&self.slashed);
                        out.push('\'');
                    } else {
                        out.push_str(&self.slashed);
                    }
                    copied = end;
                    at = end;
                    continue;
                }
                _ => {}
            }
            at += 1;
        }
        if copied == 0 {
            return Cow::Borrowed(line);
        }
        out.push_str(&line[copied..]);
        Cow::Owned(out)
    }

    /// The folder's path can go into a Git Bash line (single-quoted where
    /// needed): it has no quote, `$`, backtick or backslash. Without that,
    /// `/tmp` keeps meaning Git Bash's own everywhere.
    fn writable_in_lines(&self) -> bool {
        !self.slashed.contains(['\'', '"', '$', '`', '\\'])
    }

    /// Deletes the folder and everything in it.
    pub fn remove(&self) {
        if self.dir.parent().and_then(Path::file_name) != Some(OsStr::new("dove")) {
            return;
        }
        if let Ok(meta) = fs::symlink_metadata(&self.dir)
            && !meta.file_type().is_symlink()
        {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.remove();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> Scratch {
        Scratch::new(Path::new("C:/Users/me/AppData/Local/Temp"), "s1")
    }

    #[test]
    fn tmp_paths_that_start_a_word_are_rewritten() {
        let s = scratch();
        let dir = "C:/Users/me/AppData/Local/Temp/dove/s1";
        assert_eq!(s.rewrite_tmp("cd /tmp/mdcheck && ls"), format!("cd {dir}/mdcheck && ls"));
        assert_eq!(s.rewrite_tmp("echo x > /tmp/a.txt; cat '/tmp/a.txt'"), format!("echo x > {dir}/a.txt; cat '{dir}/a.txt'"));
        assert_eq!(s.rewrite_tmp("ls /tmp"), format!("ls {dir}"));
        assert_eq!(s.rewrite_tmp("tool --out=/tmp/o \"/tmp\""), format!("tool --out={dir}/o \"{dir}\""));
        assert_eq!(s.rewrite_tmp("python -c 'open(\"/tmp/x\")'"), format!("python -c 'open(\"{dir}/x\")'"));
        // Git Bash's own name for the folder maps to it too.
        assert_eq!(s.rewrite_tmp("cd /tmp/dove/s1/x && pwd"), format!("cd {dir}/x && pwd"));
        assert_eq!(s.rewrite_tmp("ls /tmp/dove/s10"), format!("ls {dir}/dove/s10"));
    }

    #[test]
    fn tmp_inside_other_words_is_left_alone() {
        let s = scratch();
        for line in ["ls ./tmp ~/tmp $HOME/tmp", "curl http://host/tmp/x", "ls /tmpfiles /tmp2", "sed 's/tmp/x/'", "scp host:/tmp/x ."] {
            assert!(matches!(s.rewrite_tmp(line), Cow::Borrowed(_)), "{line}");
        }
    }

    #[test]
    fn a_folder_with_blanks_is_quoted_outside_quotes() {
        let s = Scratch::new(Path::new("C:/Users/Jo Smith/Temp"), "s1");
        let dir = "C:/Users/Jo Smith/Temp/dove/s1";
        assert_eq!(s.rewrite_tmp("ls /tmp/x"), format!("ls '{dir}'/x"));
        assert_eq!(s.rewrite_tmp("cat \"/tmp/x\" '/tmp/y'"), format!("cat \"{dir}/x\" '{dir}/y'"));
        // An escaped quote doesn't open a quote.
        assert_eq!(s.rewrite_tmp("echo \\' /tmp"), format!("echo \\' '{dir}'"));
        assert!(s.git_bash_line("ls").starts_with(&format!("export TMPDIR='{dir}' ")));

        let odd = Scratch::new(Path::new("C:/Users/O'Neil/Temp"), "s1");
        assert_eq!(odd.rewrite_tmp("ls /tmp/x"), "ls /tmp/x");
        assert_eq!(odd.map_path("/tmp/x"), None);
    }

    #[test]
    fn git_bash_lines_set_the_variables_on_the_same_line() {
        let line = scratch().git_bash_line("echo $TMPDIR");
        let dir = "'C:/Users/me/AppData/Local/Temp/dove/s1'";
        assert_eq!(line, format!("export TMPDIR={dir} TMP={dir} TEMP={dir}; echo $TMPDIR"));
    }

    #[test]
    fn tools_read_tmp_as_the_folder_on_windows() {
        let s = scratch();
        if dove_os::shells::MSYS {
            assert_eq!(s.map_path("/tmp/x/y.md").as_deref(), Some("C:/Users/me/AppData/Local/Temp/dove/s1/x/y.md"));
            assert_eq!(s.map_path("/tmp").as_deref(), Some("C:/Users/me/AppData/Local/Temp/dove/s1"));
            assert_eq!(s.map_path("/tmp/dove/s1/a").as_deref(), Some("C:/Users/me/AppData/Local/Temp/dove/s1/a"));
            assert_eq!(s.map_path("/tmpx"), None);
        } else {
            assert_eq!(s.map_path("/tmp/x"), None);
        }
        assert_eq!(s.map_path("src/tmp/x"), None);
    }

    #[test]
    fn tools_read_the_temp_variables_as_the_folder() {
        let s = scratch();
        let dir = "C:/Users/me/AppData/Local/Temp/dove/s1";
        for raw in ["$TMPDIR/check.py", "${TMPDIR}/check.py", "$TMP/check.py", "$TEMP\\check.py"] {
            let rest = if raw.contains('\\') { "\\check.py" } else { "/check.py" };
            assert_eq!(s.map_path(raw), Some(format!("{dir}{rest}")), "{raw}");
        }
        assert_eq!(s.map_path("$TMPDIR").as_deref(), Some(dir));
        assert_eq!(s.map_path("$TMPX/a"), None);
        assert_eq!(s.map_path("src/$TMPDIR/a"), None);
    }

    #[test]
    fn the_folder_holds_what_is_below_it() {
        let s = scratch();
        assert!(s.holds(Path::new("C:/Users/me/AppData/Local/Temp/dove/s1")));
        assert!(s.holds(Path::new("C:/Users/me/AppData/Local/Temp/dove/s1/a/b.py")));
        assert!(!s.holds(Path::new("C:/Users/me/AppData/Local/Temp/dove/s10/a")));
        assert!(!s.holds(Path::new("C:/Users/me/AppData/Local/Temp/dove")));
        if dove_os::paths::CASE_INSENSITIVE {
            assert!(s.holds(Path::new(r"c:\users\me\AppData\Local\Temp\dove\S1\x")));
        }
    }

    #[test]
    fn the_folder_is_made_on_demand_and_removed_with_the_session() {
        let root = std::env::temp_dir().join(format!("dove-scratch-test-{}", uuid::Uuid::now_v7()));
        let s = Scratch::new(&root, "s1");
        assert!(!s.dir().exists());
        assert!(s.ensure());
        fs::write(s.dir().join("left.txt"), "x").unwrap();
        let dir = s.dir().to_path_buf();
        drop(s);
        assert!(!dir.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unsafe_session_names_cannot_escape_temp_dove_or_delete_outside_dirs() {
        let base = std::env::temp_dir().join(format!("dove-scratch-escape-{}", uuid::Uuid::now_v7()));
        let temp = base.join("tmp");
        let canary = base.join("canary");
        fs::create_dir_all(&temp).unwrap();
        fs::create_dir_all(&canary).unwrap();
        fs::write(canary.join("keep.txt"), "precious").unwrap();

        let dove_root = util::lexical_normalize(&temp.join("dove"));
        for bad in ["../../canary", "../canary", "foo/bar", r"foo\bar", "..", ".", "C:foo", "bad\0name", "bad\nname"] {
            let s = Scratch::new(&temp, bad);
            let normalized = util::lexical_normalize(s.dir());
            assert_eq!(normalized.parent(), Some(dove_root.as_path()), "escaped for {bad:?}: {}", normalized.display());
            assert!(s.ensure());
            drop(s);
        }

        assert!(canary.is_dir(), "canary directory outside temp/dove must stay intact");
        assert_eq!(fs::read_to_string(canary.join("keep.txt")).unwrap(), "precious");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn ephemeral_beside_isolates_elsewhere_session_from_live_owner() {
        let root = std::env::temp_dir().join(format!("dove-scratch-elsewhere-{}", uuid::Uuid::now_v7()));
        let owner = Scratch::new(&root, "s1");
        assert!(owner.ensure());
        let owner_file = owner.dir().join("live.txt");
        fs::write(&owner_file, "owner data").unwrap();

        let other = Scratch::ephemeral_beside(&root, "s1");
        assert_ne!(other.dir(), owner.dir());
        assert!(!owner.holds(other.dir()));
        assert!(!other.holds(owner.dir()));
        assert!(other.ensure());
        let other_dir = other.dir().to_path_buf();
        fs::write(other.dir().join("other.txt"), "elsewhere data").unwrap();

        drop(other);
        assert!(!other_dir.exists(), "ephemeral scratch dir is cleaned up on close");
        assert_eq!(fs::read_to_string(&owner_file).unwrap(), "owner data", "live owner scratch dir stays intact");

        drop(owner);
        let _ = fs::remove_dir_all(root);
    }
}
