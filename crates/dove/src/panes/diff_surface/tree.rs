//! The files of a change as a folder tree: the rows a files panel lists,
//! with no UI types in them.
//!
//! The tree is built from the change's files in the order the change set
//! lists them (tree order: in a folder, its folders before its files), and
//! names a file by its place in that list. A folder whose only child is
//! another folder shows as one row ("crates/dove-git"). Rows are built
//! again whenever the list, the filter or a folder's state changes, so a
//! list that is replaced after opening (renames paired late) cannot leave
//! a stale row behind; what the reader collapsed is kept by folder path and
//! holds across lists.

use std::{collections::HashSet, ops::Range};

/// A file as the tree needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeFile<'a> {
    /// Its path under the root, with `/`.
    pub path: &'a str,
    /// Where it was, for a file that moved.
    pub from: Option<&'a str>,
}

/// One row of the files panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRow {
    Folder {
        depth: usize,
        /// The folder's whole path: what its collapsed state goes by.
        path: String,
        /// What the row says: the folder's name, with the folders that hold
        /// nothing but it ("crates/dove-git").
        label: String,
        collapsed: bool,
        /// How many of the listed files are under it.
        files: usize,
        /// The first and the last of them, as places in the list.
        span: (usize, usize),
    },
    File {
        depth: usize,
        /// Its place in the change's list of files.
        place: usize,
        name: String,
        /// For a moved file, where it was: the old name when it stayed in
        /// its folder, else the old path.
        from: Option<String>,
    },
}

impl TreeRow {
    pub fn depth(&self) -> usize {
        match self {
            TreeRow::Folder { depth, .. } | TreeRow::File { depth, .. } => *depth,
        }
    }
}

/// How a row stands to what the diff shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    No,
    /// Rows of it are on screen.
    OnScreen,
    /// It is the file at the top of the scroll.
    Top,
}

/// Whether `path` passes `filter`: every word of the filter is somewhere in
/// the path (or in where the file was), whatever the case.
fn passes(file: &TreeFile<'_>, words: &[String]) -> bool {
    let path = file.path.to_lowercase();
    let from = file.from.map(str::to_lowercase);
    words.iter().all(|word| path.contains(word) || from.as_ref().is_some_and(|from| from.contains(word)))
}

/// How a moved file's row says where it was.
fn origin(path: &str, from: &str) -> String {
    let folder = |path: &str| path.rfind('/').map(|slash| path[..slash].to_owned());
    if folder(path) == folder(from) { from.rsplit('/').next().unwrap_or(from).to_owned() } else { from.to_owned() }
}

/// The rows of the tree of `files`, top to bottom. A folder in `collapsed`
/// (by path) shows without its contents. A `filter` leaves the files that
/// match it and the folders that hold them, every one of them open.
pub fn tree_rows(files: &[TreeFile<'_>], collapsed: &HashSet<String>, filter: &str) -> Vec<TreeRow> {
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    let listed: Vec<(usize, &str)> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| words.is_empty() || passes(file, &words))
        .map(|(place, file)| (place, file.path))
        .collect();
    let mut rows = Vec::with_capacity(listed.len() + listed.len() / 2);
    let folds = words.is_empty().then_some(collapsed);
    build(files, &listed, 0, "", 0, folds, &mut rows);
    rows
}

