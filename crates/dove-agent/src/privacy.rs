//! Files never sent to a model (Settings › AI and models › Never send these
//! files, `privacy.neverSend` in `config.json`): `read` refuses them, the
//! file walks of `search` and `files` skip them (named as a place to look
//! too), and attached files that match aren't read; a link counts by where
//! it leads as well as by its name. Commands an agent runs
//! aren't covered. Patterns work like `.gitignore` lines: a name or glob
//! without a slash matches that name anywhere (`.env`, `*.pem`), a trailing
//! slash matches a folder anywhere (`secrets/`), and one with a slash inside
//! matches from the project's root (`config/prod.json`). Letter case doesn't
//! matter (`.ENV` is `.env`).
//!
//! The runtime sets the patterns as it loads its settings; the process
//! shares them, as it shares the config they come from.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};

/// What a new install never sends.
pub const DEFAULT_NEVER_SEND: &[&str] = &[".env", ".env.*", "*.pem", "*.key", "*.p12", "*.pfx", "id_rsa", "id_ed25519", "secrets/"];

/// Example/template `.env.*` filenames that are safe to read even under `.env.*`.
const SAFE_ENV_TEMPLATES: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// Sensitive system/dove paths that are always blocked regardless of user patterns.
fn always_blocked_path(path: &Path) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
    if parts.contains(&".ssh") {
        return true;
    }
    if parts.windows(2).any(|w| w == [".aws", "credentials"]) {
        return true;
    }
    // The installed dove's too: a test instance may be using its logins.
    for config in dove_home::config_dir().into_iter().chain(dove_home::installed_config_dir()) {
        let dove_root = crate::tools::util::canonical_key(&config.join("dove"));
        let target = crate::tools::util::canonical_key(path);
        if dove_os::paths::within(&dove_root, &target)
            && let Some(name) = target.file_name().and_then(|n| n.to_str()).map(str::to_lowercase)
            && matches!(
                name.as_str(),
                "auth.key"
                    | "auth.db"
                    | "auth.db-wal"
                    | "auth.db-shm"
                    | "dove.db"
                    | "dove.db-wal"
                    | "dove.db-shm"
                    | "mcp.json"
                    | ".mcp.json"
                    | "mcp-trust.json"
            )
        {
            return true;
        }
    }
    false
}

/// Why a file isn't read.
pub const REFUSAL: &str = "This file matches \"Never send these files\" in Settings › AI and models, so it isn't read by AI. \
                           Work without its contents, or ask the user.";

static PATTERNS: RwLock<Option<Arc<Vec<String>>>> = RwLock::new(None);

/// Use `patterns` from now on.
pub fn set_patterns(patterns: &[String]) {
    *PATTERNS.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(patterns.to_vec()));
}

/// The patterns in force: the config's, else the defaults.
pub fn patterns() -> Arc<Vec<String>> {
    if let Some(patterns) = PATTERNS.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
        return patterns.clone();
    }
    Arc::new(DEFAULT_NEVER_SEND.iter().map(|pattern| (*pattern).to_owned()).collect())
}

/// Whether `path` (a file, or a folder with `is_dir`) of the project at
/// `cwd` must not reach a model, by its name or, through a link on the
/// way, by where it leads. Paths outside the project match by name.
pub fn blocked(cwd: &Path, path: &Path, is_dir: bool) -> bool {
    if always_blocked_path(path) || named_blocked(cwd, path, is_dir) {
        return true;
    }
    let real = crate::tools::util::canonical_key(path);
    if always_blocked_path(&real) {
        return true;
    }
    let real_cwd = if cwd.as_os_str().is_empty() { PathBuf::new() } else { crate::tools::util::canonical_key(cwd) };
    named_blocked(&real_cwd, &real, real.is_dir())
}

/// [`blocked`] by the path as it is spelled, links not followed.
pub fn named_blocked(cwd: &Path, path: &Path, is_dir: bool) -> bool {
    let relative = path.strip_prefix(cwd).unwrap_or(path);
    let text = relative.to_string_lossy().replace('\\', "/");
    matches(&patterns(), &text, is_dir)
}

