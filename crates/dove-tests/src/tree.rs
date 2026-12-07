//! The explorer's tree: project › package › module › test, built from what
//! discovery listed, and flattened into the rows the explorer draws for its
//! expanded groups, filter text and status filter.

use std::collections::{BTreeMap, HashSet};

use crate::{Outcome, TestCase};

/// Where a test stands in the explorer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum State {
    /// Not run since discovery.
    #[default]
    NotRun,
    /// Part of the run in progress, not started yet.
    Queued,
    Running,
    Passed,
    Failed,
    Skipped,
}

impl From<Outcome> for State {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Passed => State::Passed,
            Outcome::Failed => State::Failed,
            Outcome::Skipped => State::Skipped,
        }
    }
}

/// Which tests the status filter lets through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StatusFilter {
    #[default]
    All,
    Failed,
    Passed,
    Skipped,
    NotRun,
}

impl StatusFilter {
    pub const ALL: [StatusFilter; 5] = [
        StatusFilter::All,
        StatusFilter::Failed,
        StatusFilter::Passed,
        StatusFilter::Skipped,
        StatusFilter::NotRun,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StatusFilter::All => "all",
            StatusFilter::Failed => "failed",
            StatusFilter::Passed => "passed",
            StatusFilter::Skipped => "skipped",
            StatusFilter::NotRun => "not run",
        }
    }

    pub fn admits(self, state: State) -> bool {
        match self {
            StatusFilter::All => true,
            StatusFilter::Failed => state == State::Failed,
            StatusFilter::Passed => state == State::Passed,
            StatusFilter::Skipped => state == State::Skipped,
            StatusFilter::NotRun => matches!(state, State::NotRun | State::Queued | State::Running),
        }
    }
}

/// A module (file) of a package and its tests (indices into the project's
/// cases), in the order the file has them (by name when that's unknown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleNode {
    pub name: String,
    pub cases: Vec<usize>,
}

/// A package (crate, Go package, …) and its modules, sorted by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageNode {
    pub name: String,
    pub modules: Vec<ModuleNode>,
}

impl PackageNode {
    /// Every test of the package, module by module.
    pub fn cases(&self) -> impl Iterator<Item = usize> + '_ {
        self.modules.iter().flat_map(|module| module.cases.iter().copied())
    }
}

/// One project's packages.
pub fn build(cases: &[TestCase]) -> Vec<PackageNode> {
    let mut packages: BTreeMap<&str, BTreeMap<&str, Vec<usize>>> = BTreeMap::new();
    for (index, case) in cases.iter().enumerate() {
        packages
            .entry(&case.package)
            .or_default()
            .entry(&case.module)
            .or_default()
            .push(index);
    }
    packages
        .into_iter()
        .map(|(name, modules)| PackageNode {
            name: name.to_owned(),
            modules: modules
                .into_iter()
                .map(|(name, mut indices)| {
                    indices.sort_by(|&a, &b| source_order(&cases[a], &cases[b]));
                    ModuleNode {
                        name: name.to_owned(),
                        cases: indices,
                    }
                })
                .collect(),
        })
        .collect()
}

/// Two tests of one module as their file has them: by file and line where
/// known (those not located first), then by name.
fn source_order(a: &TestCase, b: &TestCase) -> std::cmp::Ordering {
    fn place(case: &TestCase) -> Option<(&std::path::Path, u32)> {
        case.location.as_ref().map(|location| (location.path.as_path(), location.line))
    }
    place(a).cmp(&place(b)).then_with(|| natural_cmp(&a.name, &b.name))
}

/// `a` and `b` compared with runs of digits as numbers (`case_2` before
/// `case_10`).
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let da = a.iter().take_while(|c| c.is_ascii_digit()).count();
                let db = b.iter().take_while(|c| c.is_ascii_digit()).count();
                let (na, nb) = (&a[..da], &b[..db]);
                let trim = |n: &[u8]| -> usize { n.iter().take_while(|&&c| c == b'0').count().min(n.len() - 1) };
                let (na, nb) = (&na[trim(na)..], &nb[trim(nb)..]);
                let order = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
                if order != Ordering::Equal {
                    return order;
                }
                a = &a[da..];
                b = &b[db..];
            }
            (Some(x), Some(y)) => {
                let order = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase()).then(x.cmp(y));
                if order != Ordering::Equal {
                    return order;
                }
                a = &a[1..];
                b = &b[1..];
            }
        }
    }
}

