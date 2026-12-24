//! Crash logs. dove is a GUI program with no console, so a panic's message
//! would go nowhere; and a panic in a GPUI task on the main thread unwinds
//! into the window procedure, which cannot unwind, so the process aborts.
//! The panic hook ([`install`]) first writes what happened to
//! `<config dir>/crashes/<time>.txt`: message, location, thread, backtrace
//! (symbolized from `dove.pdb` beside the exe), dove's version and commit.
//! Every later panic of the same process goes into the same file (the abort
//! above panics a second time, "panic in a function that cannot unwind").
//!
//! A panic on the main thread ends dove, so it also leaves a marker that the
//! next start takes ([`take_last`]) to say "dove closed unexpectedly last
//! time" ([`notice`]). Panics on other threads are logged without one: dove
//! kept running.

use std::{
    backtrace::Backtrace,
    fs::{self, OpenOptions},
    io::{self, Write as _},
    panic::{Location, PanicHookInfo},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use gpui_kit::component::{
    WindowExt as _, h_flex,
    notification::{Notification, NotificationType},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// The marker a fatal panic leaves for the next start: the log's path.
const LAST: &str = "last-crash";
/// Logs kept; older ones go when dove starts.
const KEEP: usize = 50;

/// dove's version and the commit it was built from.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("DOVE_COMMIT"), ")");

/// Where crash logs go: `crashes` in dove's config folder (`%APPDATA%\dove`).
pub fn dir() -> PathBuf {
    crate::settings::config_dir().join("crashes")
}

/// Log every panic, then hand it to the previous hook. `marks_crash`: a
/// main-thread panic of this process means dove closed (the GUI, not the
/// terminal daemon).
pub fn install(marks_crash: bool) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_panic(info, marks_crash);
        previous(info);
    }));
}

