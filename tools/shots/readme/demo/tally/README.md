# tally

Plain-text budgets. Write what you spend in a ledger file, one line per
entry, and ask tally where the money went this month.

## Usage

```sh
tally november.ledger
tally november.ledger report 2026-10
tally november.ledger csv 2026-11
tally november.ledger check
```

## The ledger

```text
2026-11-02  groceries   Corner Market        -64.18  #weekly
2026-11-01  income      Northwind Ltd      3,200.00  #salary
budget      groceries                      450.00
```

Columns are two or more spaces (or a tab) apart, so payees keep their
spaces. Amounts are negative for spending; `#tags` follow the amount.

## Building

```sh
cargo build --release
cargo test
```
