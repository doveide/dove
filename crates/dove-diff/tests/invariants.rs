//! Property-based line-alignment and round-trip invariants for `dove-diff` (`#502`).

use dove_diff::{Diff, DiffOptions, LineMapping, RowKind, Side};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum EditOp {
    Keep,
    Delete,
    Insert(String),
    Replace(String),
}

fn pool_line() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("fn alpha() {".to_owned()),
        Just("    let x = 1;".to_owned()),
        Just("    let y = 2;".to_owned()),
        Just("    return x + y;".to_owned()),
        Just("}".to_owned()),
        Just(String::new()),
        "[a-z0-9 _]{1,12}",
    ]
}

fn mutated_pair() -> impl Strategy<Value = (Vec<String>, Vec<String>)> {
    let op = prop_oneof![
        4 => Just(EditOp::Keep),
        1 => Just(EditOp::Delete),
        1 => pool_line().prop_map(EditOp::Insert),
        1 => pool_line().prop_map(EditOp::Replace),
    ];
    prop::collection::vec((pool_line(), op), 0..30).prop_map(|steps| {
        let mut old = Vec::new();
        let mut new = Vec::new();
        for (line, op) in steps {
            match op {
                EditOp::Keep => {
                    old.push(line.clone());
                    new.push(line);
                }
                EditOp::Delete => old.push(line),
                EditOp::Insert(inserted) => {
                    old.push(line.clone());
                    new.push(line);
                    new.push(inserted);
                }
                EditOp::Replace(replacement) => {
                    old.push(line);
                    new.push(replacement);
                }
            }
        }
        (old, new)
    })
}

fn check_diff_invariants(old_lines: &[String], new_lines: &[String]) -> Result<(), TestCaseError> {
    let old = if old_lines.is_empty() { String::new() } else { format!("{}\n", old_lines.join("\n")) };
    let new = if new_lines.is_empty() { String::new() } else { format!("{}\n", new_lines.join("\n")) };
    let diff = Diff::new(&old, &new, &DiffOptions::default());

    let mut seen_old = Vec::new();
    let mut seen_new = Vec::new();
    for row in diff.rows() {
        match row.kind {
            RowKind::Context => {
                let o = row.old.expect("context row has old");
                let n = row.new.expect("context row has new");
                seen_old.push(o);
                seen_new.push(n);
                prop_assert_eq!(&old_lines[o], &new_lines[n]);
                prop_assert_eq!(diff.map_line(Side::Old, o), LineMapping::Kept(n));
                prop_assert_eq!(diff.map_line(Side::New, n), LineMapping::Kept(o));
            }
            RowKind::Removed => {
                let o = row.old.expect("removed row has old");
                seen_old.push(o);
                prop_assert!(
                    matches!(diff.map_line(Side::Old, o), LineMapping::Changed { .. }),
                    "removed old line {o} must map to Changed"
                );
            }
            RowKind::Added => {
                let n = row.new.expect("added row has new");
                seen_new.push(n);
                prop_assert!(matches!(diff.map_line(Side::New, n), LineMapping::Changed { .. }), "added new line {n} must map to Changed");
            }
        }
    }
    let expected_old: Vec<usize> = (0..diff.old_lines().len()).collect();
    let expected_new: Vec<usize> = (0..diff.new_lines().len()).collect();
    prop_assert_eq!(seen_old, expected_old);
    prop_assert_eq!(seen_new, expected_new);
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    /// Mutating `old` into `new` ensures substantial `RowKind::Context` overlap
    /// so `map_line` round-trips for kept lines and `Changed` mappings for
    /// removed/added lines are exercised across every diff shape.
    #[test]
    fn mutated_diff_rows_reconstruct_both_sides_and_map_line_roundtrips(
        (old_lines, new_lines) in mutated_pair(),
    ) {
        check_diff_invariants(&old_lines, &new_lines)?;
    }

    /// Drawing independently from a small shared line pool stresses duplicate
    /// lines and histogram alignment while preserving exact reconstruction and
    /// `map_line` symmetry.
    #[test]
    fn shared_pool_diff_rows_reconstruct_both_sides_and_map_line_roundtrips(
        old_lines in prop::collection::vec(pool_line(), 0..25),
        new_lines in prop::collection::vec(pool_line(), 0..25),
    ) {
        check_diff_invariants(&old_lines, &new_lines)?;
    }
}