/// A group's key in the expanded set.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GroupKey {
    Project(String),
    Package(String, String),
    Module(String, String, String),
}

/// A row of the explorer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Project {
        project: usize,
        depth: u8,
        expanded: bool,
        summary: Summary,
    },
    Package {
        project: usize,
        package: usize,
        depth: u8,
        expanded: bool,
        summary: Summary,
    },
    Module {
        project: usize,
        package: usize,
        module: usize,
        depth: u8,
        expanded: bool,
        summary: Summary,
    },
    Case {
        project: usize,
        case: usize,
        depth: u8,
        state: State,
    },
}

/// A group's tests at a glance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
    pub running: u32,
    pub state: State,
}

impl Summary {
    pub fn add(&mut self, state: State) {
        self.total += 1;
        match state {
            State::Passed => self.passed += 1,
            State::Failed => self.failed += 1,
            State::Skipped => self.skipped += 1,
            State::Queued | State::Running => self.running += 1,
            State::NotRun => {}
        }
        self.state = if self.running > 0 {
            State::Running
        } else if self.failed > 0 {
            State::Failed
        } else if self.passed > 0 && self.passed + self.skipped == self.total {
            State::Passed
        } else if self.skipped == self.total {
            State::Skipped
        } else {
            State::NotRun
        };
    }
}

/// One project as the explorer sees it.
pub struct ProjectView<'a> {
    pub key: &'a str,
    pub cases: &'a [TestCase],
    pub packages: &'a [PackageNode],
}

/// How to flatten the tree.
pub struct View<'a> {
    /// Groups the user opened.
    pub expanded: &'a HashSet<GroupKey>,
    /// Filter text: every whitespace-separated word must appear
    /// (case-insensitively) in the test's package, module or name.
    pub query: &'a str,
    pub status: StatusFilter,
    /// Show a row per project (otherwise packages are the top level).
    pub group_projects: bool,
    /// Show a row per module (otherwise tests sit right under packages).
    pub group_modules: bool,
    /// Leave passed tests out (the explorer's eye).
    pub hide_passed: bool,
}

impl View<'_> {
    /// Whether a filter is on (then groups with matches open by themselves).
    pub fn filtering(&self) -> bool {
        !self.query.trim().is_empty() || self.status != StatusFilter::All || self.hide_passed
    }
}

fn matches(case: &TestCase, words: &[String]) -> bool {
    words.iter().all(|word| {
        [&case.name, &case.package, &case.module]
            .iter()
            .any(|field| field.to_lowercase().contains(word.as_str()))
    })
}

