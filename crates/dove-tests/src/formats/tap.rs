//! TAP (the Test Anything Protocol, versions 13 and 14) as `node --test
//! --test-reporter=tap` and other producers print it: a `1..N` plan, `ok` /
//! `not ok` test points with `# SKIP` / `# TODO` directives, YAML diagnostic
//! blocks (`  ---` … `  ...`) and subtests indented four spaces under a
//! `# Subtest: name` comment.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{Failure, Location, Outcome, resolve};

/// One test point, with what its YAML block and the lines before it said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TapResult {
    /// The test's description after its parents' (the enclosing subtests),
    /// joined with " › ".
    pub name: String,
    pub outcome: Outcome,
    /// The YAML block's `duration_ms`, or a `# time=…` directive.
    pub duration: Option<Duration>,
    /// For failed tests: the YAML block's `error` (or `message`),
    /// `expected` / `actual` (or `wanted` / `found`), and where it failed
    /// (the first frame of `stack` in a source file, else `location`).
    pub failure: Option<Failure>,
    /// Comment and other non-TAP lines printed since the previous test point.
    pub output: Vec<String>,
    /// Where the test is defined (node's `location`).
    pub location: Option<Location>,
}

/// Reads TAP a line at a time. A test point is reported when its YAML block
/// ends, or when the next line shows it has none. Suites (node's `describe`
/// blocks, marked `type: 'suite'`) only aggregate their children and are
/// not reported.
pub struct TapParser {
    cwd: PathBuf,
    plan: Option<u32>,
    /// The names of the open `# Subtest:` blocks, outermost first.
    subtests: Vec<String>,
    /// Lines for the next test point's output.
    output: Vec<String>,
    pending: Option<Pending>,
}

/// A test point waiting for its YAML block.
struct Pending {
    result: TapResult,
    /// The test point's indentation.
    indent: usize,
    /// The YAML block being read: the indentation of its `---` and its lines.
    yaml: Option<(usize, Vec<String>)>,
}

impl TapParser {
    /// A parser resolving relative paths against `cwd`.
    pub fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            plan: None,
            subtests: Vec::new(),
            output: Vec::new(),
            pending: None,
        }
    }

    /// The top-level plan (`1..N`), once it was read. Node prints it last.
    pub fn plan(&self) -> Option<u32> {
        self.plan
    }

    /// Read one line of output (without its line ending).
    pub fn line(&mut self, line: &str, out: &mut Vec<TapResult>) {
        let line = line.trim_end_matches('\r');
        let indent = indentation(line);
        let content = line[indent..].trim_end();
        if let Some(pending) = &mut self.pending {
            match &mut pending.yaml {
                Some((yaml_indent, lines)) => {
                    if content == "..." && indent == *yaml_indent {
                        self.emit(out);
                    } else {
                        lines.push(line.to_owned());
                    }
                    return;
                }
                None if content == "---" && indent >= pending.indent => {
                    pending.yaml = Some((indent, Vec::new()));
                    return;
                }
                None => self.emit(out),
            }
        }
        if content.is_empty() || content.starts_with("TAP version") || content.starts_with("pragma ") {
            return;
        }
        if let Some(count) = content.strip_prefix("1..") {
            if indent == 0 && self.plan.is_none() {
                let digits = count.split(|c: char| !c.is_ascii_digit()).next().unwrap_or("");
                self.plan = digits.parse().ok();
            }
            return;
        }
        if let Some(comment) = content.strip_prefix('#') {
            let comment = comment.strip_prefix(' ').unwrap_or(comment);
            if let Some(name) = comment.strip_prefix("Subtest") {
                let depth = indent / 4;
                self.subtests.truncate(depth);
                self.subtests.push(unescape(name.trim_start_matches(':').trim()));
            } else {
                self.output.push(comment.to_owned());
            }
            return;
        }
        match test_point(content) {
            Some(point) => self.start(point, indent),
            None => self.output.push(content.to_owned()),
        }
    }

    /// The output ended: report the test point still waiting for its YAML.
    pub fn finish(&mut self, out: &mut Vec<TapResult>) {
        if self.pending.is_some() {
            self.emit(out);
        }
        self.output.clear();
    }

    fn start(&mut self, point: Point<'_>, indent: usize) {
        let depth = indent / 4;
        let parents = &self.subtests[..depth.min(self.subtests.len())];
        let description = unescape(point.description);
        let mut name = String::new();
        for part in parents.iter().map(String::as_str).chain([description.as_str()]) {
            if part.is_empty() {
                continue;
            }
            if !name.is_empty() {
                name.push_str(" › ");
            }
            name.push_str(part);
        }
        self.subtests.truncate(depth);
        let outcome = match point.directive {
            Some(Directive::Skip | Directive::Todo) => Outcome::Skipped,
            _ if point.ok => Outcome::Passed,
            _ => Outcome::Failed,
        };
        let duration = match point.directive {
            Some(Directive::Time(duration)) => Some(duration),
            _ => None,
        };
        self.pending = Some(Pending {
            result: TapResult {
                name,
                outcome,
                duration,
                failure: None,
                output: std::mem::take(&mut self.output),
                location: None,
            },
            indent,
            yaml: None,
        });
    }

    fn emit(&mut self, out: &mut Vec<TapResult>) {
        let Some(Pending { mut result, yaml, .. }) = self.pending.take() else { return };
        let mut suite = false;
        let mut failure = Failure::default();
        let mut stack = None;
        if let Some((base, lines)) = yaml {
            for (key, value) in yaml_fields(&lines, base) {
                let Some(value) = value else { continue };
                match key {
                    "duration_ms" => result.duration = value.parse::<f64>().ok().and_then(millis),
                    "type" => suite = value == "suite",
                    "location" => result.location = location(&value, &self.cwd),
                    "error" | "message" if failure.message.is_empty() => failure.message = value,
                    "expected" | "wanted" if failure.expected.is_none() => failure.expected = Some(value),
                    "actual" | "found" if failure.actual.is_none() => failure.actual = Some(value),
                    "stack" => stack = Some(value),
                    _ => {}
                }
            }
        }
        if suite {
            return;
        }
        if result.outcome == Outcome::Failed {
            failure.location = stack
                .and_then(|stack| stack_location(&stack, &self.cwd))
                .or_else(|| result.location.clone());
            if failure.message.is_empty() {
                failure.message = "failed".into();
            }
            result.failure = Some(failure);
        }
        out.push(result);
    }
}

