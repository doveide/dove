//! Fold-structured linear pipeline output classifier (`format.weights` +
//! `format.transforms`).
//!
//! Pure-Rust, microsecond-latency, explainable per token, and strictly scoped
//! to output highlighting and context truncation — never used for security or
//! permission allow/deny decisions.

use std::{collections::HashMap, path::Path, sync::LazyLock};

const DEFAULT_WEIGHTS: &str = include_str!("format.weights");
const DEFAULT_TRANSFORMS: &str = include_str!("format.transforms");

/// Classified shape of a shell command's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputKind {
    Plain,
    File(Option<String>),
    Rows(Option<String>),
    Numbered(Option<String>),
    Diff,
    Json,
    Markdown,
    Paths,
    Matches,
    Summary,
    TestOutput,
}

impl OutputKind {
    /// Short badge label for the agent console UI (None for plain text).
    pub fn badge(&self) -> Option<String> {
        match self {
            Self::Plain => None,
            Self::File(Some(ext)) | Self::Rows(Some(ext)) | Self::Numbered(Some(ext)) => Some(ext.clone()),
            Self::File(None) => Some("file".into()),
            Self::Rows(None) => Some("rows".into()),
            Self::Numbered(None) => Some("lines".into()),
            Self::Diff => Some("diff".into()),
            Self::Json => Some("json".into()),
            Self::Markdown => Some("md".into()),
            Self::Paths => Some("paths".into()),
            Self::Matches => Some("matches".into()),
            Self::Summary => Some("summary".into()),
            Self::TestOutput => Some("tests".into()),
        }
    }

    fn from_label(label: &str, ext: Option<String>) -> Self {
        match label {
            "diff" => Self::Diff,
            "json" => Self::Json,
            "markdown" => Self::Markdown,
            "paths" => Self::Paths,
            "matches" => Self::Matches,
            "summary" => Self::Summary,
            "test-output" => Self::TestOutput,
            "file" => Self::File(ext),
            "rows" => Self::Rows(ext),
            "numbered" => Self::Numbered(ext),
            _ => Self::Plain,
        }
    }
}

/// Compositional transform applied by a downstream pipeline stage (`| stage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transform {
    Keep,
    Select,
    Number,
    CutStart,
    Context,
    Source,
    Destroy,
}

impl Transform {
    fn from_label(label: &str) -> Self {
        match label {
            "keep" => Self::Keep,
            "select" => Self::Select,
            "number" => Self::Number,
            "cutstart" => Self::CutStart,
            "context" => Self::Context,
            "source" => Self::Source,
            _ => Self::Destroy,
        }
    }
}

/// One contributing feature row in an explainable classification trace.
#[derive(Clone, Debug, PartialEq)]
pub struct TraceContribution {
    pub stage: usize,
    pub feature: String,
    pub label: String,
    pub weight: f32,
}

/// Full explainable classification result.
#[derive(Clone, Debug)]
pub struct Classification {
    pub kind: OutputKind,
    pub stages: usize,
    pub trace: Vec<TraceContribution>,
}

/// Parsed sparse linear weight table: `feature -> [(label, weight)]`.
#[derive(Clone, Debug, Default)]
pub struct WeightTable {
    entries: HashMap<String, Vec<(String, f32)>>,
}

impl WeightTable {
    pub fn parse(raw: &str) -> Self {
        let mut table = Self::default();
        table.merge_str(raw);
        table
    }

    pub fn merge_str(&mut self, raw: &str) {
        for line in raw.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(feat), Some(label), Some(w_str)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let Ok(weight) = w_str.parse::<f32>() else { continue };
            if !weight.is_finite() {
                continue;
            }
            let bucket = self.entries.entry(feat.to_owned()).or_default();
            if let Some(existing) = bucket.iter_mut().find(|(l, _)| l == label) {
                existing.1 = weight;
            } else {
                bucket.push((label.to_owned(), weight));
            }
        }
    }

    fn score(&self, features: &[String], stage: usize, mut trace: Option<&mut Vec<TraceContribution>>) -> String {
        let mut totals: HashMap<&str, f32> = HashMap::new();
        for feat in features {
            let Some(rows) = self.entries.get(feat.as_str()) else { continue };
            for (label, weight) in rows {
                *totals.entry(label.as_str()).or_insert(0.0) += *weight;
                if let Some(ref mut out) = trace {
                    out.push(TraceContribution { stage, feature: feat.clone(), label: label.clone(), weight: *weight });
                }
            }
        }
        totals
            .into_iter()
            .max_by(|(la, va), (lb, vb)| va.total_cmp(vb).then_with(|| lb.cmp(la)))
            .map_or_else(|| "plain".to_owned(), |(label, _)| label.to_owned())
    }
}

