use tally::{Money, Report, Standing, parse};

const NOVEMBER: &str = include_str!("../examples/november.ledger");

fn november() -> Report {
    let ledger = parse(NOVEMBER).expect("the example ledger parses");
    Report::for_month(&ledger, "2026-11".parse().unwrap())
}

#[test]
fn november_adds_up() {
    let report = november();
    assert_eq!(report.income, Money::from_cents(362_000));
    assert_eq!(report.net(), report.income - report.total_spent());
}

#[test]
fn dining_went_over_budget() {
    let report = november();
    let dining = report.rows.iter().find(|row| row.category == "dining").unwrap();
    assert_eq!(dining.standing, Some(Standing::Over));
}

#[test]
fn rent_has_no_budget() {
    let report = november();
    let rent = report.rows.iter().find(|row| row.category == "rent").unwrap();
    assert_eq!(rent.limit, None);
    assert!(report.render(false).contains("November 2026"));
}
