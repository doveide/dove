//! Renaming and moving files with the language servers' help: before the
//! file tree renames or moves files, each running server that asked to
//! hear about them (`workspace/willRenameFiles`, filtered by its globs) says
//! what else has to change (imports, `mod` lines). The tree counts those
//! places for its hints ("renames and updates 3 imports", "· updates 2
//! imports") and applies them just before it moves the files: in the
//! editor for open files (one undo step each), on disk for the rest.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use dove_lsp::{lsp_types as lsp, path_to_uri};
use globset::GlobBuilder;
use gpui_kit::*;

use super::{LspGlobal, same_path};

/// How long a server may take to say what a rename changes; past it, the
/// files move without its edits.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);

/// One file or folder renamed or moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMove {
    pub from: PathBuf,
    pub to: PathBuf,
    pub is_dir: bool,
}

/// What the servers would change for a set of moves: each server's edit
/// (text edits only, against the files where they are now).
#[derive(Clone, Debug, Default)]
pub struct RenameEdits {
    by_entry: Vec<(usize, lsp::WorkspaceEdit)>,
}

impl RenameEdits {
    /// How many places change: the hints' "updates N imports".
    pub fn places(&self) -> usize {
        self.by_entry.iter().map(|(_, edit)| text_edits_in(edit)).sum()
    }

    /// Apply the edits: open files change in their editor, the rest on
    /// disk. Call it before the files move, as the servers expect.
    pub fn apply(&self, cx: &mut App) -> Result<(), String> {
        let Some(store) = cx.try_global::<LspGlobal>().map(|global| global.0.clone()) else {
            return Ok(());
        };
        store.update(cx, |store, cx| {
            for (key, edit) in &self.by_entry {
                if *key < store.entries.len() {
                    store.apply_workspace_edit(*key, edit, cx)?;
                }
            }
            Ok(())
        })
    }
}

/// "updates 3 imports" ("1 import"), or nothing when no place changes.
pub fn imports_label(places: usize) -> Option<String> {
    match places {
        0 => None,
        1 => Some("updates 1 import".into()),
        n => Some(format!("updates {n} imports")),
    }
}

/// Whether a running server wants to hear about any of `moves` before they
/// happen: when none does, the files can move at once.
pub fn wanted(moves: &[FileMove], cx: &App) -> bool {
    let Some(global) = cx.try_global::<LspGlobal>() else {
        return false;
    };
    global.0.read(cx).entries.iter().any(|entry| {
        entry.running().is_some_and(|(_, info)| {
            moves.iter().any(|item| inside(&item.from, &entry.root) && wants(info.will_rename_filters(), item))
        })
    })
}

/// Whether a server that wants to hear about `moves` is still loading the
/// workspace: rust-analyzer answers `willRenameFiles` with nothing until it
/// knows the crates, so the hints wait for it rather than say nothing.
pub fn loading(moves: &[FileMove], cx: &App) -> bool {
    let Some(global) = cx.try_global::<LspGlobal>() else {
        return false;
    };
    global.0.read(cx).entries.iter().any(|entry| {
        entry.running().is_some_and(|(client, info)| {
            client.quiescent() == Some(false)
                && moves.iter().any(|item| inside(&item.from, &entry.root) && wants(info.will_rename_filters(), item))
        })
    })
}

/// Ask every running server that wants to hear about `moves` what else
/// has to change. Servers that don't answer in time, or fail, add nothing.
pub fn will_rename(moves: &[FileMove], cx: &mut App) -> Task<RenameEdits> {
    let Some(global) = cx.try_global::<LspGlobal>() else {
        return Task::ready(RenameEdits::default());
    };
    let store = global.0.read(cx);
    let mut asks = Vec::new();
    for (key, entry) in store.entries.iter().enumerate() {
        let Some((client, info)) = entry.running() else {
            continue;
        };
        let files: Vec<lsp::FileRename> = moves
            .iter()
            .filter(|item| inside(&item.from, &entry.root) && wants(info.will_rename_filters(), item))
            .map(|item| lsp::FileRename {
                old_uri: path_to_uri(&item.from).as_str().to_owned(),
                new_uri: path_to_uri(&item.to).as_str().to_owned(),
            })
            .collect();
        if !files.is_empty() {
            asks.push((key, client.will_rename_files(files)));
        }
    }
    if asks.is_empty() {
        return Task::ready(RenameEdits::default());
    }
    cx.background_executor().spawn(async move {
        let mut edits = RenameEdits::default();
        for (key, ask) in asks {
            let answer = smol::future::or(async { Some(ask.await) }, async {
                smol::Timer::after(ANSWER_TIMEOUT).await;
                None
            })
            .await;
            match answer {
                Some(Ok(Some(edit))) => {
                    let edit = text_only(edit);
                    if text_edits_in(&edit) > 0 {
                        edits.by_entry.push((key, edit));
                    }
                }
                Some(Ok(None)) => {}
                Some(Err(err)) => log::debug!("willRenameFiles failed: {err:#}"),
                None => log::debug!("willRenameFiles: no answer in {ANSWER_TIMEOUT:?}"),
            }
        }
        edits
    })
}

/// Whether `path` is in `root` (or is it).
fn inside(path: &Path, root: &Path) -> bool {
    path.starts_with(root) || same_path(path, root)
}

/// Whether one of a server's `filters` takes the move.
fn wants(filters: &[lsp::FileOperationFilter], item: &FileMove) -> bool {
    filters.iter().any(|filter| filter_takes(filter, &item.from, item.is_dir))
}

