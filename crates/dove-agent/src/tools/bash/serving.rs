//! Whether a command that went quiet and idle is a server up and waiting for
//! requests: it printed a ready line (Vite's `Local: http://localhost:5173/`,
//! `Listening on port 3000`, `Serving HTTP on 0.0.0.0 port 8000`), or a
//! process of its tree listens on a port it named, and its process tree has
//! been quiescent (near-zero CPU, no process churn) for the quiet window.
//! Such a command never ends by itself, so `bash` hands it over as a service
//! rather than hold the call until its timeout ([`super::run::execute`]).

use std::{sync::LazyLock, time::Duration};

use regex::Regex;

/// Words of a line that says a server is up, lowercased. The line must
/// also name where (an address or a port: [`names_a_place`]).
const READY: &[&str] = &[
    "listening on",
    "listening at",
    "now listening",
    "serving http",
    "serving on",
    "serving at",
    "running on http",
    "running at http",
    "server running",
    "server started",
    "server is running",
    "server is available",
    "server address",
    "development server at",
    "started server on",
    "ready on http",
    "available on",
    "local:",
    "loopback:",
];

/// The most ports remembered of what a command printed.
const MAX_PORTS: usize = 8;
/// The longest line read whole; a longer one is no banner.
const MAX_LINE: usize = 400;

/// A port on this machine named in a line: `localhost:5173`,
/// `127.0.0.1:8000`, `[::]:3000`, `0.0.0.0:80`, a bare `:8080`, `port
/// 8080`.
static PORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\]|\[::\]|^|[\s(]):(\d{2,5})\b|\bport\s+(\d{2,5})\b")
        .expect("valid port pattern")
});

/// What a command printed that says it may be a server, read line by line
/// as it arrives.
#[derive(Default)]
pub(super) struct Signs {
    /// The unfinished last line.
    line: String,
    /// The first ready line it printed, without colors.
    pub said: Option<String>,
    /// The ports it named, first named first.
    pub ports: Vec<u16>,
}

impl Signs {
    /// Reads the complete lines `text` finishes.
    pub fn push(&mut self, text: &str) {
        self.line.push_str(text);
        while let Some(end) = self.line.find('\n') {
            let line: String = self.line.drain(..=end).collect();
            self.read(&line);
        }
        if self.line.len() > MAX_LINE {
            self.line.clear();
        }
    }

    fn read(&mut self, line: &str) {
        if line.len() > MAX_LINE || line.trim().is_empty() {
            return;
        }
        let plain = dove_build::ansi::strip(line);
        let plain = plain.trim();
        let ports = ports(plain);
        if self.said.is_none() && is_ready_line(plain, !ports.is_empty()) {
            self.said = Some(plain.to_owned());
        }
        for port in ports {
            if self.ports.len() < MAX_PORTS && !self.ports.contains(&port) {
                self.ports.push(port);
            }
        }
    }

    /// The port its ready line names, else the first it named.
    pub fn port(&self) -> Option<u16> {
        self.said.as_deref().and_then(|said| ports(said).into_iter().next()).or_else(|| self.ports.first().copied())
    }
}

/// Whether `line` (without colors) says a server is up: ready words and a
/// place to reach it (an address, `http://…`, or a port on this machine:
/// `has_port`).
fn is_ready_line(line: &str, has_port: bool) -> bool {
    let lower = line.to_ascii_lowercase();
    READY.iter().any(|words| lower.contains(words)) && (has_port || lower.contains("://"))
}

/// Whether a quiet command has also been quiescent (no process churn, idle
/// CPU) for `limit` ([`crate::tools::waiting::Limits::served`]), ruling out
/// CPU-busy builds, tests, or benchmarks that happened to print a URL.
pub(super) fn is_quiescent(quiet: Duration, idle: Option<Duration>, limit: Duration) -> bool {
    quiet >= limit && idle.is_some_and(|idle| idle >= limit)
}

/// The ports on this machine `line` names.
fn ports(line: &str) -> Vec<u16> {
    PORT.captures_iter(line)
        .filter_map(|found| found.get(1).or_else(|| found.get(2)))
        .filter_map(|port| port.as_str().parse::<u16>().ok())
        .filter(|port| *port > 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signs(text: &str) -> Signs {
        let mut signs = Signs::default();
        signs.push(text);
        signs
    }

    #[test]
    fn servers_banners_are_ready_lines() {
        for (banner, port) in [
            (
                "  \u{1b}[32m➜\u{1b}[39m  \u{1b}[1mLocal\u{1b}[22m:   \u{1b}[36mhttp://localhost:\u{1b}[1m4173\u{1b}[22m/\u{1b}[39m\n",
                Some(4173),
            ),
            ("   - Local:        http://localhost:3000\n", Some(3000)),
            ("Serving HTTP on 0.0.0.0 port 8000 (http://0.0.0.0:8000/) ...\n", Some(8000)),
            (" * Running on http://127.0.0.1:5000\n", Some(5000)),
            ("INFO:     Uvicorn running on http://127.0.0.1:8000 (Press CTRL+C to quit)\n", Some(8000)),
            ("Server listening on port 3001\n", Some(3001)),
            ("Now listening on: http://localhost:5000\n", Some(5000)),
            ("Starting development server at http://127.0.0.1:8000/\n", Some(8000)),
            ("* Listening on http://[::1]:3000\n", Some(3000)),
            ("2026/12/09 10:00:00 Listening on :8080\n", Some(8080)),
            ("Listening on 0.0.0.0:9000\n", Some(9000)),
        ] {
            let signs = signs(banner);
            assert!(signs.said.is_some(), "{banner:?}");
            assert_eq!(signs.port(), port, "{banner:?}");
        }
    }

    #[test]
    fn other_lines_are_not() {
        for line in [
            "Compiling serde v1.0.0\n",
            "test server::listening ... ok\n",
            "GET http://localhost:3000/api 200 12ms\n",
            "Local: none\n",
            "  ➜  Local:   http://localhost:4173/",
        ] {
            assert_eq!(signs(line).said, None, "{line:?}");
        }
        assert_eq!(signs("GET http://localhost:3000/api 200 12ms\n").ports, [3000], "a port it named, to look for a listener on");
    }

    #[test]
    fn a_line_split_across_reads_is_read_whole() {
        let mut signs = Signs::default();
        signs.push("vite v5.0.0 ready in 300 ms\n  ➜  Local:   http://local");
        assert_eq!(signs.said, None);
        signs.push("host:5173/\n");
        assert_eq!(signs.said.as_deref(), Some("➜  Local:   http://localhost:5173/"));
        assert_eq!(signs.port(), Some(5173));
    }

    #[test]
    fn server_handover_requires_quiescent_process_tree() {
        let limit = Duration::from_secs(20);
        assert!(is_quiescent(limit, Some(limit), limit), "quiet and idle for the full window");
        assert!(is_quiescent(Duration::from_secs(25), Some(Duration::from_secs(21)), limit));
        assert!(!is_quiescent(limit, Some(Duration::ZERO), limit), "quiet stdout but actively burning CPU");
        assert!(!is_quiescent(Duration::from_secs(25), Some(Duration::from_secs(5)), limit), "only briefly idle after recent CPU work");
        assert!(!is_quiescent(Duration::from_secs(19), Some(Duration::from_secs(20)), limit), "not quiet long enough");
        assert!(!is_quiescent(limit, None, limit), "unmeasured CPU does not assume idle");
    }
}
