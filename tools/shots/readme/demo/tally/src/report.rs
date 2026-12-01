//! A month at a glance: spending per category against its budget.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::{budget::Standing, date::Month, money::Money, parse::Ledger};

/// Cells in a budget bar.
const BAR_WIDTH: i64 = 20;

pub struct Row {
    pub category: String,
    pub spent: Money,
    pub limit: Option<Money>,
    pub standing: Option<Standing>,
}

pub struct Report {
    pub month: Month,
    pub income: Money,
    pub rows: Vec<Row>,
}

impl Report {
    pub fn for_month(ledger: &Ledger, month: Month) -> Report {
        let mut spent: BTreeMap<&String, Money> = BTreeMap::new();
        let mut income = Money::ZERO;
        for entry in ledger.entries_in(month) {
            if entry.is_income() {
                income += entry.amount;
            } else {
                *spent.entry(&entry.category).or_default() += entry.amount.abs();
            }
        }
        let rows = spent
            .into_iter()
            .map(|(category, spent)| {
                let budget = ledger.budget(category);
                Row {
                    category: category.clone(),
                    spent,
                    limit: budget.map(|budget| budget.limit),
                    standing: budget.map(|budget| budget.standing(spent)),
                }
            })
            .collect();
        Report { month, income, rows }
    }

    pub fn total_spent(&self) -> Money {
        self.rows.iter().map(|row| row.spent).sum()
    }

    pub fn net(&self) -> Money {
        self.income - self.total_spent()
    }

    /// The report as a table for the terminal; `color` adds ANSI colours.
    pub fn render(&self, color: bool) -> String {
        let paint = |code: &str, text: &str| if color { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_owned() };
        let mut out = String::new();
        let _ = writeln!(out, "{}\n", paint("1", &self.month.name()));
        let _ = writeln!(out, "{}", paint("2", &format!("  {:<14}{:>10}{:>10}", "category", "spent", "budget")));
        for row in &self.rows {
            let budget = row.limit.map(|limit| limit.to_string()).unwrap_or_else(|| "-".into());
            let (code, mark) = match row.standing {
                Some(Standing::Over) => ("31", " over"),
                Some(Standing::Near) => ("33", " near"),
                _ => ("32", ""),
            };
            let bar = row
                .limit
                .map(|limit| {
                    let (filled, empty) = bar(row.spent, limit);
                    paint(code, &filled) + &paint("2", &empty)
                })
                .unwrap_or_default();
            let _ = writeln!(out, "  {:<14}{:>10}{:>10}  {bar}{}", row.category, row.spent, budget, paint(code, mark));
        }
        let _ = writeln!(out, "\n  {:<14}{:>10}", "spent", self.total_spent());
        let _ = writeln!(out, "  {:<14}{:>10}", "income", self.income);
        let _ = writeln!(out, "  {:<14}{}", "net", paint("1;32", &format!("{:>10}", self.net())));
        out
    }
}

/// `spent` against `limit` as a bar of [`BAR_WIDTH`] cells: the filled part and the rest.
fn bar(spent: Money, limit: Money) -> (String, String) {
    let filled = (spent.cents() * BAR_WIDTH / limit.cents().max(1)).clamp(0, BAR_WIDTH) as usize;
    ("━".repeat(filled), "─".repeat(BAR_WIDTH as usize - filled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_fill_with_spending() {
        let limit = Money::from_cents(10_000);
        assert_eq!(bar(Money::ZERO, limit), (String::new(), "─".repeat(20)));
        assert_eq!(bar(Money::from_cents(5_000), limit).0.chars().count(), 10);
        assert_eq!(bar(Money::from_cents(25_000), limit), ("━".repeat(20), String::new()));
    }
}
