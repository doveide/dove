//! JUnit XML reports (pytest's `--junitxml`, CTest's `--output-junit`,
//! Maven Surefire and the many tools that copy them): `<testsuites>` /
//! nested `<testsuite>` elements holding `<testcase>`s with their
//! `<failure>`, `<error>`, `<skipped>`, `<system-out>` and `<system-err>`.
//! Also the helpers runners that read report files share: where to put the
//! report, and how to get expected/actual values and a failure location out
//! of an assertion message.

use std::{
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use regex::Regex;

use crate::{Failure, Location, Outcome, resolve};

/// One `<testcase>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JunitCase {
    /// The name of the innermost `<testsuite>` it is in.
    pub suite: String,
    pub classname: String,
    pub name: String,
    /// The `file` attribute, resolved against the base folder.
    pub file: Option<PathBuf>,
    /// The `line` attribute, as the report gives it (pytest's is 0-based).
    pub line: Option<u32>,
    pub outcome: Outcome,
    pub duration: Option<Duration>,
    /// For failures and errors: the message (the `message` attribute and
    /// the element's text), expected/actual values when the message shows
    /// them, and where it failed (a `path:line:` line in the text or the
    /// output, else the `file` / `line` attributes).
    pub failure: Option<Failure>,
    /// `<system-out>` and `<system-err>`, a line per entry, after a skip's
    /// reason.
    pub output: Vec<String>,
}

/// The test cases of a JUnit XML report, in document order; relative paths
/// resolve against `base`.
pub fn parse(xml: &str, base: &Path) -> Result<Vec<JunitCase>, String> {
    let document = roxmltree::Document::parse(xml).map_err(|err| format!("could not read the JUnit report: {err}"))?;
    let mut cases = Vec::new();
    walk(document.root_element(), "", base, &mut cases);
    Ok(cases)
}

fn walk(node: roxmltree::Node<'_, '_>, suite: &str, base: &Path, cases: &mut Vec<JunitCase>) {
    match node.tag_name().name() {
        "testcase" => cases.push(case(node, suite, base)),
        "testsuite" | "testsuites" => {
            let suite = match node.tag_name().name() {
                "testsuite" => node.attribute("name").unwrap_or(suite),
                _ => suite,
            };
            for child in node.children().filter(roxmltree::Node::is_element) {
                walk(child, suite, base, cases);
            }
        }
        _ => {}
    }
}