// Keep a dedicated `dove::crash::log_panic` frame in release backtraces so
// thin LTO does not inline it into the boxed panic-hook closure. Windows
// release builds also link with MSVC `link.exe` rather than `rust-lld.exe` so
// `dove.pdb` stays readable by `dbghelp.dll` under `lto = "thin"` (#724).
#[inline(never)]
fn log_panic(info: &PanicHookInfo<'_>, marks_crash: bool) {
    // This process's log: named after its first panic.
    static FILE: LazyLock<String> = LazyLock::new(|| format!("{}.txt", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S%.3f")));
    let file = &*FILE;
    let now = chrono::Local::now();
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("<unnamed>");
    let fatal = marks_crash && thread == "main";
    let message = info.payload_as_str().unwrap_or("<a panic payload that is not a string>");
    let text =
        report(&now.format("%Y-%m-%d %H:%M:%S%.3f %:z").to_string(), message, info.location(), thread, fatal, &Backtrace::force_capture());
    // Nothing to do when the log can't be written: the previous hook still runs.
    let _ = append(&dir(), file, &text, fatal);
}

/// Redact common API keys, bearer tokens, and local usernames before writing a
/// crash report to disk.
fn redact_secrets(raw: &str) -> String {
    let mut out = raw.to_owned();
    // Redact known token prefixes on a non-identifier boundary so ordinary
    // words like `task-manager-worker` or `disk-cache-storage.rs` are untouched.
    for prefix in ["sk-ant-", "sk-proj-", "sk-", "github_pat_", "ghp_", "gho_", "ghu_", "ghs_", "xoxb-", "xoxp-", "AKIA", "AIza", "gsk_"] {
        let mut search = 0;
        while let Some(rel) = out[search..].find(prefix) {
            let start = search + rel;
            let boundary_ok = start == 0 || {
                let prev = out.as_bytes()[start - 1];
                !prev.is_ascii_alphanumeric() && prev != b'_'
            };
            let after = start + prefix.len();
            if !boundary_ok {
                search = after;
                continue;
            }
            let len = out[after..].bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')).count();
            if len >= 12 {
                out.replace_range(start..after + len, "[REDACTED]");
                search = start + "[REDACTED]".len();
            } else {
                search = after;
            }
        }
    }
    // Redact JWTs (`eyJ<header>.<payload>.<sig>`).
    {
        let mut search = 0;
        while let Some(rel) = out[search..].find("eyJ") {
            let start = search + rel;
            let boundary_ok = start == 0 || {
                let prev = out.as_bytes()[start - 1];
                !prev.is_ascii_alphanumeric() && prev != b'_'
            };
            let after = start + 3;
            if !boundary_ok {
                search = after;
                continue;
            }
            let len = out[start..].bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')).count();
            let candidate = &out[start..start + len];
            if len >= 24 && candidate.bytes().filter(|&b| b == b'.').count() == 2 {
                out.replace_range(start..start + len, "[REDACTED]");
                search = start + "[REDACTED]".len();
            } else {
                search = after;
            }
        }
    }
    // Redact `Bearer <token>` values (case-insensitive on a word boundary).
    {
        let mut search = 0;
        while search + 7 <= out.len() {
            let bytes = out.as_bytes();
            let Some(rel) = bytes[search..].windows(7).position(|w| w.eq_ignore_ascii_case(b"bearer ")) else {
                break;
            };
            let start = search + rel;
            let boundary_ok = start == 0 || {
                let prev = out.as_bytes()[start - 1];
                !prev.is_ascii_alphanumeric() && prev != b'_'
            };
            let val_start = start + 7;
            if !boundary_ok {
                search = val_start;
                continue;
            }
            let len = out[val_start..]
                .bytes()
                .take_while(|b| !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b',' | b'}' | b')'))
                .count();
            if len >= 8 {
                out.replace_range(val_start..val_start + len, "[REDACTED]");
                search = val_start + "[REDACTED]".len();
            } else {
                search = val_start;
            }
        }
    }
    // Redact local home directory usernames on POSIX (`/Users/`, `/home/`) and
    // Windows (`[A-Za-z]:\Users\`, `[A-Za-z]:/Users/`, case-insensitive).
    for prefix in ["/Users/", "/home/"] {
        let mut search = 0;
        while let Some(rel) = out[search..].find(prefix) {
            let start = search + rel + prefix.len();
            let len = out[start..].bytes().take_while(|b| !matches!(b, b'/' | b'\\' | b' ' | b'\n' | b'\r' | b':' | b'"' | b'\'')).count();
            if len > 0 && &out[start..start + len] != "<user>" {
                out.replace_range(start..start + len, "<user>");
                search = start + "<user>".len();
            } else {
                search = start + len;
            }
        }
    }
    {
        let mut search = 0;
        while search + 9 <= out.len() {
            let bytes = out.as_bytes();
            let found = (search..=bytes.len() - 9).find(|&i| {
                bytes[i].is_ascii_alphabetic()
                    && bytes[i + 1] == b':'
                    && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
                    && bytes[i + 3..i + 8].eq_ignore_ascii_case(b"users")
                    && (bytes[i + 8] == b'\\' || bytes[i + 8] == b'/')
            });
            let Some(pos) = found else {
                break;
            };
            let start = pos + 9;
            let len = out[start..].bytes().take_while(|b| !matches!(b, b'/' | b'\\' | b' ' | b'\n' | b'\r' | b':' | b'"' | b'\'')).count();
            if len > 0 && &out[start..start + len] != "<user>" {
                out.replace_range(start..start + len, "<user>");
                search = start + "<user>".len();
            } else {
                search = start + len;
            }
        }
    }
    out
}

/// One panic's entry in the log.
fn report(time: &str, message: &str, location: Option<&Location<'_>>, thread: &str, fatal: bool, backtrace: &Backtrace) -> String {
    let location = location.map_or_else(|| "unknown".to_string(), |at| format!("{}:{}:{}", at.file(), at.line(), at.column()));
    let outcome = if fatal { "dove closes" } else { "dove keeps running" };
    let thread = redact_secrets(thread);
    let message = redact_secrets(message);
    let backtrace = redact_secrets(&backtrace.to_string());
    let location = redact_secrets(&location);
    format!(
        "dove {VERSION} panicked at {time} ({outcome})\n\
         thread: {thread}\n\
         message: {message}\n\
         location: {location}\n\
         backtrace:\n{backtrace}\n\n"
    )
}

/// Add `text` to `file` in `dir`; a fatal panic marks the log for the next start.
fn append(dir: &Path, file: &str, text: &str, fatal: bool) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join(file);
    OpenOptions::new().create(true).append(true).open(&path)?.write_all(text.as_bytes())?;
    if fatal {
        fs::write(dir.join(LAST), path.to_string_lossy().as_bytes())?;
    }
    Ok(path)
}

/// The log of the crash that ended dove last time, once: the marker goes.
/// Old logs go too, but the newest [`KEEP`].
pub fn take_last() -> Option<PathBuf> {
    take_last_in(&dir())
}

fn take_last_in(dir: &Path) -> Option<PathBuf> {
    prune(dir, KEEP);
    let marker = dir.join(LAST);
    let path = fs::read_to_string(&marker).ok()?;
    let _ = fs::remove_file(&marker);
    let path = PathBuf::from(path.trim());
    path.is_file().then_some(path)
}

/// Keep the newest `keep` logs (their names sort by time).
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<PathBuf> =
        entries.filter_map(|entry| Some(entry.ok()?.path())).filter(|path| path.extension().is_some_and(|ext| ext == "txt")).collect();
    if logs.len() <= keep {
        return;
    }
    logs.sort();
    for old in &logs[..logs.len() - keep] {
        let _ = fs::remove_file(old);
    }
}