/// The rows to draw: groups with a test the filters admit, their tests when
/// open. `state` says where test `case` of project `project` stands.
pub fn rows(projects: &[ProjectView<'_>], view: &View<'_>, state: impl Fn(usize, usize) -> State) -> Vec<Row> {
    let words: Vec<String> = view.query.split_whitespace().map(str::to_lowercase).collect();
    let filtering = view.filtering();
    let admitted = |project: usize, case: usize| {
        let test = &projects[project].cases[case];
        let state = state(project, case);
        view.status.admits(state) && !(view.hide_passed && state == State::Passed) && matches(test, &words)
    };
    let open = |key: GroupKey| filtering || view.expanded.contains(&key);
    let mut rows = Vec::new();
    for (p, project) in projects.iter().enumerate() {
        let mut project_summary = Summary::default();
        let project_row = rows.len();
        let project_open = !view.group_projects || open(GroupKey::Project(project.key.to_owned()));
        let package_depth = u8::from(view.group_projects);
        let mut any_in_project = false;
        for (k, package) in project.packages.iter().enumerate() {
            let mut package_summary = Summary::default();
            let package_row = rows.len();
            let package_key = GroupKey::Package(project.key.to_owned(), package.name.clone());
            let package_open = project_open && open(package_key);
            let mut any_in_package = false;
            for (m, module) in package.modules.iter().enumerate() {
                let visible: Vec<usize> = module.cases.iter().copied().filter(|&case| admitted(p, case)).collect();
                if visible.is_empty() {
                    continue;
                }
                any_in_package = true;
                let mut module_summary = Summary::default();
                for &case in &module.cases {
                    let state = state(p, case);
                    module_summary.add(state);
                    package_summary.add(state);
                    project_summary.add(state);
                }
                if !package_open {
                    continue;
                }
                let grouped = view.group_modules && !module.name.is_empty();
                let module_open = grouped
                    && open(GroupKey::Module(
                        project.key.to_owned(),
                        package.name.clone(),
                        module.name.clone(),
                    ));
                if grouped {
                    rows.push(Row::Module {
                        project: p,
                        package: k,
                        module: m,
                        depth: package_depth + 1,
                        expanded: module_open,
                        summary: module_summary,
                    });
                }
                if !grouped || module_open {
                    let depth = package_depth + 1 + u8::from(grouped);
                    rows.extend(visible.into_iter().map(|case| Row::Case {
                        project: p,
                        case,
                        depth,
                        state: state(p, case),
                    }));
                }
            }
            if !any_in_package {
                continue;
            }
            any_in_project = true;
            if project_open {
                rows.insert(
                    package_row,
                    Row::Package {
                        project: p,
                        package: k,
                        depth: package_depth,
                        expanded: package_open,
                        summary: package_summary,
                    },
                );
            }
        }
        if view.group_projects && any_in_project {
            rows.insert(
                project_row,
                Row::Project {
                    project: p,
                    depth: 0,
                    expanded: project_open,
                    summary: project_summary,
                },
            );
        }
    }
    rows
}

/// The tests a filter-free walk over `rows`' groups covers: for running a
/// group, every test under it (whatever the filters hide).
pub fn group_cases(packages: &[PackageNode], package: Option<usize>, module: Option<usize>) -> Vec<usize> {
    match (package, module) {
        (None, _) => packages.iter().flat_map(PackageNode::cases).collect(),
        (Some(package), None) => packages[package].cases().collect(),
        (Some(package), Some(module)) => packages[package].modules[module].cases.clone(),
    }
}

/// Tests that are not in `seen`, for marking what a run never reported on.
pub fn unreported<'a>(ids: impl IntoIterator<Item = &'a str>, seen: &HashSet<String>) -> Vec<&'a str> {
    ids.into_iter().filter(|id| !seen.contains(*id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(package: &str, module: &str, name: &str) -> TestCase {
        TestCase {
            id: format!("{package}/{name}"),
            package: package.into(),
            module: module.into(),
            name: name.into(),
            location: None,
        }
    }

    fn sample() -> Vec<TestCase> {
        vec![
            case("dove-terminal", "pty", "pty::spawns_default_shell"),
            case("dove-terminal", "grid", "grid::resize_keeps_scrollback"),
            case("dove-git", "", "status_lists_changes"),
            case("dove-terminal", "grid", "grid::alt_screen_restores"),
            case("orders/internal/api", "orders_test.go", "TestGetOrder/missing_id"),
            case("orders/internal/api", "orders_test.go", "TestGetOrder/ok"),
            case("orders/internal/api", "list_test.go", "TestListOrders"),
            case("kestrel", "", "case_10"),
            case("kestrel", "", "case_2"),
        ]
    }

    #[test]
    fn builds_packages_modules_and_sorted_tests() {
        let cases = sample();
        let tree = build(&cases);
        let names: Vec<&str> = tree.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["dove-git", "dove-terminal", "kestrel", "orders/internal/api"]);
        let terminal = &tree[1];
        let modules: Vec<&str> = terminal.modules.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(modules, ["grid", "pty"]);
        let grid: Vec<&str> = terminal.modules[0].cases.iter().map(|&i| cases[i].name.as_str()).collect();
        assert_eq!(grid, ["grid::alt_screen_restores", "grid::resize_keeps_scrollback"]);
        let kestrel: Vec<&str> = tree[2].cases().map(|i| cases[i].name.as_str()).collect();
        assert_eq!(kestrel, ["case_2", "case_10"]);
        assert_eq!(group_cases(&tree, None, None).len(), cases.len());
        assert_eq!(group_cases(&tree, Some(3), Some(0)).len(), 1);
    }

    #[test]
    fn natural_order() {
        let mut names = vec!["t10", "t2", "T1", "t02", "a"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, ["a", "T1", "t2", "t02", "t10"]);
    }

    #[test]
    fn tests_keep_their_file_order() {
        let at = |name: &str, line: u32| TestCase {
            location: Some(crate::model::Location { path: "tests/gutter.rs".into(), line, col: 4 }),
            ..case("dove-git", "gutter", name)
        };
        let cases = [at("marks_deleted_hunk", 18), at("debounce_respects_setting", 4), at("zero_means_off", 7)];
        let tree = build(&cases);
        let names: Vec<&str> = tree[0].cases().map(|i| cases[i].name.as_str()).collect();
        assert_eq!(names, ["debounce_respects_setting", "zero_means_off", "marks_deleted_hunk"]);
    }

    fn states(cases: &[TestCase]) -> impl Fn(usize, usize) -> State + '_ {
        |_, case| match cases[case].name.as_str() {
            "grid::resize_keeps_scrollback" | "TestGetOrder/missing_id" => State::Failed,
            "case_10" => State::Skipped,
            "case_2" => State::NotRun,
            _ => State::Passed,
        }
    }

    #[test]
    fn rows_follow_expansion_and_summaries() {
        let cases = sample();
        let packages = build(&cases);
        let projects = [ProjectView {
            key: "p",
            cases: &cases,
            packages: &packages,
        }];
        let mut expanded = HashSet::new();
        expanded.insert(GroupKey::Package("p".into(), "dove-terminal".into()));
        let view = View {
            expanded: &expanded,
            query: "",
            status: StatusFilter::All,
            group_projects: false,
            group_modules: false,
            hide_passed: false,
        };
        let rows = rows(&projects, &view, states(&cases));
        // 4 packages, 3 tests of the open one.
        assert_eq!(rows.len(), 7);
        let Row::Package { summary, expanded, .. } = &rows[1] else {
            panic!("{:?}", rows[1])
        };
        assert!(expanded);
        assert_eq!((summary.total, summary.failed, summary.state), (3, 1, State::Failed));
        assert!(matches!(rows[2], Row::Case { depth: 1, state: State::Passed, .. }));
        let Row::Package { summary, .. } = &rows[5] else { panic!() };
        assert_eq!((summary.skipped, summary.state), (1, State::NotRun));
    }

    #[test]
    fn filters_open_matching_groups_only() {
        let cases = sample();
        let packages = build(&cases);
        let projects = [ProjectView {
            key: "p",
            cases: &cases,
            packages: &packages,
        }];
        let expanded = HashSet::new();
        let view = View {
            expanded: &expanded,
            query: "",
            status: StatusFilter::Failed,
            group_projects: true,
            group_modules: true,
            hide_passed: false,
        };
        let rows = rows(&projects, &view, states(&cases));
        let kinds: Vec<String> = rows
            .iter()
            .map(|row| match row {
                Row::Project { .. } => "project".into(),
                Row::Package { package, .. } => packages[*package].name.clone(),
                Row::Module { package, module, .. } => packages[*package].modules[*module].name.clone(),
                Row::Case { case, .. } => cases[*case].name.clone(),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "project",
                "dove-terminal",
                "grid",
                "grid::resize_keeps_scrollback",
                "orders/internal/api",
                "orders_test.go",
                "TestGetOrder/missing_id",
            ]
        );

        let view = View {
            query: "GRID alt",
            status: StatusFilter::All,
            group_projects: false,
            group_modules: false,
            ..view
        };
        let rows = super::rows(&projects, &view, states(&cases));
        assert_eq!(rows.len(), 2);
        assert!(matches!(rows[1], Row::Case { case: 3, .. }));

        let view = View {
            query: "grid",
            hide_passed: true,
            ..view
        };
        let rows = super::rows(&projects, &view, states(&cases));
        assert_eq!(rows.len(), 2);
        assert!(matches!(rows[1], Row::Case { case: 1, state: State::Failed, .. }));
    }

    #[test]
    fn summary_states() {
        let mut summary = Summary::default();
        summary.add(State::Skipped);
        assert_eq!(summary.state, State::Skipped);
        summary.add(State::Passed);
        assert_eq!(summary.state, State::Passed);
        summary.add(State::Running);
        assert_eq!(summary.state, State::Running);
    }
}