/// A test point line, split up.
struct Point<'a> {
    ok: bool,
    description: &'a str,
    directive: Option<Directive>,
}

enum Directive {
    Skip,
    Todo,
    /// `# time=12.5ms` (node-tap).
    Time(Duration),
}

/// `ok 3 - adds numbers # SKIP not ready`, split up.
fn test_point(content: &str) -> Option<Point<'_>> {
    let (ok, rest) = if let Some(rest) = content.strip_prefix("not ok") {
        (false, rest)
    } else {
        (true, content.strip_prefix("ok")?)
    };
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let rest = rest.trim_start().trim_start_matches(|c: char| c.is_ascii_digit()).trim_start();
    let rest = rest.strip_prefix('-').unwrap_or(rest).trim_start();
    let (description, directive) = match directive_start(rest) {
        Some(at) => {
            let text = rest[at + 1..].trim();
            let word_end = text.find(|c: char| c.is_whitespace()).unwrap_or(text.len());
            let word = text[..word_end].to_ascii_lowercase();
            let directive = if word.starts_with("skip") {
                Some(Directive::Skip)
            } else if word.starts_with("todo") {
                Some(Directive::Todo)
            } else {
                text.strip_prefix("time=").and_then(time).map(Directive::Time)
            };
            match directive {
                Some(directive) => (rest[..at].trim_end(), Some(directive)),
                None => (rest, None),
            }
        }
        None => (rest, None),
    };
    Some(Point {
        ok,
        description,
        directive,
    })
}

/// Where the directive of a description starts: its last `#` that isn't
/// escaped.
fn directive_start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut found = None;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 1,
            b'#' => found = Some(index),
            _ => {}
        }
        index += 1;
    }
    found
}

/// `12.5ms` or `1.2s`.
fn time(text: &str) -> Option<Duration> {
    let text = text.split_whitespace().next()?;
    if let Some(ms) = text.strip_suffix("ms") {
        ms.parse().ok().and_then(millis)
    } else {
        let seconds: f64 = text.strip_suffix('s').unwrap_or(text).parse().ok()?;
        millis(seconds * 1000.0)
    }
}

