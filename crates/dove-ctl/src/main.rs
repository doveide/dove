//! `dove-ctl`: send automation requests to a dove started with
//! `DOVE_AUTOMATION=1` (see crates/dove/src/automation) and print the
//! answers, one JSON line each.
//!
//! ```text
//! dove-ctl [<pid>|auto] '<json>' ['<json>' …]
//! dove-ctl [<pid>|auto] --script <file.jsonl|->
//! dove-ctl list
//! ```

use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    process::ExitCode,
    thread,
    time::Duration,
};

use serde_json::Value;

const PIPE_DIR: &str = r"\\.\pipe\";
const PIPE_PREFIX: &str = "dove-automation-";
/// `ERROR_PIPE_BUSY`: every instance is taken; the server makes another.
const ERROR_PIPE_BUSY: i32 = 231;

const USAGE: &str = "\
Usage:
  dove-ctl [<pid>|auto] '<json>' ['<json>' ...]   send requests
  dove-ctl [<pid>|auto] --script <file.jsonl|->   send a file's lines (- for stdin)
  dove-ctl list                                   list dove processes serving automation

Start dove with DOVE_AUTOMATION=1. `auto` (the default) picks the only one running.
Requests: {\"cmd\":\"key\",\"keys\":\"ctrl-p\"}, {\"cmd\":\"type\",\"text\":\"main.rs\"},
  {\"cmd\":\"click\",\"x\":100,\"y\":200,\"button\":\"left\",\"count\":1,\"modifiers\":\"ctrl\"},
  {\"cmd\":\"move\",\"x\":1,\"y\":2}, {\"cmd\":\"drag\",\"from\":[1,2],\"to\":[3,4]},
  {\"cmd\":\"scroll\",\"x\":1,\"y\":2,\"dy\":3}, {\"cmd\":\"action\",\"name\":\"dove::OpenSettings\"},
  {\"cmd\":\"screenshot\",\"path\":\"C:/tmp/dove.png\"}, {\"cmd\":\"state\"}, {\"cmd\":\"stats\"},
  {\"cmd\":\"drop\",\"x\":1,\"y\":2,\"paths\":[\"C:/a.png\"]},
  {\"cmd\":\"active\",\"active\":true}, {\"cmd\":\"wait\",\"ms\":500},
  {\"cmd\":\"record\",\"dir\":\"C:/tmp/frames\",\"fps\":30,\"seconds\":8}, {\"cmd\":\"record_stop\"}, {\"cmd\":\"quit\"}
Add \"window\":\"dock\" to send a request to the desktop dock's window.
Script lines that are blank or start with # are skipped.";

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("dove-ctl: {error}");
            ExitCode::from(2)
        },
    }
}

/// Whether every request succeeded.
fn run() -> Result<bool, String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            println!("{USAGE}");
            return Ok(true);
        },
        Some("list") => {
            for pid in servers()? {
                println!("{pid}");
            }
            return Ok(true);
        },
        _ => {},
    }
    let target = match args.first() {
        Some(first) if first == "auto" || first.parse::<u32>().is_ok() => args.remove(0),
        _ => "auto".to_owned(),
    };
    let requests = match args.iter().position(|arg| arg == "--script") {
        Some(index) => {
            let path = args.get(index + 1).ok_or("--script needs a file")?;
            script_lines(path)?
        },
        None => args,
    };
    if requests.is_empty() {
        return Err(format!("no requests\n\n{USAGE}"));
    }
    let pid = match target.as_str() {
        "auto" => only_server()?,
        pid => pid.parse().map_err(|_| format!("bad pid {pid:?}"))?,
    };
    let pipe = connect(pid)?;
    let mut reader = BufReader::new(&pipe);
    let mut all_ok = true;
    for request in requests {
        let value: Value = serde_json::from_str(&request).map_err(|error| format!("{request}: invalid JSON: {error}"))?;
        let mut writer = &pipe;
        writeln!(writer, "{value}").map_err(|error| format!("can't send to dove {pid}: {error}"))?;
        let mut response = String::new();
        let read = reader
            .read_line(&mut response)
            .map_err(|error| format!("can't read from dove {pid}: {error}"))?;
        if read == 0 {
            return Err(format!("dove {pid} closed the connection"));
        }
        let response = response.trim_end();
        println!("{response}");
        let ok = serde_json::from_str::<Value>(response)
            .ok()
            .and_then(|response| response.get("ok").and_then(Value::as_bool))
            .unwrap_or(false);
        all_ok &= ok;
    }
    Ok(all_ok)
}

/// The requests in a script: its lines but blank ones and `#` comments.
fn script_lines(path: &str) -> Result<Vec<String>, String> {
    let text = if path == "-" {
        io::read_to_string(io::stdin()).map_err(|error| format!("can't read stdin: {error}"))?
    } else {
        std::fs::read_to_string(path).map_err(|error| format!("can't read {path}: {error}"))?
    };
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

/// The pids of the dove processes serving automation.
fn servers() -> Result<Vec<u32>, String> {
    let entries = std::fs::read_dir(PIPE_DIR).map_err(|error| format!("can't list {PIPE_DIR}: {error}"))?;
    let mut pids: Vec<u32> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.strip_prefix(PIPE_PREFIX)?.parse().ok())
        .collect();
    pids.sort_unstable();
    pids.dedup();
    Ok(pids)
}

fn only_server() -> Result<u32, String> {
    match servers()?.as_slice() {
        [] => Err("no dove is serving automation (start it with DOVE_AUTOMATION=1)".into()),
        [pid] => Ok(*pid),
        pids => Err(format!("several doves serve automation, pick a pid: {pids:?}")),
    }
}

fn connect(pid: u32) -> Result<File, String> {
    let name = format!("{PIPE_DIR}{PIPE_PREFIX}{pid}");
    for _ in 0..50 {
        match OpenOptions::new().read(true).write(true).open(&name) {
            Ok(pipe) => return Ok(pipe),
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => thread::sleep(Duration::from_millis(100)),
            Err(error) => return Err(format!("can't connect to {name}: {error}")),
        }
    }
    Err(format!("{name} stayed busy"))
}