/// Compiled fold classifier (source weights + pipeline transform weights).
pub struct FoldClassifier {
    source: WeightTable,
    transforms: WeightTable,
}

impl FoldClassifier {
    pub fn builtin() -> Self {
        #[cfg(test)]
        {
            // Skip host dotfiles under `#[cfg(test)]` so unit tests are deterministic.
            Self { source: WeightTable::parse(DEFAULT_WEIGHTS), transforms: WeightTable::parse(DEFAULT_TRANSFORMS) }
        }
        #[cfg(not(test))]
        {
            let mut source = WeightTable::parse(DEFAULT_WEIGHTS);
            let mut transforms = WeightTable::parse(DEFAULT_TRANSFORMS);
            // Optional portable user dotfile overrides (`~/.config/dove/models/format.*`).
            if let Some(cfg) = dove_os::paths::config_dir() {
                let models_dir = cfg.join("dove").join("models");
                if let Ok(extra) = std::fs::read_to_string(models_dir.join("format.weights")) {
                    source.merge_str(&extra);
                }
                if let Ok(extra) = std::fs::read_to_string(models_dir.join("format.transforms")) {
                    transforms.merge_str(&extra);
                }
            }
            Self { source, transforms }
        }
    }

    pub fn classify(&self, command: &str) -> Classification {
        let mut trace = Vec::new();
        let (kind, stages) = self.classify_inner(command, Some(&mut trace));
        Classification { kind, stages, trace }
    }

    /// Trace-free fast path returning only the classified [`OutputKind`]
    /// without allocating a `Vec<TraceContribution>` (for hot UI render loops).
    pub fn classify_kind(&self, command: &str) -> OutputKind {
        self.classify_inner(command, None).0
    }

    fn classify_inner(&self, command: &str, mut trace: Option<&mut Vec<TraceContribution>>) -> (OutputKind, usize) {
        // Use the last compound segment (`&&`, `;`, `||`) because its stdout is
        // the dominant output shown to the user and model.
        let segment = last_compound_segment(command);
        let stages = split_pipeline(segment);
        if stages.is_empty() {
            return (OutputKind::Plain, 0);
        }
        let (first_feats, first_ext) = extract_stage_features(stages[0]);
        let first_label = self.source.score(&first_feats, 0, trace.as_deref_mut());
        let mut state = OutputKind::from_label(&first_label, first_ext);

        for (idx, stage) in stages.iter().enumerate().skip(1) {
            let (feats, ext) = extract_stage_features(stage);
            let t_label = self.transforms.score(&feats, idx, trace.as_deref_mut());
            let transform = Transform::from_label(&t_label);
            let next_source = if transform == Transform::Source {
                let s_label = self.source.score(&feats, idx, trace.as_deref_mut());
                Some(OutputKind::from_label(&s_label, ext))
            } else {
                None
            };
            state = fold_transform(state, transform, next_source);
        }
        (state, stages.len())
    }
}

static CLASSIFIER: LazyLock<FoldClassifier> = LazyLock::new(FoldClassifier::builtin);

/// Classify a shell command line in microseconds using the compiled fold model.
pub fn classify_command(command: &str) -> Classification {
    CLASSIFIER.classify(command)
}

/// Trace-free fast path returning only the [`OutputKind`] for `command`.
pub fn classify_kind(command: &str) -> OutputKind {
    CLASSIFIER.classify_kind(command)
}

