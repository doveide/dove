//! Reading a ledger: one entry per line, columns two or more spaces apart.
//!
//! ```text
//! # November
//! 2026-11-03  groceries  Corner Market     -42.18  #weekly
//! 2026-11-05  income     Northwind Ltd   3,200.00
//! budget      groceries                    450.00
//! ```

use std::fmt;

use crate::{budget::Budget, date::Month, entry::Entry};

#[derive(Debug, Default)]
pub struct Ledger {
    pub entries: Vec<Entry>,
    pub budgets: Vec<Budget>,
}

impl Ledger {
    /// The entries dated in `month`, in ledger order.
    pub fn entries_in(&self, month: Month) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |entry| entry.date.month() == month)
    }

    /// The month of the latest entry: what `tally report` shows by default.
    pub fn latest_month(&self) -> Option<Month> {
        self.entries.iter().map(|entry| entry.date.month()).max()
    }

    pub fn budget(&self, category: &str) -> Option<&Budget> {
        self.budgets.iter().find(|budget| budget.category == category)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based, as editors count.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

pub fn parse(text: &str) -> Result<Ledger, ParseError> {
    let mut ledger = Ledger::default();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let error = move |message: String| ParseError { line: index + 1, message };
        let fields = columns(line);
        match fields.as_slice() {
            ["budget", category, limit] => {
                let limit = limit.parse().map_err(|e| error(format!("{e}")))?;
                ledger.budgets.push(Budget::new(category, limit));
            }
            [date, category, payee, amount, tags @ ..] => ledger.entries.push(Entry {
                date: date.parse().map_err(error)?,
                category: category.to_lowercase(),
                payee: payee.to_string(),
                amount: amount.parse().map_err(|e| error(format!("{e}")))?,
                tags: tags.iter().filter_map(|tag| tag.strip_prefix('#')).map(str::to_owned).collect(),
            }),
            _ => return Err(error(format!("expected a date, category, payee and amount; found {} columns", fields.len()))),
        }
    }
    Ok(ledger)
}

/// Fields split on tabs or runs of two or more spaces (payees keep their single spaces).
fn columns(line: &str) -> Vec<&str> {
    line.split("  ")
        .flat_map(|part| part.split('\t'))
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::Money;

    #[test]
    fn reads_entries_budgets_and_tags() {
        let ledger = parse("2026-11-03  Groceries  Corner Market  -42.18  #weekly\nbudget  groceries  450\n").unwrap();
        let entry = &ledger.entries[0];
        assert_eq!(entry.payee, "Corner Market");
        assert_eq!(entry.category, "groceries");
        assert_eq!(entry.amount, Money::from_cents(-4218));
        assert!(entry.has_tag("weekly"));
        assert_eq!(ledger.budget("groceries").unwrap().limit, Money::from_cents(45_000));
    }

    #[test]
    fn reports_the_line_of_a_bad_date() {
        let error = parse("# header\n2026-13-01  rent  Landlord  -900\n").unwrap_err();
        assert_eq!(error.line, 2);
        assert_eq!(error.to_string(), "line 2: no such date: 2026-13-01");
    }

    #[test]
    fn skips_comments_and_blank_lines() {
        let ledger = parse("# nothing yet\n\n   \n").unwrap();
        assert!(ledger.entries.is_empty());
        assert_eq!(ledger.latest_month(), None);
    }
}
