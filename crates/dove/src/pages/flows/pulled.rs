//! "Sam changed Reverse a function" (the sheet's "A teammate changed it"):
//! after a pull, each project flow someone else changed says what came in, a
//! notification (Settings › Notifications › "Someone changes a shared
//! flow") with the commit and its first changes, and See what changed. Every
//! open project's HEAD is read every half minute; HEAD moving forward (a
//! pull, not a switch to another branch) is what's looked at. Your own
//! commits aren't told.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use dove_flow::{diff, project};
use gpui_kit::*;

use super::git;
use crate::notify::{self, Kind, Notice};

/// How often HEADs are read.
const EVERY: Duration = Duration::from_secs(30);

/// One flow someone else changed in a pull.
#[derive(Clone, Debug, PartialEq)]
pub struct Pulled {
    pub root: PathBuf,
    pub file: PathBuf,
    pub name: String,
    /// The author's first name ("Sam").
    pub who: String,
    /// The short hash of the newest commit that changed it.
    pub hash: String,
    /// "Run tests runs cargo test --release" ("Added" for a new flow).
    pub what: String,
}

/// "Sam" of "Sam Ortiz".
pub fn first_name(author: &str) -> String {
    author.split_whitespace().next().unwrap_or(author).to_owned()
}

/// The notification's words: "Sam changed Reverse a function" and "From git
/// pull, commit 9be7d10: Run tests runs cargo test --release."
pub fn words(pulled: &Pulled) -> (String, String) {
    let what = pulled.what.trim_end_matches('.');
    (format!("{} changed {}", pulled.who, pulled.name), format!("From git pull, commit {}: {what}.", pulled.hash))
}

/// Start reading HEADs (once, at startup).
pub fn init(cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut heads: HashMap<PathBuf, String> = HashMap::new();
        loop {
            cx.background_executor().timer(EVERY).await;
            let roots = cx.update(|cx| crate::projects::open_roots(cx));
            let known = std::mem::take(&mut heads);
            let (found, now) = cx.background_executor().spawn(async move { scan(roots, &known) }).await;
            heads = now;
            if found.is_empty() {
                continue;
            }
            cx.update(|cx| {
                crate::flow_triggers::FlowLibrary::refresh_global(cx);
                for pulled in found {
                    post(pulled, cx);
                }
            });
        }
    })
    .detach();
}

/// Each root's HEAD now, and the flows someone else changed since `known`'s
/// (blocking: git). A root seen for the first time is only learned.
fn scan(roots: Vec<PathBuf>, known: &HashMap<PathBuf, String>) -> (Vec<Pulled>, HashMap<PathBuf, String>) {
    let mut found = Vec::new();
    let mut heads = HashMap::new();
    for root in roots {
        let Some(head) = git::head(&root) else { continue };
        if let Some(old) = known.get(&root).filter(|old| **old != head)
            && git::moved_forward(&root, old, &head)
        {
            found.extend(changed(&root, old, &head));
        }
        heads.insert(root, head);
    }
    (found, heads)
}

/// The flows of `root` that commits `old..new` by someone else changed.
fn changed(root: &Path, old: &str, new: &str) -> Vec<Pulled> {
    let me = git::me(root);
    let range = format!("{old}..{new}");
    git::flows_changed(root, old, new)
        .into_iter()
        .filter_map(|rel| {
            let commit = git::last_change(root, &range, &rel)?;
            if me.is(&commit.author, &commit.email) {
                return None;
            }
            let file = root.join(&rel);
            let now = project::read(&file).ok()?;
            let before = git::show(root, old, &rel).and_then(|text| dove_flow::parse(&text).ok());
            let what = match before {
                Some(before) => diff::summary(&diff::diff(&before, &now, &diff::model_label).changes),
                None => "Added".to_owned(),
            };
            Some(Pulled { root: root.to_path_buf(), file, name: now.name, who: first_name(&commit.author), hash: commit.hash, what })
        })
        .collect()
}

fn post(pulled: Pulled, cx: &mut App) {
    let (title, detail) = words(&pulled);
    let reference = project::reference(&pulled.file);
    let project_name = pulled.root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let file = pulled.file.clone();
    let see = move |window: &mut Window, cx: &mut App| {
        let Some(workspace) = super::workspace(cx) else { return };
        let path = file.clone();
        window.defer(cx, move |window, cx| workspace.update(cx, |workspace, cx| workspace.open_project_flow_versions(path, window, cx)));
    };
    let notice = Notice::new(Kind::SharedFlow, format!("shared-flow:{}", pulled.file.display()), title)
        .detail(detail)
        .source(format!("flow:{reference}"), pulled.name.clone())
        .project(project_name)
        .action("See what changed", see.clone())
        .open(see);
    notify::post(notice, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_pulled_change_reads_as_the_design() {
        let pulled = Pulled {
            root: PathBuf::from("dove"),
            file: PathBuf::from("dove/.dove/flows/reverse-a-function.json"),
            name: "Reverse a function".into(),
            who: first_name("Sam Ortiz"),
            hash: "9be7d10".into(),
            what: "Run tests runs cargo test --release".into(),
        };
        assert_eq!(
            words(&pulled),
            ("Sam changed Reverse a function".to_owned(), "From git pull, commit 9be7d10: Run tests runs cargo test --release.".to_owned())
        );
        assert_eq!(first_name("sam-re"), "sam-re");
    }
}
