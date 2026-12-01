//! Amounts of money, kept in whole cents so sums never drift.

use std::fmt;
use std::iter::Sum;
use std::ops::{Add, AddAssign, Neg, Sub};
use std::str::FromStr;

/// An amount in cents: negative for money going out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Money(i64);

impl Money {
    pub const ZERO: Money = Money(0);

    pub const fn from_cents(cents: i64) -> Self {
        Money(cents)
    }

    pub const fn cents(self) -> i64 {
        self.0
    }

    pub fn is_negative(self) -> bool {
        self.0 < 0
    }

    pub fn abs(self) -> Self {
        Money(self.0.abs())
    }

    /// Split into `parts` amounts that differ by at most a cent and add up
    /// to exactly `self`; the first parts take the remainder.
    pub fn split(self, parts: usize) -> Vec<Money> {
        assert!(parts > 0, "can't split into zero parts");
        let n = parts as i64;
        let (each, rest) = (self.0 / n, self.0 % n);
        (0..n)
            .map(|i| Money(each + if i < rest.abs() { rest.signum() } else { 0 }))
            .collect()
    }

    /// `percent` of this amount, rounded half away from zero.
    pub fn percent(self, percent: i64) -> Money {
        let scaled = self.0 * percent;
        Money((scaled + scaled.signum() * 50) / 100)
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let cents = self.0.unsigned_abs();
        f.pad(&format!("{sign}{}.{:02}", grouped(cents / 100), cents % 100))
    }
}

/// `1234567` as `1,234,567`.
fn grouped(mut n: u64) -> String {
    let mut groups = Vec::new();
    while n >= 1000 {
        groups.push(format!("{:03}", n % 1000));
        n /= 1000;
    }
    groups.push(n.to_string());
    groups.reverse();
    groups.join(",")
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseMoneyError {
    Empty,
    Invalid(String),
    TooPrecise(String),
}

impl fmt::Display for ParseMoneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseMoneyError::Empty => write!(f, "missing amount"),
            ParseMoneyError::Invalid(text) => write!(f, "not an amount: {text}"),
            ParseMoneyError::TooPrecise(text) => write!(f, "more than two decimals: {text}"),
        }
    }
}

impl std::error::Error for ParseMoneyError {}

impl FromStr for Money {
    type Err = ParseMoneyError;

    /// `-1,234.5`, `42`, `.99`: an optional sign, thousands commas, up to two decimals.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim().replace(',', "");
        let (negative, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.as_str()),
        };
        if digits.is_empty() {
            return Err(ParseMoneyError::Empty);
        }
        let invalid = || ParseMoneyError::Invalid(text.clone());
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        if !whole.chars().chain(fraction.chars()).all(|c| c.is_ascii_digit()) {
            return Err(invalid());
        }
        if fraction.len() > 2 {
            return Err(ParseMoneyError::TooPrecise(text.clone()));
        }
        let whole: i64 = if whole.is_empty() { 0 } else { whole.parse().map_err(|_| invalid())? };
        let fraction: i64 = format!("{fraction:0<2}").parse().map_err(|_| invalid())?;
        let cents = whole * 100 + fraction;
        Ok(Money(if negative { -cents } else { cents }))
    }
}

impl Add for Money {
    type Output = Money;
    fn add(self, other: Money) -> Money {
        Money(self.0 + other.0)
    }
}

impl Sub for Money {
    type Output = Money;
    fn sub(self, other: Money) -> Money {
        Money(self.0 - other.0)
    }
}

impl AddAssign for Money {
    fn add_assign(&mut self, other: Money) {
        self.0 += other.0;
    }
}

impl Neg for Money {
    type Output = Money;
    fn neg(self) -> Money {
        Money(-self.0)
    }
}

impl Sum for Money {
    fn sum<I: Iterator<Item = Money>>(iter: I) -> Money {
        iter.fold(Money::ZERO, Add::add)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints() {
        let amount: Money = "-1,234.5".parse().unwrap();
        assert_eq!(amount.cents(), -123_450);
        assert_eq!(amount.to_string(), "-1,234.50");
        assert_eq!(format!("{:>10}", Money::from_cents(99)), "      0.99");
    }

    #[test]
    fn rejects_fractions_of_a_cent() {
        assert!(matches!("3.141".parse::<Money>(), Err(ParseMoneyError::TooPrecise(_))));
        assert!(matches!("12.x".parse::<Money>(), Err(ParseMoneyError::Invalid(_))));
    }

    #[test]
    fn split_adds_up() {
        let parts = Money::from_cents(1000).split(3);
        assert_eq!(parts, [Money::from_cents(334), Money::from_cents(333), Money::from_cents(333)]);
        assert_eq!(parts.into_iter().sum::<Money>(), Money::from_cents(1000));
    }

    #[test]
    fn split_negative_amounts() {
        let parts = Money::from_cents(-1000).split(3);
        assert_eq!(parts.iter().copied().sum::<Money>(), Money::from_cents(-1000));
        assert_eq!(parts[0], Money::from_cents(-334));
    }

    #[test]
    fn percent_rounds_half_away_from_zero() {
        assert_eq!(Money::from_cents(250).percent(15), Money::from_cents(38));
        assert_eq!(Money::from_cents(-250).percent(15), Money::from_cents(-38));
    }
}