fn millis(ms: f64) -> Option<Duration> {
    (ms.is_finite() && ms >= 0.0).then(|| Duration::from_secs_f64(ms / 1000.0))
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

/// A description or name with TAP's escapes (`\\`, `\#`, `\n`) undone.
fn unescape(text: &str) -> String {
    if !text.contains('\\') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some(next @ ('\\' | '#')) => out.push(next),
            Some(next) => {
                out.push('\\');
                out.push(next);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// The top-level `key: value` pairs of a YAML block whose `---` was indented
/// `base`. Block scalars (`|-`) and nested mappings come back as their text,
/// dedented; `~` and `null` as `None`. Quoted scalars are unquoted, with
/// node's backslash escapes (`'C:\\src'`) undone.
fn yaml_fields(lines: &[String], base: usize) -> Vec<(&str, Option<String>)> {
    let mut fields = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = &lines[index];
        index += 1;
        let indent = indentation(line);
        if indent != base || line.trim().is_empty() {
            continue;
        }
        let content = line[indent..].trim_end();
        let Some((key, rest)) = content.split_once(':') else { continue };
        let rest = rest.trim();
        let start = index;
        while index < lines.len() && (lines[index].trim().is_empty() || indentation(&lines[index]) > base) {
            index += 1;
        }
        let children = &lines[start..index];
        let value = if rest.is_empty() || rest.starts_with('|') {
            Some(dedent(children, "\n"))
        } else if rest.starts_with('>') {
            Some(dedent(children, " "))
        } else if rest == "~" || rest == "null" {
            None
        } else if let Some(quoted) = rest.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\'')) {
            Some(single_quoted(quoted))
        } else if rest.starts_with('"') {
            Some(serde_json::from_str::<String>(rest).unwrap_or_else(|_| rest.trim_matches('"').to_owned()))
        } else {
            Some(rest.to_owned())
        };
        fields.push((key.trim(), value));
    }
    fields
}

/// `lines` with their common indentation removed, joined with `separator`,
/// trailing blank lines dropped.
fn dedent(lines: &[String], separator: &str) -> String {
    let common = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| indentation(line))
        .min()
        .unwrap_or(0);
    let end = lines.iter().rposition(|line| !line.trim().is_empty()).map_or(0, |at| at + 1);
    let mut text = String::new();
    for (index, line) in lines[..end].iter().enumerate() {
        if index > 0 {
            text.push_str(separator);
        }
        text.push_str(line.get(common..).unwrap_or("").trim_end());
    }
    text
}

/// A single-quoted YAML scalar: `''` is a quote, and node's JavaScript-style
/// escapes (`\\`, `\'`, `\n`) are undone.
fn single_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if chars.peek() == Some(&'\'') => {
                chars.next();
                out.push('\'');
            }
            '\\' => match chars.peek().copied() {
                Some(next @ ('\\' | '\'' | '"')) => {
                    chars.next();
                    out.push(next);
                }
                Some('n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('t') => {
                    chars.next();
                    out.push('\t');
                }
                _ => out.push('\\'),
            },
            _ => out.push(c),
        }
    }
    out
}

/// `path:line:col` (or `path:line`) resolved against `cwd`.
pub(crate) fn location(text: &str, cwd: &Path) -> Option<Location> {
    let text = text.trim();
    let text = text.strip_prefix("file:///").unwrap_or(text);
    let (rest, last) = text.rsplit_once(':')?;
    let last: u32 = last.parse().ok()?;
    let (path, line, col) = match rest.rsplit_once(':') {
        Some((path, line)) if !path.is_empty() && line.bytes().all(|b| b.is_ascii_digit()) && !line.is_empty() => {
            (path, line.parse().ok()?, last)
        }
        _ => (rest, last, 0),
    };
    if path.is_empty() || path.starts_with("node:") || path.contains('<') {
        return None;
    }
    Some(Location::new(resolve(cwd, path), line, col))
}

/// The first frame of a JavaScript stack (`at fn (path:line:col)`,
/// `at path:line:col`, or node's TAP form without `at`) that is in a source
/// file: not in node's internals or `node_modules`.
pub(crate) fn stack_location(stack: &str, cwd: &Path) -> Option<Location> {
    stack.lines().find_map(|frame| {
        let frame = frame.trim();
        let frame = frame.strip_prefix("at ").unwrap_or(frame);
        let place = match (frame.rfind('('), frame.strip_suffix(')')) {
            (Some(open), Some(inner)) => &inner[open + 1..],
            _ => frame,
        };
        if place.contains("node_modules") || place.starts_with("node:") || place.starts_with("internal/") {
            return None;
        }
        location(place, cwd)
    })
}

#[cfg(test)]
mod tests {
    //! `node-math.tap` and `node-syntax-error.tap` are real `node --test
    //! --test-reporter=tap` output (node 24) for `fixtures/node/math.test.js`
    //! and a file with a syntax error.

    use super::*;

    fn parse(text: &str) -> (Vec<TapResult>, Option<u32>) {
        let mut parser = TapParser::new(Path::new("C:/work"));
        let mut out = Vec::new();
        for line in text.lines() {
            parser.line(line, &mut out);
        }
        parser.finish(&mut out);
        (out, parser.plan())
    }

