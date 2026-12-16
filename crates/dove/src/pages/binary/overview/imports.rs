//! The Imports card's rows: imports grouped by library, in the order the
//! file lists them, with Windows' API sets (`api-ms-win-…`, `ext-ms-…`:
//! names the loader maps to the real DLL) folded into one row at the end,
//! since a program names dozens of them for a few functions each.

use dove_binary::wire::overview::{SymbolRow, by_library};

/// One row of the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// What the row says: `KERNEL32.dll`, or `api-ms-win-*` for the sets.
    pub name: String,
    /// How many API sets the row folds (0 for a library).
    pub sets: usize,
    /// Indexes of its imports in the rows.
    pub members: Vec<usize>,
}

/// The name the folded API sets' row shows.
pub const API_SETS: &str = "api-ms-win-*";

fn is_api_set(library: &str) -> bool {
    let library = library.to_ascii_lowercase();
    library.starts_with("api-ms-win-") || library.starts_with("ext-ms-")
}

/// The card's rows for `rows`.
pub fn groups(rows: &[SymbolRow]) -> Vec<Group> {
    let mut libraries = Vec::new();
    let mut sets = Group { name: API_SETS.to_owned(), sets: 0, members: Vec::new() };
    for (library, members) in by_library(rows) {
        if is_api_set(&library) {
            sets.sets += 1;
            sets.members.extend(members);
        } else {
            libraries.push(Group { name: library, sets: 0, members });
        }
    }
    if sets.sets > 0 {
        libraries.push(sets);
    }
    libraries
}

/// The label of the card's head: `412 from 23 DLLs`, counting each API set
/// as the DLL it is named as.
pub fn head_label(imports: usize, groups: &[Group], pe: bool) -> String {
    let libraries: usize = groups.iter().map(|group| group.sets.max(1)).sum();
    let noun = match (pe, libraries) {
        (true, 1) => "DLL",
        (true, _) => "DLLs",
        (false, 1) => "library",
        (false, _) => "libraries",
    };
    format!("{imports} from {libraries} {noun}")
}

/// `api-ms-win-*  17 sets`, a library's own name otherwise.
pub fn row_label(group: &Group) -> String {
    match group.sets {
        0 => group.name.clone(),
        1 => format!("{}  1 set", group.name),
        n => format!("{}  {n} sets", group.name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn import(name: &str, library: &str) -> SymbolRow {
        SymbolRow { name: name.into(), library: Some(library.into()), ..SymbolRow::default() }
    }

    #[test]
    fn api_sets_fold_into_one_row_at_the_end() {
        let rows = [
            import("SetMapMode", "GDI32.dll"),
            import("GetLastError", "api-ms-win-core-errorhandling-l1-1-0.dll"),
            import("ReadFile", "KERNEL32.dll"),
            import("SetLastError", "api-ms-win-core-errorhandling-l1-1-0.dll"),
            import("GetDpi", "ext-ms-win-ntuser-window-l1-1-0.dll"),
            import("CreateFileW", "kernel32.dll"),
        ];
        let groups = groups(&rows);
        let names: Vec<String> = groups.iter().map(row_label).collect();
        assert_eq!(names, ["GDI32.dll", "KERNEL32.dll", "api-ms-win-*  2 sets"]);
        assert_eq!(groups[1].members, vec![2, 5], "a library's name is matched without case");
        assert_eq!(groups[2].members, vec![1, 3, 4]);
        assert_eq!(head_label(rows.len(), &groups, true), "6 from 4 DLLs");
    }

    #[test]
    fn a_file_without_api_sets_has_only_libraries() {
        let rows = [import("printf", "libc.so.6")];
        let groups = groups(&rows);
        assert_eq!(groups.len(), 1);
        assert_eq!(head_label(1, &groups, false), "1 from 1 library");
        assert!(groups.iter().all(|group| group.sets == 0));
    }
}