/// Compositional left-fold step: `(running_state, transform) -> new_state`.
fn fold_transform(state: OutputKind, transform: Transform, next_source: Option<OutputKind>) -> OutputKind {
    match transform {
        Transform::Keep => state,
        Transform::Destroy => OutputKind::Plain,
        Transform::Source => next_source.unwrap_or(OutputKind::Plain),
        Transform::Select => match state {
            OutputKind::File(ext) | OutputKind::Rows(ext) => OutputKind::Rows(ext),
            OutputKind::Numbered(ext) => OutputKind::Numbered(ext),
            OutputKind::Diff => OutputKind::Diff,
            OutputKind::Paths => OutputKind::Paths,
            OutputKind::Matches => OutputKind::Matches,
            OutputKind::TestOutput => OutputKind::TestOutput,
            OutputKind::Json => OutputKind::Json,
            _ => OutputKind::Matches,
        },
        Transform::Number => match state {
            OutputKind::File(ext) | OutputKind::Rows(ext) | OutputKind::Numbered(ext) => OutputKind::Numbered(ext),
            other => other,
        },
        Transform::Context => match state {
            OutputKind::File(ext) | OutputKind::Rows(ext) => OutputKind::Rows(ext),
            other => other,
        },
        Transform::CutStart => match state {
            OutputKind::Numbered(ext) => OutputKind::Rows(ext),
            OutputKind::Matches => OutputKind::Plain,
            other => other,
        },
    }
}