    fn named<'a>(results: &'a [TapResult], name: &str) -> &'a TapResult {
        results
            .iter()
            .find(|result| result.name == name)
            .unwrap_or_else(|| panic!("no result {name}"))
    }

    #[test]
    fn node_results_with_subtests_and_no_suites() {
        let (results, plan) = parse(include_str!("../../fixtures/tap/node-math.tap"));
        assert_eq!(plan, Some(6));
        let names: Vec<&str> = results.iter().map(|result| result.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "adds numbers",
                "totals the cart",
                "skipped one",
                "todo one",
                "orders › creates an order",
                "orders › refunds › refunds in full",
                "parent with subtests › first child",
                "parent with subtests › second child",
                "parent with subtests",
            ]
        );
        let outcomes: Vec<Outcome> = results.iter().map(|result| result.outcome).collect();
        use Outcome::*;
        assert_eq!(outcomes, [Passed, Failed, Skipped, Skipped, Passed, Failed, Passed, Failed, Failed]);
        assert_eq!(named(&results, "adds numbers").output, ["computing total"]);
    }

    #[test]
    fn node_failure_details() {
        /// The line and column of a location in `math.test.js`, which node
        /// names by its absolute path: `C:\…`, only a path on Windows.
        fn place(location: Option<&Location>) -> Option<(u32, u32)> {
            let location = location?;
            #[cfg(windows)]
            assert_eq!(location.path, Path::new(r"C:\Users\dev\AppData\Local\Temp\dove-script-fixtures\nodet\test\math.test.js"));
            Some((location.line, location.col))
        }
        let (results, _) = parse(include_str!("../../fixtures/tap/node-math.tap"));
        let total = named(&results, "totals the cart");
        assert!(total.duration.is_some_and(|d| d > Duration::from_millis(1) && d < Duration::from_millis(10)));
        assert_eq!(place(total.location.as_ref()), Some((8, 1)));
        let failure = total.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "Expected values to be strictly equal:\n\n9976 !== 10000");
        assert_eq!(failure.expected.as_deref(), Some("10000"));
        assert_eq!(failure.actual.as_deref(), Some("9976"));
        assert_eq!(place(failure.location.as_ref()), Some((10, 10)));

        let refund = named(&results, "orders › refunds › refunds in full").failure.clone().expect("failure");
        assert_eq!(refund.expected.as_deref(), Some("a: 2"));
        assert_eq!(refund.actual.as_deref(), Some("a: 1"));
        assert_eq!(place(refund.location.as_ref()), Some((23, 14)));

        let child = named(&results, "parent with subtests › second child").failure.clone().expect("failure");
        assert_eq!(child.message, "boom");
        assert_eq!(place(child.location.as_ref()), Some((31, 11)));
    }

    #[test]
    fn file_that_fails_to_load() {
        let (results, _) = parse(include_str!("../../fixtures/tap/node-syntax-error.tap"));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, r"bad\broken.test.js");
        assert_eq!(results[0].outcome, Outcome::Failed);
        assert!(results[0].output.iter().any(|line| line == "SyntaxError: Unexpected token ';'"));
        assert_eq!(results[0].failure.as_ref().map(|f| f.message.as_str()), Some("test failed"));
    }

    #[test]
    fn plain_tap_with_directives_and_bare_results() {
        let text = "TAP version 14\n1..4\n# starting\nok 1 - first\nnot ok 2 - second \\# hash # TODO later\nok 3 # skip no db\nnot ok 4 - fourth # time=12.5ms\n# tests 4\n";
        let (results, plan) = parse(text);
        assert_eq!(plan, Some(4));
        assert_eq!(results.len(), 4);
        assert_eq!(results[0].output, ["starting"]);
        assert_eq!(results[1].name, "second # hash");
        assert_eq!(results[1].outcome, Outcome::Skipped);
        assert_eq!((results[2].name.as_str(), results[2].outcome), ("", Outcome::Skipped));
        assert_eq!(results[3].outcome, Outcome::Failed);
        assert_eq!(results[3].duration, Some(Duration::from_micros(12_500)));
        assert_eq!(results[3].failure.as_ref().map(|f| f.message.as_str()), Some("failed"));
    }

    #[test]
    fn locations() {
        let cwd = Path::new("/work");
        assert_eq!(location("src/a.js:3:7", cwd), Some(Location::new("/work/src/a.js", 3, 7)));
        assert_eq!(location("src/a.js:3", cwd), Some(Location::new("/work/src/a.js", 3, 0)));
        assert_eq!(location("node:internal/test:12:3", cwd), None);
        let stack = "    at Object.<anonymous> (node_modules/x/y.js:1:1)\n    at /work/t.test.js:4:2";
        assert_eq!(stack_location(stack, cwd), Some(Location::new("/work/t.test.js", 4, 2)));
    }
}
