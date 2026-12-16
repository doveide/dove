//! The shape of a DEX's class tree: packages nested by their dotted parts,
//! chains of packages holding nothing but one package folded into one row
//! (`com.example.notes`), packages before classes, each sorted. Pure, so
//! the sidebar's tree is tested without an engine.

use std::collections::BTreeMap;

/// One row of the class tree, in pre-order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub depth: usize,
    /// A package's (folded) name, or a class's name in its package.
    pub label: String,
    /// The class's index in the DEX; `None` for a package.
    pub class: Option<usize>,
    /// The full package name of a package row (`com.example.notes.sync`).
    pub package: String,
}

#[derive(Default)]
struct Package {
    packages: BTreeMap<String, Package>,
    classes: Vec<(String, usize)>,
}

/// The tree of `classes` (fully qualified name, class index).
pub fn class_tree(classes: &[(String, usize)]) -> Vec<Item> {
    let mut root = Package::default();
    for (name, index) in classes {
        let (package, class) = dove_binary::wire::dex::split_class(name);
        let mut at = &mut root;
        if !package.is_empty() {
            for part in package.split('.') {
                at = at.packages.entry(part.to_owned()).or_default();
            }
        }
        at.classes.push((class.to_owned(), *index));
    }
    let mut out = Vec::new();
    walk(&root, 0, "", &mut out);
    out
}

fn walk(package: &Package, depth: usize, prefix: &str, out: &mut Vec<Item>) {
    for (name, child) in &package.packages {
        // Fold a chain of packages that hold only one package each.
        let (mut label, mut node) = (name.clone(), child);
        while node.classes.is_empty() && node.packages.len() == 1 {
            let (next, inner) = node.packages.iter().next().expect("one package");
            label = format!("{label}.{next}");
            node = inner;
        }
        let full = if prefix.is_empty() { label.clone() } else { format!("{prefix}.{label}") };
        out.push(Item { depth, label, class: None, package: full.clone() });
        walk(node, depth + 1, &full, out);
    }
    let mut classes = package.classes.clone();
    classes.sort();
    for (label, index) in classes {
        out.push(Item { depth, label, class: Some(index), package: prefix.to_owned() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn rows(items: &[Item]) -> Vec<String> {
        items
            .iter()
            .map(|item| format!("{}{}{}", "  ".repeat(item.depth), item.label, if item.class.is_some() { "" } else { "/" }))
            .collect()
    }

    #[test]
    fn packages_fold_and_nest_as_in_frame_d1() {
        let classes = [
            ("com.example.notes.sync.SyncService".to_owned(), 3),
            ("com.example.notes.sync.NativeBridge".to_owned(), 4),
            ("com.example.notes.ui.MainActivity".to_owned(), 1),
            ("com.example.notes.App".to_owned(), 0),
            ("Top".to_owned(), 9),
        ];
        assert_eq!(
            rows(&class_tree(&classes)),
            ["com.example.notes/", "  sync/", "    NativeBridge", "    SyncService", "  ui/", "    MainActivity", "  App", "Top"]
        );
        let tree = class_tree(&classes);
        assert_eq!(tree[1].package, "com.example.notes.sync");
        assert_eq!(tree[2].class, Some(4));
        assert_eq!(tree[2].package, "com.example.notes.sync");
    }

    #[test]
    fn a_package_with_classes_is_not_folded_into_its_child() {
        let classes = [("a.b.C".to_owned(), 0), ("a.b.c.D".to_owned(), 1)];
        assert_eq!(rows(&class_tree(&classes)), ["a.b/", "  c/", "    D", "  C"]);
    }
}
