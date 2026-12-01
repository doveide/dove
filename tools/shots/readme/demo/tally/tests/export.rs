use tally::{export, parse};

const NOVEMBER: &str = include_str!("../examples/november.ledger");

#[test]
fn csv_has_a_row_per_entry() {
    let ledger = parse(NOVEMBER).unwrap();
    let csv = export::csv(&ledger, "2026-11".parse().unwrap());
    assert_eq!(csv.lines().count(), 1 + ledger.entries.len());
    assert!(csv.starts_with("date,category,payee,amount,tags\n"));
}

#[test]
fn csv_amounts_have_no_thousands_commas() {
    let ledger = parse(NOVEMBER).unwrap();
    let csv = export::csv(&ledger, "2026-11".parse().unwrap());
    assert!(csv.contains("2026-11-01,income,Northwind Ltd,3200.00,salary"));
}