fn case(node: roxmltree::Node<'_, '_>, suite: &str, base: &Path) -> JunitCase {
    let file = node.attribute("file").filter(|file| !file.is_empty()).map(|file| resolve(base, file));
    let line = node.attribute("line").and_then(|line| line.trim().parse().ok());
    let duration = node
        .attribute("time")
        .and_then(|time| time.replace(',', "").trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(Duration::from_secs_f64);
    // CTest marks disabled and not-run tests by status alone.
    let mut outcome = match node.attribute("status") {
        Some("notrun" | "disabled" | "skipped") => Outcome::Skipped,
        _ => Outcome::Passed,
    };
    let mut failure: Option<(String, String)> = None;
    let mut output = Vec::new();
    for child in node.children().filter(roxmltree::Node::is_element) {
        match child.tag_name().name() {
            "failure" | "error" => {
                outcome = Outcome::Failed;
                let message = child.attribute("message").unwrap_or("").trim().to_owned();
                let text = text(child);
                match &mut failure {
                    None => failure = Some((message, text)),
                    // A test that failed and then errored in teardown.
                    Some((_, first)) => {
                        first.push('\n');
                        first.push_str(&text);
                    }
                }
            }
            "skipped" if outcome != Outcome::Failed => {
                let reason = child.attribute("message").map(str::trim).filter(|reason| !reason.is_empty());
                // pytest reports an expected failure (xfail) as skipped.
                if child.attribute("type") == Some("pytest.xfail") {
                    outcome = Outcome::Passed;
                    output.extend(reason.map(|reason| format!("xfail: {reason}")));
                } else {
                    outcome = Outcome::Skipped;
                    output.extend(reason.map(str::to_owned));
                }
            }
            "system-out" | "system-err" => output.extend(text(child).lines().map(str::to_owned)),
            _ => {}
        }
    }
    let failure = failure.map(|(message, text)| {
        let (expected, actual) = assertion_values(&message)
            .or_else(|| assertion_values(&text))
            .map_or((None, None), |(expected, actual)| (Some(expected), Some(actual)));
        let location = text_location(&text, base)
            .or_else(|| output.iter().rev().find_map(|line| line_location(line, base)))
            .or_else(|| file.clone().map(|file| Location::new(file, line.unwrap_or(0), 0)));
        let text = text.trim_end();
        let message = if text.trim().is_empty() {
            message
        } else if message.is_empty() || text.contains(message.as_str()) {
            text.to_owned()
        } else {
            format!("{message}\n{text}")
        };
        Failure {
            message,
            expected,
            actual,
            location,
        }
    });
    JunitCase {
        suite: suite.to_owned(),
        classname: node.attribute("classname").unwrap_or("").to_owned(),
        name: node.attribute("name").unwrap_or("").to_owned(),
        file,
        line,
        outcome,
        duration,
        failure,
        output,
    }
}

/// Every text and CDATA node under `node`, in order.
fn text(node: roxmltree::Node<'_, '_>) -> String {
    node.descendants().filter(roxmltree::Node::is_text).filter_map(|text| text.text()).collect()
}

/// The last `path:line:` line in `text` (pytest's `tests/test_x.py:12:
/// AssertionError`, a compiler's `src/a.cpp:3:5: error`), resolved against
/// `base`.
pub(crate) fn text_location(text: &str, base: &Path) -> Option<Location> {
    text.lines().rev().find_map(|line| line_location(line, base))
}

fn line_location(line: &str, base: &Path) -> Option<Location> {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^((?:[A-Za-z]:)?[^\s:][^:]*?\.[A-Za-z0-9_+]+):(\d+)(?::(\d+))?(?::|\s|$)").expect("valid regex")
    });
    let captures = PATTERN.captures(line.trim_end())?;
    let line = captures[2].parse().ok()?;
    let col = captures.get(3).and_then(|col| col.as_str().parse().ok()).unwrap_or(0);
    Some(Location::new(resolve(base, &captures[1]), line, col))
}

/// The expected and actual values an assertion message shows, as
/// `(expected, actual)`: JUnit's `expected: <X> but was: <Y>`, chai's
/// (vitest's) `expected Y to be X`, pytest's `assert Y == X`, and
/// `Expected: X` / `Received: Y` (or `Actual:`, `But was:`) lines.
pub(crate) fn assertion_values(text: &str) -> Option<(String, String)> {
    static JUNIT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"expected:\s*<(.*?)>\s*but was:\s*<(.*?)>").expect("valid regex"));
    static CHAI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)^(?:\w*Error: )?expected (.+?) to (?:be|equal|deeply equal|strictly equal|eql|deep equal|loosely equal) (.+?)(?: // Object\.is equality)?\s*$",
        )
        .expect("valid regex")
    });
    static PYTEST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^(?:E\s+)?(?:AssertionError: )?assert (.+?)\s*$").expect("valid regex")
    });
    static EXPECTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*Expected(?: value)?:?\s+(.+?)\s*$").expect("valid regex"));
    static ACTUAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^\s*(?:Received(?: value)?|Actual|But was):?\s+(.+?)\s*$").expect("valid regex")
    });
    if let Some(captures) = JUNIT.captures(text) {
        return Some((captures[1].to_owned(), captures[2].to_owned()));
    }
    if let Some(captures) = CHAI.captures(text) {
        return Some((captures[2].to_owned(), captures[1].to_owned()));
    }
    if let Some((actual, expected)) =
        PYTEST.captures_iter(text).find_map(|captures| split_equality(captures.get(1)?.as_str()))
    {
        return Some((expected.to_owned(), actual.to_owned()));
    }
    let expected = EXPECTED.captures(text)?;
    let actual = ACTUAL.captures(text)?;
    Some((expected[1].to_owned(), actual[1].to_owned()))
}

