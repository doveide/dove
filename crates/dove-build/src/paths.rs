//! Finding programs, turning the paths tools print into absolute ones, and
//! taking the project folder back out of the paths in build output.

use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Path, PathBuf},
};

/// Folders to look for programs in: `PATH` first, then the usual install
/// locations (a GUI launched before an installer ran has a stale `PATH`).
fn search_dirs() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME") {
        folders.push(PathBuf::from(cargo_home).join("bin"));
    }
    if let Some(gobin) = std::env::var_os("GOBIN") {
        folders.push(PathBuf::from(gobin));
    }
    if let Some(home) = dove_home::home_dir() {
        folders.push(home.join(".cargo").join("bin"));
        folders.push(home.join("go").join("bin"));
    }
    if cfg!(windows) {
        let program_files = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        for folder in [r"LLVM\bin", r"CMake\bin", r"Go\bin", r"nodejs"] {
            folders.push(program_files.join(folder));
        }
    } else {
        for folder in ["/usr/local/go/bin", "/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"] {
            folders.push(PathBuf::from(folder));
        }
    }
    folders.retain(|dir| !dir.as_os_str().is_empty());
    folders
}

/// The first program named `name` on `PATH` or in the usual install folders.
/// On Windows `name` may be an `.exe`, `.cmd`, `.bat` or `.com` (npm and
/// yarn are `.cmd` scripts).
pub fn which(name: &str) -> Option<PathBuf> {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ".com"]
    } else {
        &[""]
    };
    search_dirs().into_iter().find_map(|dir| {
        extensions.iter().find_map(|extension| {
            let candidate = dir.join(format!("{name}{extension}"));
            candidate.is_file().then_some(candidate)
        })
    })
}

/// `path` made absolute and canonical where it exists, without Windows'
/// `\\?\` prefix (which nothing else in dove uses).
pub(crate) fn canonical(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(canonical) => {
            let text = canonical.to_string_lossy();
            match text.strip_prefix(r"\\?\") {
                Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
                _ => canonical,
            }
        }
        Err(_) => normalize(path),
    }
}

/// `path` with `.` and `..` components folded away, for paths that don't
/// exist (so can't be canonicalised).
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Resolves the file names in a tool's output against the folder the tool
/// ran in, remembering each so a file named in a thousand warnings costs one
/// lookup.
pub(crate) struct Resolver {
    base: PathBuf,
    cache: HashMap<String, PathBuf>,
}

impl Resolver {
    pub(crate) fn new(base: &Path) -> Self {
        Self {
            base: base.to_path_buf(),
            cache: HashMap::new(),
        }
    }

    pub(crate) fn base(&self) -> &Path {
        &self.base
    }

    pub(crate) fn resolve(&mut self, name: &str) -> PathBuf {
        if let Some(path) = self.cache.get(name) {
            return path.clone();
        }
        let path = resolve_in(&self.base, name);
        self.cache.insert(name.to_owned(), path.clone());
        path
    }
}

/// `name` (as a tool printed it) against `base`.
pub(crate) fn resolve_in(base: &Path, name: &str) -> PathBuf {
    let raw = Path::new(name);
    if raw.is_absolute() {
        canonical(raw)
    } else {
        canonical(&base.join(raw))
    }
}

/// Takes the project folder out of build output, so the log reads
/// `src/render/queue.cpp:13:9: error: …` rather than the absolute path the
/// compiler was handed. Either separator, and on Windows any case.
#[derive(Clone, Debug)]
pub struct RootTrimmer {
    /// The folder with `\` and with `/` separators, without a trailing one.
    forms: Vec<String>,
}

impl RootTrimmer {
    pub fn new(root: &Path) -> Self {
        let text = root.to_string_lossy();
        let text = text.trim_end_matches(['/', '\\']);
        let mut forms = vec![text.replace('/', "\\"), text.replace('\\', "/")];
        forms.dedup();
        // A drive or filesystem root would eat every path.
        forms.retain(|form| form.len() > 3);
        Self { forms }
    }

    /// `line` with every `<root>/` (or `<root>\`) removed.
    pub fn trim<'a>(&self, line: &'a str) -> Cow<'a, str> {
        let bytes = line.as_bytes();
        let mut out: Option<String> = None;
        let mut copied = 0;
        let mut at = 0;
        while at < bytes.len() {
            match self.match_at(bytes, at) {
                Some(len) => {
                    let out = out.get_or_insert_with(|| String::with_capacity(line.len()));
                    out.push_str(&line[copied..at]);
                    at += len;
                    copied = at;
                }
                None => at += 1,
            }
        }
        match out {
            Some(mut out) => {
                out.push_str(&line[copied..]);
                Cow::Owned(out)
            }
            None => Cow::Borrowed(line),
        }
    }

    /// The length of the root and its separator at `at`, if it is there.
    /// A match starts on a character boundary: the form is UTF-8, so its
    /// first byte is never a continuation byte.
    fn match_at(&self, bytes: &[u8], at: usize) -> Option<usize> {
        let rest = &bytes[at..];
        self.forms.iter().find_map(|form| {
            let form = form.as_bytes();
            let head = rest.get(..form.len())?;
            let same = if cfg!(windows) { head.eq_ignore_ascii_case(form) } else { head == form };
            (same && matches!(rest.get(form.len()), Some(b'/' | b'\\'))).then_some(form.len() + 1)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_missing_paths() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d.rs")), PathBuf::from("/a/c/d.rs"));
    }

    #[test]
    fn resolves_relative_names_against_the_base() {
        let base = std::env::temp_dir().join("dove-build-missing-base");
        let resolved = resolve_in(&base, "src/../src/main.rs");
        assert_eq!(resolved, normalize(&base.join("src/main.rs")));
    }

    #[test]
    fn trims_the_root() {
        let root = if cfg!(windows) { Path::new(r"C:\Users\me\kestrel") } else { Path::new("/home/me/kestrel") };
        let trimmer = RootTrimmer::new(root);
        let prefix = if cfg!(windows) { "c:/users/me/kestrel" } else { "/home/me/kestrel" };
        assert_eq!(
            trimmer.trim(&format!("{prefix}/src/render/queue.cpp:13:9: error: no member")),
            "src/render/queue.cpp:13:9: error: no member"
        );
        assert!(matches!(trimmer.trim("[1/2] Building CXX object a.o"), Cow::Borrowed(_)));
        assert_eq!(trimmer.trim(&format!("{prefix}-other/x.cpp")), format!("{prefix}-other/x.cpp"));
    }
}
