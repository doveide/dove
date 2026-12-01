//! One line of a ledger.

use crate::{date::Date, money::Money};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub date: Date,
    /// Lowercase: `groceries`, `rent`, `income`.
    pub category: String,
    pub payee: String,
    /// Negative for spending.
    pub amount: Money,
    /// The `#tags` after the amount, without their `#`.
    pub tags: Vec<String>,
}

impl Entry {
    /// Money coming in: a salary, a refund, a friend paying you back.
    pub fn is_income(&self) -> bool {
        !self.amount.is_negative()
    }

    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }
}