/// Whether the `/`-separated `relative` path matches one of `patterns`.
pub fn matches(patterns: &[String], relative: &str, is_dir: bool) -> bool {
    let relative = relative.trim_start_matches("./").trim_start_matches('/');
    let parts: Vec<&str> = relative.split('/').filter(|part| !part.is_empty()).collect();
    // Folders a file is in; a folder is one of its own.
    let folders = if is_dir { &parts[..] } else { &parts[..parts.len().saturating_sub(1)] };
    patterns.iter().map(|pattern| pattern.trim()).filter(|pattern| !pattern.is_empty()).any(|pattern| {
        let (pattern, folder_only) = match pattern.strip_suffix('/') {
            Some(stem) => (stem, true),
            None => (pattern, false),
        };
        let pattern = pattern.trim_start_matches("./");
        if pattern.trim_start_matches('/').contains('/') || pattern.starts_with('/') {
            // From the root: the path, or a folder it is in.
            let steps: Vec<&str> = pattern.trim_start_matches('/').split('/').collect();
            let fits = |end: usize| end == steps.len() && steps.iter().zip(&parts[..end]).all(|(step, part)| glob(step, part));
            return (1..=parts.len()).any(|end| (end < parts.len() || !folder_only || is_dir) && fits(end));
        }
        let names = if folder_only { folders } else { &parts[..] };
        names.iter().any(|name| {
            if pattern.eq_ignore_ascii_case(".env.*") && SAFE_ENV_TEMPLATES.iter().any(|safe| name.eq_ignore_ascii_case(safe)) {
                return false;
            }
            glob(pattern, name)
        })
    })
}

/// `*` and `?` against one path part, in any letter case.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.to_lowercase().chars().collect(), text.to_lowercase().chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((star_p, star_t)) = star {
            pi = star_p + 1;
            ti = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn defaults() -> Vec<String> {
        DEFAULT_NEVER_SEND.iter().map(|pattern| (*pattern).to_owned()).collect()
    }

    #[test]
    fn names_globs_and_folders_match_anywhere() {
        let patterns = defaults();
        assert!(matches(&patterns, ".env", false));
        assert!(matches(&patterns, "crates/api/.env", false));
        assert!(!matches(&patterns, ".env.example", false), "a name matches whole");
        assert!(matches(&patterns, "certs/server.pem", false));
        assert!(matches(&patterns, "deploy/secrets/token.txt", false));
        assert!(matches(&patterns, "secrets", true), "the folder itself is skipped by walks");
        assert!(!matches(&patterns, "src/secrets.rs", false), "a file named like the folder is not in it");
        assert!(!matches(&patterns, "src/main.rs", false));
    }

    #[test]
    fn patterns_with_a_slash_start_at_the_root() {
        let patterns = vec!["config/prod.json".to_owned(), "/build/".to_owned()];
        assert!(matches(&patterns, "config/prod.json", false));
        assert!(!matches(&patterns, "app/config/prod.json", false));
        assert!(matches(&patterns, "build/out/a.js", false));
        assert!(!matches(&patterns, "src/build/a.js", false));
    }

    #[test]
    fn letter_case_does_not_matter() {
        let patterns = defaults();
        assert!(matches(&patterns, ".ENV", false));
        assert!(matches(&patterns, "certs/SERVER.PEM", false));
        assert!(matches(&patterns, "Secrets/token.txt", false));
        assert!(matches(&["Config/Prod.json".to_owned()], "config/prod.json", false));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_counts_by_where_it_leads() {
        let (project, outside) = (crate::session::testing::TempDir::new(), crate::session::testing::TempDir::new());
        outside.write("secrets/token.txt", "x");
        outside.write(".env", "x");
        std::os::unix::fs::symlink(outside.path().join("secrets"), project.path().join("vault")).unwrap();
        std::os::unix::fs::symlink(outside.path().join(".env"), project.path().join("notes.txt")).unwrap();
        let token = project.path().join("vault").join("token.txt");
        assert!(!named_blocked(project.path(), &token, false));
        assert!(blocked(project.path(), &token, false), "a folder that leads into secrets/");
        assert!(blocked(project.path(), &project.path().join("vault"), false));
        assert!(blocked(project.path(), &project.path().join("notes.txt"), false), "a file that leads to .env");
        project.write("plain.txt", "x");
        assert!(!blocked(project.path(), &project.path().join("plain.txt"), false));
    }

    #[test]
    fn named_profile_credentials_and_mcp_trust_are_always_blocked() {
        let Some(config) = dove_home::config_dir() else { return };
        let profile_agent = config.join("dove").join("profiles").join("work").join("agent");
        assert!(always_blocked_path(&profile_agent.join("auth.key")));
        assert!(always_blocked_path(&profile_agent.join("auth.db")));
        assert!(always_blocked_path(&profile_agent.join("mcp-trust.json")));
    }
}
