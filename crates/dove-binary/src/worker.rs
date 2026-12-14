//! Analysis workers: dove started again as `dove --binary-worker --state-dir
//! DIR ZWORD-ARGS...`, one process per concurrent analysis call, under the
//! memory and CPU limits Zword's pool sets (a Job Object on Windows,
//! rlimits or a cgroup elsewhere). A worker reads requests on its standard
//! input and writes replies on its standard output.

use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};

/// The first argument of a worker's command line.
pub const SWITCH: &str = "--binary-worker";

/// The argument after [`SWITCH`]: the folder of the installation key the
/// worker shares with its server.
pub(crate) const STATE_DIR: &str = "--state-dir";

/// The first thing dove's `main` does: when this process was started as an
/// analysis worker, run as one and exit; otherwise return at once.
///
/// It must come before anything else starts: the worker protocol owns
/// standard output, and on Windows the worker's Job Object lets it start no
/// other process.
pub fn run_if_asked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(SWITCH)) {
        return;
    }
    let code = match run(args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("dove: binary analysis worker: {error:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    if args.next().as_deref() != Some(OsStr::new(STATE_DIR)) {
        bail!("{SWITCH} takes {STATE_DIR} DIR first");
    }
    let state = PathBuf::from(args.next().with_context(|| format!("{STATE_DIR} takes a folder"))?);
    zword::store::trust::use_state_directory(&state)?;
    zword::server::embed::run_worker(args)
}
