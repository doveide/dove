//! What a change set says about a file whatever the change came from: how
//! its path is shown, where it sorts, and whether it is a picture. Whether
//! bytes are text and whether a file is generated are `dove-diff`'s rules,
//! used where the contents are read.

use std::{cmp::Ordering, path::Path};

/// File extensions shown as a picture (before and after) rather than as
/// text or as a bare binary file. SVG is text and diffs as text.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "avif"];

/// Whether the file at `path` is a picture, by its extension.
pub(super) fn is_image(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .is_some_and(|(_, extension)| IMAGE_EXTENSIONS.iter().any(|known| extension.eq_ignore_ascii_case(known)))
}

/// `path` as a change set shows it: relative to `root` with `/` separators,
/// or whole (with `/`) when it is not under `root`.
pub(super) fn display_path(root: &Path, path: &Path) -> String {
    dove_git::relative_path(root, path).unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"))
}

/// Tree order of two display paths: inside a folder its folders come before
/// its files, each by name without regard to case, as the explorer lists
/// them.
pub(super) fn tree_order(a: &str, b: &str) -> Ordering {
    let (mut a_parts, mut b_parts) = (a.split('/').peekable(), b.split('/').peekable());
    loop {
        match (a_parts.next(), b_parts.next()) {
            (Some(a_name), Some(b_name)) => {
                // A part with more after it is a folder.
                let (a_folder, b_folder) = (a_parts.peek().is_some(), b_parts.peek().is_some());
                let order = b_folder
                    .cmp(&a_folder)
                    .then_with(|| a_name.to_lowercase().cmp(&b_name.to_lowercase()))
                    .then_with(|| a_name.cmp(b_name));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn folders_sort_before_files_at_every_level() {
        let mut paths = vec![
            "README.md",
            "crates/dove/src/main.rs",
            "Cargo.toml",
            "crates/dove-git/src/lib.rs",
            "crates/dove/Cargo.toml",
            "crates/dove/src/changes/mod.rs",
            "crates/Zed.txt",
            "build.rs",
        ];
        paths.sort_by(|a, b| tree_order(a, b));
        assert_eq!(
            paths,
            vec![
                "crates/dove/src/changes/mod.rs",
                "crates/dove/src/main.rs",
                "crates/dove/Cargo.toml",
                "crates/dove-git/src/lib.rs",
                "crates/Zed.txt",
                "build.rs",
                "Cargo.toml",
                "README.md",
            ]
        );
        assert_eq!(tree_order("a/b.rs", "a/b.rs"), Ordering::Equal);
        assert_eq!(tree_order("a/B.rs", "a/b.rs"), Ordering::Less);
    }

    #[test]
    fn pictures_are_known_by_extension_and_paths_show_with_slashes() {
        assert!(is_image("assets/Logo.PNG"));
        assert!(is_image("a.b/photo.jpeg"));
        assert!(!is_image("icons/mark.svg"));
        assert!(!is_image("png"));
        assert!(!is_image("src/png/mod.rs"));
        let root = Path::new("/repo");
        assert_eq!(display_path(root, Path::new("/repo/src/main.rs")), "src/main.rs");
        assert_eq!(display_path(root, Path::new("/elsewhere/x.rs")), "/elsewhere/x.rs");
    }
}