/// `left == right` split at its `==` outside quotes and brackets.
fn split_equality(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut quote = None;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(open) => {
                if byte == b'\\' {
                    index += 1;
                } else if byte == open {
                    quote = None;
                }
            }
            None => match byte {
                b'\'' | b'"' => quote = Some(byte),
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b' ' if depth == 0 && bytes[index..].starts_with(b" == ") => {
                    let (left, right) = (text[..index].trim(), text[index + 4..].trim());
                    return (!left.is_empty() && !right.is_empty()).then_some((left, right));
                }
                _ => {}
            },
        }
        index += 1;
    }
    None
}

/// A fresh path in the temp folder for a report file a run writes:
/// `dove-<stem>-<pid>-<n>.<extension>`.
pub(crate) fn report_path(stem: &str, extension: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("dove-{stem}-{}-{n}.{extension}", std::process::id()))
}

/// `path` relative to `root` with `/` separators, comparing the way the file
/// system does (case-insensitively on Windows); `None` when it isn't under
/// `root`. Works on text, so paths a tool printed in either separator style
/// compare equal.
pub(crate) fn relative_path(root: &Path, path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let root = root.to_string_lossy().replace('\\', "/");
    let root = root.trim_end_matches('/');
    let head = path.get(..root.len())?;
    let same = if cfg!(windows) { head.eq_ignore_ascii_case(root) } else { head == root };
    if !same {
        return None;
    }
    let rest = &path[root.len()..];
    match rest.strip_prefix('/') {
        Some(rest) => Some(rest.to_owned()),
        None if rest.is_empty() => Some(String::new()),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    //! `ctest.xml` is real `ctest --output-junit` output (CTest 4.4).
    //! `pytest.xml` (pytest's xunit1 family, as `-o junit_family=xunit1
    //! --junitxml` writes it) and `surefire.xml` (Maven Surefire 3) are
    //! hand-written after the tools' documented formats: neither tool is
    //! installed here.

    use super::*;

    fn named<'a>(cases: &'a [JunitCase], name: &str) -> &'a JunitCase {
        cases.iter().find(|case| case.name == name).unwrap_or_else(|| panic!("no case {name}"))
    }

    #[test]
    fn pytest_report() {
        let base = Path::new("C:/work");
        let cases = parse(include_str!("../../fixtures/junit/pytest.xml"), base).expect("parses");
        assert_eq!(cases.len(), 7);
        assert!(cases.iter().all(|case| case.suite == "pytest"));
        let adds = named(&cases, "test_adds");
        assert_eq!(adds.classname, "tests.test_cart");
        assert_eq!(adds.outcome, Outcome::Passed);
        assert_eq!(adds.duration, Some(Duration::from_millis(1)));
        assert_eq!(adds.file, Some(PathBuf::from("C:/work/tests/test_cart.py")));
        assert_eq!(adds.line, Some(5));

        let total = named(&cases, "test_total");
        assert_eq!(total.outcome, Outcome::Failed);
        assert_eq!(total.output, ["computing total"]);
        let failure = total.failure.as_ref().expect("failure");
        assert!(failure.message.starts_with("assert 9976 == 10000\n +  where 9976 = total()\ndef test_total():"));
        assert_eq!(failure.expected.as_deref(), Some("10000"));
        assert_eq!(failure.actual.as_deref(), Some("9976"));
        assert_eq!(failure.location, Some(Location::new("C:/work/tests/test_cart.py", 12, 0)));

        assert_eq!(named(&cases, "test_percent[10-90]").classname, "tests.test_cart.TestDiscounts");
        let later = named(&cases, "test_later");
        assert_eq!((later.outcome, later.output.as_slice()), (Outcome::Skipped, &["not ready".to_owned()][..]));
        assert_eq!(named(&cases, "test_known_bug").outcome, Outcome::Passed);

        let db = named(&cases, "test_db");
        assert_eq!(db.outcome, Outcome::Failed);
        let failure = db.failure.as_ref().expect("failure");
        assert_eq!(failure.location, Some(Location::new("C:/work/tests/conftest.py", 6, 0)));
        assert_eq!((failure.expected.as_ref(), failure.actual.as_ref()), (None, None));
    }

    #[test]
    fn ctest_report() {
        let cases = parse(include_str!("../../fixtures/junit/ctest.xml"), Path::new("C:/build")).expect("parses");
        let outcomes: Vec<(&str, Outcome)> = cases.iter().map(|case| (case.name.as_str(), case.outcome)).collect();
        assert_eq!(
            outcomes,
            [
                ("math.adds", Outcome::Passed),
                ("math.totals", Outcome::Failed),
                ("math.later", Outcome::Skipped),
                ("math.skips", Outcome::Skipped),
            ]
        );
        assert_eq!(cases[0].suite, "(empty)");
        assert_eq!(cases[0].output, ["adding numbers"]);
        let failure = cases[1].failure.as_ref().expect("failure");
        assert_eq!(failure.message, "Failed");
        let location = failure.location.as_ref().expect("location");
        assert_eq!((location.line, location.col), (12, 0));
        // GoogleTest names the file as compiled: `C:/…` is only absolute on Windows.
        #[cfg(windows)]
        assert_eq!(location.path, Path::new("C:/src/cart.cpp"));
        assert_eq!(cases[3].output, ["SKIP_RETURN_CODE=4", "skipping: no database"]);
    }

    #[test]
    fn surefire_report() {
        let cases = parse(include_str!("../../fixtures/junit/surefire.xml"), Path::new("/repo")).expect("parses");
        assert_eq!(cases.len(), 4);
        assert!(cases.iter().all(|case| case.suite == "com.example.CartTest"));
        let totals = named(&cases, "totals");
        let failure = totals.failure.as_ref().expect("failure");
        assert!(failure.message.starts_with("org.opentest4j.AssertionFailedError: expected: <10000> but was: <9976>"));
        assert_eq!(failure.expected.as_deref(), Some("10000"));
        assert_eq!(failure.actual.as_deref(), Some("9976"));
        assert_eq!(failure.location, None);
        assert_eq!(totals.output, ["computing total"]);
        let legacy = named(&cases, "legacyTotals").failure.as_ref().expect("failure");
        assert_eq!((legacy.expected.as_deref(), legacy.actual.as_deref()), (Some("10000"), Some("9976")));
        assert_eq!(named(&cases, "stacksDiscounts").outcome, Outcome::Skipped);
    }

    #[test]
    fn broken_report_is_an_error() {
        assert!(parse("<testsuite><testcase", Path::new(".")).is_err());
    }

    #[test]
    fn values_from_assertion_messages() {
        let pair = |expected: &str, actual: &str| Some((expected.to_owned(), actual.to_owned()));
        assert_eq!(assertion_values("AssertionError: assert 9976 == 10000"), pair("10000", "9976"));
        assert_eq!(assertion_values("E       assert 'a == b' == 'c'"), pair("'c'", "'a == b'"));
        assert_eq!(assertion_values("E       assert [1, 2] == [1, 3]\nE         At index 1"), pair("[1, 3]", "[1, 2]"));
        assert_eq!(
            assertion_values("AssertionError: expected 9976 to be 10000 // Object.is equality"),
            pair("10000", "9976")
        );
        assert_eq!(
            assertion_values("expect(received).toBe(expected)\n\nExpected: 10000\nReceived: 9976"),
            pair("10000", "9976")
        );
        assert_eq!(assertion_values("  Expected: 3\n  But was:  4"), pair("3", "4"));
        assert_eq!(assertion_values("assert not ready"), None);
    }

    #[test]
    fn relative_paths() {
        assert_eq!(relative_path(Path::new("C:/work/app"), r"C:\work\app\src\a.test.js"), Some("src/a.test.js".into()));
        assert_eq!(relative_path(Path::new("C:/work/app"), "C:/work/apple/a.js"), None);
        assert!(report_path("x", "xml") != report_path("x", "xml"));
    }
}
