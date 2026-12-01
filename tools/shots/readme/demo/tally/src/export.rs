//! A month's entries as CSV, for spreadsheets.

use std::fmt::Write as _;

use crate::{date::Month, parse::Ledger};

pub fn csv(ledger: &Ledger, month: Month) -> String {
    let mut out = String::from("date,category,payee,amount,tags\n");
    for entry in ledger.entries_in(month) {
        let _ = writeln!(
            out,
            "{},{},{},{},{}",
            entry.date,
            entry.category,
            quoted(&entry.payee),
            entry.amount.to_string().replace(',', ""),
            entry.tags.join(" "),
        );
    }
    out
}

/// A field as CSV writes it: quoted when it holds a comma or a quote.
fn quoted(field: &str) -> String {
    if field.contains([',', '"']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_payees_with_commas() {
        assert_eq!(quoted("Smith, Jones & Co"), "\"Smith, Jones & Co\"");
        assert_eq!(quoted("Corner Market"), "Corner Market");
    }
}
