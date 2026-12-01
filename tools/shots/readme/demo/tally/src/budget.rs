//! Monthly limits per category, and how a month's spending compares.

use crate::money::Money;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Budget {
    pub category: String,
    pub limit: Money,
}

/// Where spending stands against a budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Under,
    /// 90% or more of the limit used.
    Near,
    Over,
}

impl Budget {
    pub fn new(category: &str, limit: Money) -> Self {
        Budget { category: category.to_lowercase(), limit }
    }

    /// What is left after `spent` (a positive amount); negative when over.
    pub fn remaining(&self, spent: Money) -> Money {
        self.limit - spent
    }

    /// How much of the limit `spent` used, in whole percent.
    pub fn used_percent(&self, spent: Money) -> u32 {
        if self.limit == Money::ZERO {
            return 0;
        }
        (spent.cents() * 100 / self.limit.cents()).max(0) as u32
    }

    pub fn standing(&self, spent: Money) -> Standing {
        match self.used_percent(spent) {
            0..90 => Standing::Under,
            90..=100 => Standing::Near,
            _ => Standing::Over,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standing_follows_the_limit() {
        let food = Budget::new("Groceries", Money::from_cents(45_000));
        assert_eq!(food.category, "groceries");
        assert_eq!(food.standing(Money::from_cents(12_000)), Standing::Under);
        assert_eq!(food.standing(Money::from_cents(43_000)), Standing::Near);
        assert_eq!(food.standing(Money::from_cents(51_000)), Standing::Over);
        assert_eq!(food.remaining(Money::from_cents(51_000)), Money::from_cents(-6_000));
    }
}