/// "dove closed unexpectedly last time", with Open crash log, Report on
/// GitHub (when Settings › General › Send crash reports is on) and Dismiss.
pub fn notice(log: PathBuf, window: &mut Window, cx: &mut App) {
    let shown: SharedString = log.display().to_string().into();
    let issue_link: Option<SharedString> = crate::settings::store::get::<bool>(crate::pages::settings::general::CRASH_REPORTS, None)
        .then(|| fs::read_to_string(&log).ok())
        .flatten()
        .map(|text| {
            let (title, body) = issue(&text);
            crate::pages::settings::about::issue_url(&title, &body).into()
        });
    let notification = Notification::new()
        .with_type(NotificationType::Error)
        .title("dove closed unexpectedly last time")
        .message(shown)
        .autohide(false)
        .content(move |_, _, cx| {
            let log = log.clone();
            h_flex()
                .mt(px(8.))
                .gap(px(8.))
                .child(crate::kit::Btn::new("crash-open-log", "Open crash log").primary().small().on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        cx.open_with_system(&log);
                        this.dismiss(window, cx);
                    },
                )))
                .when_some(issue_link.clone(), |row, url| {
                    row.child(crate::kit::Btn::new("crash-report", "Report on GitHub").outline().small().on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            cx.open_url(&url);
                            this.dismiss(window, cx);
                        },
                    )))
                })
                .child(
                    crate::kit::Btn::new("crash-dismiss", "Dismiss")
                        .ghost()
                        .small()
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.dismiss(window, cx))),
                )
                .into_any_element()
        });
    window.push_notification(notification, cx);
}