/// Whether `filter` (its scheme, file-or-folder kind and glob) takes the
/// file or folder at `path`.
fn filter_takes(filter: &lsp::FileOperationFilter, path: &Path, is_dir: bool) -> bool {
    if filter.scheme.as_deref().is_some_and(|scheme| scheme != "file") {
        return false;
    }
    match filter.pattern.matches {
        Some(lsp::FileOperationPatternKind::File) if is_dir => return false,
        Some(lsp::FileOperationPatternKind::Folder) if !is_dir => return false,
        _ => {}
    }
    let ignore_case = filter.pattern.options.as_ref().and_then(|options| options.ignore_case).unwrap_or(false);
    let Ok(glob) = GlobBuilder::new(&filter.pattern.glob)
        .case_insensitive(ignore_case)
        .literal_separator(true)
        .build()
    else {
        return false;
    };
    glob.compile_matcher().is_match(path.to_string_lossy().replace('\\', "/"))
}

/// `edit` without file operations: the tree moves the files itself.
fn text_only(edit: lsp::WorkspaceEdit) -> lsp::WorkspaceEdit {
    let document_changes = edit.document_changes.map(|changes| match changes {
        lsp::DocumentChanges::Edits(edits) => lsp::DocumentChanges::Edits(edits),
        lsp::DocumentChanges::Operations(operations) => lsp::DocumentChanges::Edits(
            operations
                .into_iter()
                .filter_map(|operation| match operation {
                    lsp::DocumentChangeOperation::Edit(edit) => Some(edit),
                    lsp::DocumentChangeOperation::Op(_) => None,
                })
                .collect(),
        ),
    });
    lsp::WorkspaceEdit { changes: edit.changes, document_changes, change_annotations: edit.change_annotations }
}

/// How many text edits `edit` holds (where it has both forms, servers
/// mean the document changes).
fn text_edits_in(edit: &lsp::WorkspaceEdit) -> usize {
    match &edit.document_changes {
        Some(lsp::DocumentChanges::Edits(edits)) => edits.iter().map(|edit| edit.edits.len()).sum(),
        Some(lsp::DocumentChanges::Operations(operations)) => operations
            .iter()
            .map(|operation| match operation {
                lsp::DocumentChangeOperation::Edit(edit) => edit.edits.len(),
                lsp::DocumentChangeOperation::Op(_) => 0,
            })
            .sum(),
        None => edit.changes.iter().flatten().map(|(_, edits)| edits.len()).sum(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`), which
    // recurses without a window; these are plain tests.
    use std::prelude::rust_2024::test;

    fn filter(glob: &str, matches: Option<lsp::FileOperationPatternKind>) -> lsp::FileOperationFilter {
        lsp::FileOperationFilter {
            scheme: Some("file".into()),
            pattern: lsp::FileOperationPattern { glob: glob.into(), matches, options: None },
        }
    }

    #[test]
    fn a_servers_filters_pick_the_files_and_folders_it_asked_for() {
        // What rust-analyzer registers.
        let rust_files = filter("**/*.rs", Some(lsp::FileOperationPatternKind::File));
        let folders = filter("**", Some(lsp::FileOperationPatternKind::Folder));
        let file = Path::new(r"C:\code\dove\crates\dove-git\src\gutter.rs");
        assert!(filter_takes(&rust_files, file, false));
        assert!(!filter_takes(&rust_files, Path::new("/home/me/dove/README.md"), false));
        assert!(!filter_takes(&rust_files, Path::new("/home/me/dove/src.rs"), true));
        assert!(filter_takes(&folders, Path::new("/home/me/dove/crates/dove-git/src"), true));
        assert!(!filter_takes(&folders, file, false));
        let untitled = lsp::FileOperationFilter { scheme: Some("untitled".into()), ..rust_files.clone() };
        assert!(!filter_takes(&untitled, file, false));
        let either = filter("**/*.{ts,tsx}", None);
        assert!(filter_takes(&either, Path::new("/web/app.tsx"), false));
    }

    #[test]
    fn places_count_text_edits_and_file_operations_are_left_to_the_tree() {
        let uri: lsp::Uri = "file:///dove/src/lib.rs".parse().unwrap();
        let edit = |text: &str| lsp::TextEdit::new(lsp::Range::default(), text.into());
        let document = lsp::TextDocumentEdit {
            text_document: lsp::OptionalVersionedTextDocumentIdentifier { uri: uri.clone(), version: None },
            edits: vec![lsp::OneOf::Left(edit("mod gutter_lib;")), lsp::OneOf::Left(edit("gutter_lib"))],
        };
        let rename = lsp::ResourceOp::Rename(lsp::RenameFile {
            old_uri: "file:///dove/src/gutter.rs".parse().unwrap(),
            new_uri: "file:///dove/src/gutter_lib.rs".parse().unwrap(),
            options: None,
            annotation_id: None,
        });
        let server = lsp::WorkspaceEdit {
            document_changes: Some(lsp::DocumentChanges::Operations(vec![
                lsp::DocumentChangeOperation::Edit(document),
                lsp::DocumentChangeOperation::Op(rename),
            ])),
            ..Default::default()
        };
        let kept = text_only(server);
        assert!(matches!(&kept.document_changes, Some(lsp::DocumentChanges::Edits(edits)) if edits.len() == 1));
        assert_eq!(text_edits_in(&kept), 2);
        let plain = lsp::WorkspaceEdit {
            changes: Some([(uri, vec![edit("use crate::gutter_lib;")])].into_iter().collect()),
            ..Default::default()
        };
        assert_eq!(text_edits_in(&plain), 1);
        assert_eq!(imports_label(0), None);
        assert_eq!(imports_label(1).as_deref(), Some("updates 1 import"));
        assert_eq!(imports_label(3).as_deref(), Some("updates 3 imports"));
    }
}