/// Split a shell command by unquoted top-level pipes `|` (ignoring `||`).
pub(crate) fn split_pipeline(segment: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = segment.as_bytes();
    let mut start = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut escape = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escape {
            escape = false;
            i += 1;
            continue;
        }
        if b == b'\\' && quote != Some(b'\'') {
            escape = true;
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'|' {
            if bytes.get(i + 1) == Some(&b'|') {
                i += 2;
                continue;
            }
            let part = segment[start..i].trim();
            if !part.is_empty() {
                out.push(part);
            }
            start = i + 1;
        }
        i += 1;
    }
    let tail = segment[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Take the final significant segment after `&&`, `;`, or `||` outside quotes.
fn last_compound_segment(command: &str) -> &str {
    let bytes = command.as_bytes();
    let mut last = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut escape = false;
    let mut segments: Vec<&str> = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if escape {
            escape = false;
            i += 1;
            continue;
        }
        if b == b'\\' && quote != Some(b'\'') {
            escape = true;
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        let sep_len = if b == b';' {
            1
        } else if (b == b'&' && bytes.get(i + 1) == Some(&b'&')) || (b == b'|' && bytes.get(i + 1) == Some(&b'|')) {
            2
        } else {
            0
        };
        if sep_len > 0 {
            let s = command[last..i].trim();
            if !s.is_empty() {
                segments.push(s);
            }
            i += sep_len;
            last = i;
            continue;
        }
        i += 1;
    }
    let tail = command[last..].trim();
    if !tail.is_empty() {
        segments.push(tail);
    }
    // Prefer the last non-`cd` / non-`export` / non-`echo` segment if available.
    segments
        .iter()
        .rev()
        .copied()
        .find(|seg| {
            let first = seg.split_whitespace().next().unwrap_or("");
            !matches!(first, "cd" | "export" | "true" | "echo")
        })
        .or_else(|| segments.last().copied())
        .unwrap_or(command.trim())
}

/// Extract deterministic named clues from a single pipeline stage.
fn extract_stage_features(stage: &str) -> (Vec<String>, Option<String>) {
    let mut feats = vec!["bias".to_owned()];
    let tokens = shell_tokens(stage);
    // Skip leading env assignments (`FOO=1`) and wrappers (`env`, `time`, `command`, `sudo`, `npx`, `timeout 30`).
    let mut idx = 0;
    while idx < tokens.len() {
        let t = tokens[idx].as_str();
        if t.contains('=') && !t.starts_with('-') && !t.starts_with('/') {
            idx += 1;
            continue;
        }
        if matches!(t, "env" | "time" | "command" | "sudo" | "npx" | "nice") {
            idx += 1;
            continue;
        }
        if t == "timeout" {
            idx += 2;
            continue;
        }
        break;
    }
    let Some(raw_cmd) = tokens.get(idx) else {
        return (feats, None);
    };
    let cmd = Path::new(raw_cmd).file_name().and_then(|n| n.to_str()).unwrap_or(raw_cmd).to_ascii_lowercase();
    feats.push(format!("cmd={cmd}"));

    let mut subcommand: Option<String> = None;
    let mut ext: Option<String> = None;
    let mut i = idx + 1;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "2>&1" || tok == "1>&2" {
            i += 1;
            continue;
        }
        if tok.starts_with("--") {
            if let Some((flag, val)) = tok.split_once('=') {
                let val_lower = val.to_ascii_lowercase();
                feats.push(format!("cmdflag={cmd}:{flag}={val_lower}"));
                feats.push(format!("cmdflag={cmd}:{flag}"));
            } else {
                feats.push(format!("cmdflag={cmd}:{tok}"));
                if matches!(tok, "--message-format" | "--format")
                    && let Some(next_val) = tokens.get(i + 1).filter(|v| !v.starts_with('-'))
                {
                    feats.push(format!("cmdflag={cmd}:{tok}={}", next_val.to_ascii_lowercase()));
                    i += 2;
                    continue;
                }
            }
        } else if tok.starts_with('-') && tok.len() > 1 {
            // Handle short flags including combined ones like `-rn`.
            if tok.len() == 2 {
                feats.push(format!("cmdflag={cmd}:{tok}"));
            } else {
                for ch in tok[1..].chars() {
                    if ch.is_ascii_alphabetic() {
                        feats.push(format!("cmdflag={cmd}:-{ch}"));
                    }
                }
            }
            // Skip argument of flags like `-C dir` on git.
            if cmd == "git" && matches!(tok, "-C" | "-c") {
                i += 2;
                continue;
            }
        } else if subcommand.is_none() && matches!(cmd.as_str(), "git" | "cargo" | "go" | "npm" | "pnpm" | "bun" | "dotnet") {
            // Skip `+nightly` toolchain override on cargo.
            if cmd == "cargo" && tok.starts_with('+') {
                i += 1;
                continue;
            }
            let sub = tok.to_ascii_lowercase();
            feats.push(format!("sub={cmd}:{sub}"));
            subcommand = Some(sub);
        } else if ext.is_none()
            && let Some(e) = file_extension(tok)
        {
            feats.push(format!("ext={e}"));
            feats.push("has_ext=1".to_owned());
            ext = Some(e);
        }
        i += 1;
    }
    (feats, ext)
}

fn file_extension(tok: &str) -> Option<String> {
    let clean = tok.trim_matches(['"', '\'']);
    if clean.starts_with("http://") || clean.starts_with("https://") {
        return None;
    }
    let ext = Path::new(clean).extension()?.to_str()?.to_ascii_lowercase();
    (1..=10).contains(&ext.len()).then_some(ext)
}

fn shell_tokens(stage: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = stage.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn pipeline_fold_transforms_match_compositional_semantics() {
        // git diff | head keeps Diff; git diff | wc -l destroys to Plain.
        let keep = classify_command("git diff | head -n 40");
        assert_eq!(keep.kind, OutputKind::Diff);
        assert_eq!(keep.stages, 2);
        assert!(!keep.trace.is_empty(), "explainable trace is populated");

        let destroyed = classify_command("git diff | wc -l");
        assert_eq!(destroyed.kind, OutputKind::Plain);

        // cat main.rs | grep fn -> Rows(rs) -> | head -n 5 -> Rows(rs) -> | wc -l -> Plain.
        assert_eq!(classify_command("cat src/main.rs").kind, OutputKind::File(Some("rs".into())));
        assert_eq!(classify_command("cat src/main.rs | grep fn").kind, OutputKind::Rows(Some("rs".into())));
        assert_eq!(classify_command("cat src/main.rs | grep fn | head -n 5").kind, OutputKind::Rows(Some("rs".into())));
        assert_eq!(classify_command("cat src/main.rs | grep fn | wc -l").kind, OutputKind::Plain);
        assert_eq!(classify_command("cat src/main.rs | nl").kind, OutputKind::Numbered(Some("rs".into())));

        // Source transform: curl | jq . becomes Json, while jq -r yields Plain!
        assert_eq!(classify_command("curl -s https://api.example.com | jq .").kind, OutputKind::Json);
        assert_eq!(classify_kind("jq -r .version package.json"), OutputKind::Plain);
        // Downstream rg -n and rg -C beat `select` to reach Number / Context transforms.
        assert_eq!(classify_kind("cat src/main.rs | rg -n fn"), OutputKind::Numbered(Some("rs".into())));
        assert_eq!(classify_kind("cat src/main.rs | rg -C 2 fn"), OutputKind::Rows(Some("rs".into())));
        // Value-sensitive flags do not falsely classify non-json values as JSON.
        assert_eq!(classify_kind("cargo check --message-format=short"), OutputKind::TestOutput);
        assert_eq!(classify_kind("cargo check --message-format=json"), OutputKind::Json);
        assert_eq!(classify_kind("pip list --format=columns"), OutputKind::Plain);
        assert_eq!(classify_kind("pip list --format=json"), OutputKind::Json);
        // Non-finite weights in overrides are ignored cleanly.
        let mut wt = WeightTable::default();
        wt.merge_str("cmd=foo diff NaN\ncmd=foo json inf\ncmd=foo summary 5.0\n");
        assert_eq!(wt.score(&["cmd=foo".to_owned()], 0, None), "summary");
    }

    #[test]
    fn held_out_real_dove_shell_corpus_hits_high_precision_and_microsecond_latency() {
        let corpus: &[(&str, OutputKind)] = &[
            ("git diff", OutputKind::Diff),
            ("git diff --stat", OutputKind::Summary),
            ("git diff --name-only", OutputKind::Paths),
            ("git diff HEAD~1 | head -n 80", OutputKind::Diff),
            ("git diff HEAD~1 | wc -l", OutputKind::Plain),
            ("git show abc1234", OutputKind::Diff),
            ("git show --stat abc1234", OutputKind::Summary),
            ("git status -s", OutputKind::Summary),
            ("git log --oneline -n 20", OutputKind::Summary),
            ("git ls-files", OutputKind::Paths),
            ("git grep TODO", OutputKind::Matches),
            ("rg -n 'Stamina' src/", OutputKind::Matches),
            ("rg --files src/", OutputKind::Paths),
            ("rg -l 'Renderer' src/", OutputKind::Paths),
            ("rg -c 'pub fn' src/", OutputKind::Summary),
            ("grep -rn 'error' logs/ | head -n 30", OutputKind::Matches),
            ("find . -name '*.rs'", OutputKind::Paths),
            ("fd -e glb assets/", OutputKind::Paths),
            ("ls -la crates/", OutputKind::Paths),
            ("cat Cargo.toml", OutputKind::File(Some("toml".into()))),
            ("cat -n src/combat.rs", OutputKind::Numbered(Some("rs".into()))),
            ("head -n 50 README.md", OutputKind::Markdown),
            ("cat metrics.json", OutputKind::Json),
            ("cat metrics.json | jq .totals", OutputKind::Json),
            ("gh pr view 514 --json state,url", OutputKind::Json),
            ("cargo test --workspace", OutputKind::TestOutput),
            ("cargo test --lib | tail -n 40", OutputKind::TestOutput),
            ("cargo clippy --all-targets -- -D warnings", OutputKind::TestOutput),
            ("cargo check", OutputKind::TestOutput),
            ("cargo build --release", OutputKind::TestOutput),
            ("pytest -q tests/", OutputKind::TestOutput),
            ("npm test", OutputKind::TestOutput),
            ("go test ./...", OutputKind::TestOutput),
            ("jq -r '.name' package.json", OutputKind::Plain),
            ("cargo check --message-format=json", OutputKind::Json),
            ("cd app && cargo test --lib", OutputKind::TestOutput),
            ("echo hello world", OutputKind::Plain),
            ("pwd", OutputKind::Plain),
            ("wc -l src/*.rs", OutputKind::Summary),
            ("cat src/boss.rs | grep pub | head -n 10", OutputKind::Rows(Some("rs".into()))),
        ];

        let started = Instant::now();
        for (cmd, expected) in corpus {
            let got = classify_command(cmd);
            assert_eq!(got.kind, *expected, "misclassified `{cmd}`");
            assert_eq!(classify_kind(cmd), *expected, "fast-path mismatch for `{cmd}`");
        }
        let elapsed = started.elapsed();
        assert!(elapsed.as_millis() < 50, "40 classifications should run in microseconds/low-ms, took {elapsed:?}");
    }
}
