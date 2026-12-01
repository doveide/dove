use std::io::{self, IsTerminal};
use std::{env, fs, process::ExitCode};

use tally::{Month, Report, export, parse};

const USAGE: &str = "usage: tally <ledger> [report [YYYY-MM] | csv YYYY-MM | check]";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("tally: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let [path, command @ ..] = args else {
        return Err(USAGE.into());
    };
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let ledger = parse(&text).map_err(|e| format!("{path}: {e}"))?;
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    let color = io::stdout().is_terminal();
    match command.as_slice() {
        [] | ["report"] => {
            let month = ledger.latest_month().ok_or("the ledger has no entries")?;
            Ok(Report::for_month(&ledger, month).render(color))
        }
        ["report", month] => Ok(Report::for_month(&ledger, month.parse()?).render(color)),
        ["csv", month] => Ok(export::csv(&ledger, month.parse::<Month>()?)),
        ["check"] => Ok(format!("{} entries, {} budgets: ok\n", ledger.entries.len(), ledger.budgets.len())),
        _ => Err(USAGE.into()),
    }
}