/// Add the rows of `listed`, whose paths all start with `prefix`
/// (`skip` bytes), at `depth`.
fn build(
    files: &[TreeFile<'_>],
    listed: &[(usize, &str)],
    skip: usize,
    prefix: &str,
    depth: usize,
    collapsed: Option<&HashSet<String>>,
    rows: &mut Vec<TreeRow>,
) {
    let mut at = 0;
    while at < listed.len() {
        let (place, path) = listed[at];
        let rest = &path[skip..];
        let Some(slash) = rest.find('/') else {
            let file = &files[place];
            rows.push(TreeRow::File { depth, place, name: rest.to_owned(), from: file.from.map(|from| origin(file.path, from)) });
            at += 1;
            continue;
        };
        // The files of this folder are the ones that follow with its name.
        let name = &rest[..slash + 1];
        let mut end = at + 1;
        while end < listed.len() && listed[end].1[skip..].starts_with(name) {
            end += 1;
        }
        // A folder that holds one folder and nothing else shows with it.
        let mut inner = skip + slash + 1;
        loop {
            let first = &listed[at].1[inner..];
            let Some(next) = first.find('/') else {
                break;
            };
            let child = &first[..next + 1];
            if !listed[at..end].iter().all(|(_, path)| path[inner..].starts_with(child)) {
                break;
            }
            inner += next + 1;
        }
        let label = path[skip..inner - 1].to_owned();
        let folder = format!("{prefix}{label}");
        let is_collapsed = collapsed.is_some_and(|collapsed| collapsed.contains(&folder));
        rows.push(TreeRow::Folder {
            depth,
            label,
            collapsed: is_collapsed,
            files: end - at,
            span: (listed[at].0, listed[end - 1].0),
            path: folder.clone(),
        });
        if !is_collapsed {
            build(files, &listed[at..end], inner, &format!("{folder}/"), depth + 1, collapsed, rows);
        }
        at = end;
    }
}

/// How `row` stands to the diff's scroll: `top` is the place of the file at
/// the top of it, `on_screen` the places of the files with rows on screen.
/// A collapsed folder stands for the files in it.
pub fn shown(row: &TreeRow, top: Option<usize>, on_screen: &Range<usize>) -> Shown {
    let (first, last) = match row {
        TreeRow::File { place, .. } => (*place, *place),
        TreeRow::Folder { collapsed: true, span, .. } => *span,
        TreeRow::Folder { .. } => return Shown::No,
    };
    if top.is_some_and(|top| (first..=last).contains(&top)) {
        Shown::Top
    } else if first < on_screen.end && last >= on_screen.start {
        Shown::OnScreen
    } else {
        Shown::No
    }
}

/// The row that stands for the file at `place`: its own, or the collapsed
/// folder it is in. `None` when a filter leaves it out.
pub fn row_of(rows: &[TreeRow], place: usize) -> Option<usize> {
    rows.iter().position(|row| match row {
        TreeRow::File { place: at, .. } => *at == place,
        TreeRow::Folder { collapsed: true, span, .. } => (span.0..=span.1).contains(&place),
        TreeRow::Folder { .. } => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn files<'a>(paths: &[&'a str]) -> Vec<TreeFile<'a>> {
        paths.iter().map(|path| TreeFile { path, from: None }).collect()
    }

    /// The rows as text: indentation by depth, a folder with `/` (and `+`
    /// when collapsed), a file with its place.
    fn drawn(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                TreeRow::Folder { depth, label, collapsed, files, .. } => {
                    format!("{}{label}/{} ({files})", "  ".repeat(*depth), if *collapsed { "+" } else { "" })
                }
                TreeRow::File { depth, place, name, from } => match from {
                    Some(from) => format!("{}{name} <- {from} #{place}", "  ".repeat(*depth)),
                    None => format!("{}{name} #{place}", "  ".repeat(*depth)),
                },
            })
            .collect()
    }

    /// The design's change, in the change set's order.
    const CHANGE: [&str; 5] = [
        "crates/dove/src/settings.rs",
        "crates/dove-git/src/gutter.rs",
        "crates/dove-git/src/settle.rs",
        "crates/dove-git/tests/gutter.rs",
        "docs/settings.md",
    ];

    #[test]
    fn folders_nest_and_a_chain_of_single_folders_is_one_row() {
        let rows = tree_rows(&files(&CHANGE), &HashSet::new(), "");
        assert_eq!(
            drawn(&rows),
            [
                "crates/ (4)",
                "  dove/src/ (1)",
                "    settings.rs #0",
                "  dove-git/ (3)",
                "    src/ (2)",
                "      gutter.rs #1",
                "      settle.rs #2",
                "    tests/ (1)",
                "      gutter.rs #3",
                "docs/ (1)",
                "  settings.md #4",
            ]
        );
        // The whole path of a merged row is what its state goes by.
        assert!(matches!(&rows[1], TreeRow::Folder { path, span: (0, 0), .. } if path == "crates/dove/src"));
        assert!(matches!(&rows[4], TreeRow::Folder { path, span: (1, 2), .. } if path == "crates/dove-git/src"));

        // Files at the root follow the folders; a lone file needs no folder.
        let rows = tree_rows(&files(&["src/a.rs", "Cargo.toml", "README.md"]), &HashSet::new(), "");
        assert_eq!(drawn(&rows), ["src/ (1)", "  a.rs #0", "Cargo.toml #1", "README.md #2"]);
        assert!(tree_rows(&[], &HashSet::new(), "").is_empty());
        // A folder and a file that starts with its name are not confused.
        let rows = tree_rows(&files(&["src/a.rs", "src-old/a.rs", "srcfile"]), &HashSet::new(), "");
        assert_eq!(drawn(&rows), ["src/ (1)", "  a.rs #0", "src-old/ (1)", "  a.rs #1", "srcfile #2"]);
    }

    #[test]
    fn a_moved_file_says_where_it_was() {
        let list = [
            TreeFile { path: "crates/dove-git/src/settle.rs", from: Some("crates/dove-git/src/debounce.rs") },
            TreeFile { path: "docs/guide.md", from: Some("README.md") },
            TreeFile { path: "notes.md", from: Some("notes.txt") },
        ];
        let rows = tree_rows(&list, &HashSet::new(), "");
        assert_eq!(
            drawn(&rows),
            [
                "crates/dove-git/src/ (1)",
                "  settle.rs <- debounce.rs #0",
                "docs/ (1)",
                "  guide.md <- README.md #1",
                "notes.md <- notes.txt #2"
            ]
        );
        // The filter finds a file by its old name too.
        assert_eq!(drawn(&tree_rows(&list, &HashSet::new(), "debounce")), ["crates/dove-git/src/ (1)", "  settle.rs <- debounce.rs #0"]);
    }

    #[test]
    fn a_collapsed_folder_keeps_its_files_out_and_a_filter_opens_everything() {
        let collapsed: HashSet<String> = ["crates/dove-git".to_string()].into();
        let list = files(&CHANGE);
        let rows = tree_rows(&list, &collapsed, "");
        assert_eq!(
            drawn(&rows),
            ["crates/ (4)", "  dove/src/ (1)", "    settings.rs #0", "  dove-git/+ (3)", "docs/ (1)", "  settings.md #4"]
        );
        // Every word of the filter has to be in the path, in any case; what
        // was collapsed is open while filtering.
        let rows = tree_rows(&list, &collapsed, "GUTTER git");
        assert_eq!(drawn(&rows), ["crates/dove-git/ (2)", "  src/ (1)", "    gutter.rs #1", "  tests/ (1)", "    gutter.rs #3"]);
        assert!(tree_rows(&list, &collapsed, "nothing-like-this").is_empty());
    }

    #[test]
    fn a_replaced_list_gives_the_new_rows_and_keeps_what_was_collapsed() {
        // Listed before its renames were paired: both ends of the move.
        let collapsed: HashSet<String> = ["docs".to_string()].into();
        let first = files(&["src/debounce.rs", "src/gutter.rs", "src/settle.rs", "docs/a.md"]);
        assert_eq!(
            drawn(&tree_rows(&first, &collapsed, "")),
            ["src/ (3)", "  debounce.rs #0", "  gutter.rs #1", "  settle.rs #2", "docs/+ (1)"]
        );
        // Paired: one file fewer, and every place after it moved up.
        let paired = [
            TreeFile { path: "src/gutter.rs", from: None },
            TreeFile { path: "src/settle.rs", from: Some("src/debounce.rs") },
            TreeFile { path: "docs/a.md", from: None },
        ];
        let rows = tree_rows(&paired, &collapsed, "");
        assert_eq!(drawn(&rows), ["src/ (2)", "  gutter.rs #0", "  settle.rs <- debounce.rs #1", "docs/+ (1)"]);
        assert_eq!(row_of(&rows, 2), Some(3));
    }

    #[test]
    fn the_tree_marks_what_the_diff_shows() {
        let collapsed: HashSet<String> = ["crates/dove-git".to_string()].into();
        let list = files(&CHANGE);
        let open = tree_rows(&list, &HashSet::new(), "");
        let marks = |rows: &[TreeRow], top: Option<usize>, on_screen: Range<usize>| {
            rows.iter().map(|row| shown(row, top, &on_screen)).collect::<Vec<_>>()
        };
        use Shown::{No, OnScreen, Top};
        // The file at the top and the one after it on screen.
        assert_eq!(marks(&open, Some(1), 1..3), [No, No, No, No, No, Top, OnScreen, No, No, No, No]);
        assert_eq!(row_of(&open, 1), Some(5));
        // Inside a collapsed folder, the folder's row stands for its files.
        let folded = tree_rows(&list, &collapsed, "");
        assert_eq!(marks(&folded, Some(2), 2..5), [No, No, No, Top, No, OnScreen]);
        assert_eq!(marks(&folded, Some(0), 0..2), [No, No, Top, OnScreen, No, No]);
        assert_eq!(row_of(&folded, 3), Some(3));
        assert_eq!(row_of(&folded, 4), Some(5));
        // A file the filter leaves out has no row.
        assert_eq!(row_of(&tree_rows(&list, &collapsed, "docs"), 1), None);
        assert_eq!(marks(&open, None, 0..0), vec![No; 11]);
    }
}