/// A crash log's GitHub issue: titled with the fatal panic's message, the
/// body holding that panic's entry and the system. The fatal panic is the
/// log's first that closed dove: one in a GPUI task is followed by a second,
/// "panic in a function that cannot unwind".
fn issue(log: &str) -> (String, String) {
    let header = format!("dove {VERSION} panicked at");
    let starts: Vec<usize> = log.match_indices(&header).map(|(at, _)| at).collect();
    let entries: Vec<&str> =
        starts.iter().enumerate().map(|(ix, &at)| &log[at..starts.get(ix + 1).copied().unwrap_or(log.len())]).collect();
    let fatal = entries.iter().find(|entry| entry.lines().next().is_some_and(|line| line.ends_with("(dove closes)")));
    let entry = fatal.or(entries.last()).copied().unwrap_or(log).trim_end();
    let message = entry.lines().find_map(|line| line.strip_prefix("message: ")).unwrap_or("dove closed unexpectedly");
    let body = format!("**What you were doing**\n\n\n**The crash**\n```\n{entry}\n```\n\n---\n{}", crate::pages::settings::about::system());
    (format!("Crash: {message}"), body)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-crash-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_report_has_the_message_location_thread_version_and_backtrace() {
        let location = Location::caller();
        let text = report(
            "2026-11-12 12:24:03.000 -05:00",
            "cannot read dove::driving::DrivingIndicator while it is already being updated",
            Some(location),
            "main",
            true,
            &Backtrace::force_capture(),
        );
        assert!(text.starts_with(&format!("dove {VERSION} panicked at 2026-11-12 12:24:03.000 -05:00 (dove closes)\n")));
        assert!(text.contains("\nthread: main\n"));
        assert!(text.contains("\nmessage: cannot read dove::driving::DrivingIndicator while it is already being updated\n"));
        assert!(text.contains(&format!("\nlocation: {}:{}:", location.file(), location.line())));
        assert!(text.contains("\nbacktrace:\n"));
        // Symbolized: this test's own frame is named.
        assert!(text.contains("a_report_has_the_message_location_thread_version_and_backtrace"), "{text}");
        assert!(!VERSION.contains("()"), "the commit is known: {VERSION}");
    }

    #[test]
    fn panics_append_to_one_log_and_a_fatal_one_is_taken_once_at_the_next_start() {
        let dir = temp_dir("append");
        let first = append(&dir, "2026-11-12_12-24-03.000.txt", "first\n", false).unwrap();
        assert_eq!(take_last_in(&dir), None, "a panic dove survived leaves no notice");
        let second = append(&dir, "2026-11-12_12-24-03.000.txt", "second\n", true).unwrap();
        assert_eq!(first, second);
        assert_eq!(fs::read_to_string(&first).unwrap(), "first\nsecond\n");
        assert_eq!(take_last_in(&dir), Some(first));
        assert_eq!(take_last_in(&dir), None, "shown once");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_logs_go() {
        let dir = temp_dir("prune");
        for n in 0..5 {
            append(&dir, &format!("2026-11-1{n}_00-00-00.000.txt"), "x", false).unwrap();
        }
        prune(&dir, 2);
        let mut left: Vec<String> =
            fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["2026-11-13_00-00-00.000.txt", "2026-11-14_00-00-00.000.txt"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The hook itself, in a child process with a home of its own: the
    /// panic is logged under its config folder and marked for the next start.
    #[test]
    fn the_hook_logs_a_panic() {
        if let Some(root) = std::env::var_os("DOVE_CRASH_TEST_CHILD") {
            // Never the user's own crash folder.
            assert!(dir().starts_with(&root), "{} is not under {}", dir().display(), root.to_string_lossy());
            install(true);
            // The test harness names its threads after the test; act as the main thread.
            std::thread::Builder::new().name("main".into()).spawn(|| panic!("a forced test panic")).unwrap().join().unwrap_err();
            return;
        }
        // A home of its own (`DOVE_HOME` works on every OS), and the config
        // folder `dove_home` puts under it.
        let root = temp_dir("hook");
        let config = if cfg!(windows) {
            root.join("AppData").join("Roaming")
        } else if cfg!(target_os = "macos") {
            root.join("Library").join("Application Support")
        } else {
            root.join(".config")
        };
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::tests::the_hook_logs_a_panic", "--nocapture"])
            .env("DOVE_CRASH_TEST_CHILD", &root)
            .env(dove_home::OVERRIDE, &root)
            .status()
            .unwrap();
        assert!(status.success());
        let dir = config.join("dove").join("crashes");
        let log = take_last_in(&dir).expect("the panic is marked for the next start");
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains("\nthread: main\n"), "{text}");
        assert!(text.contains("\nmessage: a forced test panic\n"), "{text}");
        assert!(text.contains("crash.rs:"), "{text}");
        assert!(text.contains("log_panic"), "{text}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_crash_issue_holds_the_last_panic_and_is_titled_with_its_message() {
        let log = format!(
            "dove {VERSION} panicked at t1 (dove keeps running)\nthread: worker\nmessage: first\nlocation: a.rs:1:1\nbacktrace:\n\n\n\
             dove {VERSION} panicked at t2 (dove closes)\nthread: main\nmessage: second\nlocation: b.rs:2:2\nbacktrace:\n\n\n"
        );
        let (title, body) = issue(&log);
        assert_eq!(title, "Crash: second");
        assert!(body.contains("message: second") && !body.contains("message: first"), "{body}");
        assert!(body.contains(&format!("Dove {VERSION}")), "{body}");
    }

    #[test]
    fn a_crash_issue_quotes_the_panic_that_closed_dove_not_the_abort_after_it() {
        let log = format!(
            "dove {VERSION} panicked at t1 (dove closes)\nthread: main\nmessage: index out of bounds\nlocation: a.rs:1:1\nbacktrace:\n\n\n\
             dove {VERSION} panicked at t2 (dove closes)\nthread: main\nmessage: panic in a function that cannot unwind\nlocation: b.rs:2:2\nbacktrace:\n\n\n"
        );
        let (title, body) = issue(&log);
        assert_eq!(title, "Crash: index out of bounds");
        assert!(!body.contains("cannot unwind"), "{body}");
    }

    #[test]
    fn redact_secrets_preserves_identifiers_and_scrubs_tokens_and_paths() {
        // Ordinary hyphenated identifiers/paths containing `sk-` must stay intact.
        assert_eq!(
            redact_secrets("thread task-manager-worker panicked in disk-cache-storage.rs"),
            "thread task-manager-worker panicked in disk-cache-storage.rs"
        );
        // Real API keys and tokens are redacted.
        assert_eq!(redact_secrets("key=sk-ant-api03-1234567890abcdef"), "key=[REDACTED]");
        assert_eq!(redact_secrets("Authorization: bearer secret_token_12345"), "Authorization: bearer [REDACTED]");
        assert_eq!(redact_secrets("jwt=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.sig_123456"), "jwt=[REDACTED]");
        assert_eq!(redact_secrets("gh=github_pat_11ABCDEF1234567890"), "gh=[REDACTED]");
        // Home directory paths on POSIX and arbitrary Windows drive letters.
        assert_eq!(redact_secrets("/Users/alice/src/app.rs"), "/Users/<user>/src/app.rs");
        assert_eq!(redact_secrets(r"d:\Users\bob\dove\main.rs"), r"d:\Users\<user>\dove\main.rs");
        assert_eq!(redact_secrets("E:/users/carol/app.rs"), "E:/users/<user>/app.rs");
        // Thread names are redacted in reports.
        let text = report("t", "boom", None, "worker /Users/alice/repo", false, &Backtrace::disabled());
        assert!(text.contains("thread: worker /Users/<user>/repo\n"), "{text}");
    }
}
