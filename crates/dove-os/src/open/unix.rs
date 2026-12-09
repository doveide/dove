//! A terminal window that runs one command through a script: the script
//! records its shell's pid and the command's exit status in files next to
//! it, so dove can wait for the command whether or not the terminal app
//! returns at once (macOS `open`, GNOME Terminal's server).

use std::{
    path::{Path, PathBuf},
    process::Child,
    time::{Duration, Instant},
};

use crate::{Error, Result};

/// How long a terminal may take to start the script before dove gives up.
const STARTING: Duration = Duration::from_secs(30);

/// A script in a folder of its own under the temp folder, and the files it
/// writes.
pub(super) struct Script {
    dir: PathBuf,
    pub(super) path: PathBuf,
}

impl Script {
    /// Write the script that runs `program args` in a window titled `title`;
    /// `extension` is what the terminal app opens (`.command` for macOS
    /// Terminal).
    pub(super) fn write(title: &str, program: &Path, args: &[String], extension: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("dove-terminal-{}-{}", std::process::id(), unique()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("run{extension}"));
        std::fs::write(&path, script(title, program, args, &dir))?;
        crate::paths::make_executable(&path, Some(0o700))?;
        Ok(Script { dir, path })
    }

    /// Wait until the command ends: its status, `Ok(false)` when the window
    /// closed before it did. `launcher` is the process that opened the
    /// terminal, which may exit at once.
    pub(super) fn wait(&self, mut launcher: Child) -> Result<bool> {
        let result = self.wait_for(&mut launcher);
        // A terminal that is the window (kitty, xterm) outlives the command
        // while it waits for Return: reap it when it goes.
        std::thread::spawn(move || launcher.wait());
        result
    }

    fn wait_for(&self, launcher: &mut Child) -> Result<bool> {
        let started = Instant::now();
        let mut launcher_done = false;
        loop {
            if let Some(status) = self.status() {
                return Ok(status == 0);
            }
            let shell = std::fs::read_to_string(self.dir.join("pid")).ok().and_then(|pid| pid.trim().parse::<u32>().ok());
            match shell {
                Some(pid) if !crate::process::alive(pid) => return Ok(self.status() == Some(0)),
                Some(_) => {}
                None => {
                    if !launcher_done && let Some(status) = launcher.try_wait()? {
                        launcher_done = true;
                        if !status.success() && self.status().is_none() && !self.dir.join("pid").exists() {
                            return Err(Error::Os(format!("the terminal didn't start ({status})")));
                        }
                    }
                    if started.elapsed() > STARTING {
                        return Err(Error::Os("the terminal didn't start the command".into()));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn status(&self) -> Option<i32> {
        std::fs::read_to_string(self.dir.join("status")).ok()?.trim().parse().ok()
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A number no other script of this process has.
fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// `text` as one sh word.
pub(super) fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The sh script: title the window, note the shell's pid, run the command,
/// note its status, and on failure keep the window until Return.
fn script(title: &str, program: &Path, args: &[String], dir: &Path) -> String {
    let dir = dir.to_string_lossy();
    let mut command = quote(&program.to_string_lossy());
    for arg in args {
        command.push(' ');
        command.push_str(&quote(arg));
    }
    format!(
        "#!/bin/sh\n\
         echo $$ > {pid}\n\
         printf '\\033]0;%s\\007' {title}\n\
         {command}\n\
         status=$?\n\
         echo $status > {status}\n\
         if [ $status -ne 0 ]; then\n  \
           echo\n  \
           printf 'It failed (exit status %s). Press Return to close this window.' $status\n  \
           read _\n\
         fi\n\
         exit $status\n",
        pid = quote(&format!("{dir}/pid")),
        status = quote(&format!("{dir}/status")),
        title = quote(title),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_quotes_every_word() {
        let text = script("Installing Go", Path::new("/usr/bin/sudo"), &["apt-get".into(), "it's".into()], Path::new("/tmp/d"));
        assert!(text.contains("'/usr/bin/sudo' 'apt-get' 'it'\\''s'\n"), "{text}");
        assert!(text.contains("echo $$ > '/tmp/d/pid'"));
        assert!(text.contains("echo $status > '/tmp/d/status'"));
    }

    /// The script's output (a title escape, the failure prompt) goes nowhere,
    /// not into the test run's own output.
    #[test]
    fn waiting_reads_the_status_the_script_writes() {
        use std::process::{Command, Stdio};
        let script = Script::write("t", Path::new("/bin/sh"), &["-c".into(), "exit 3".into()], ".sh").unwrap();
        let launcher = Command::new("/bin/sh").arg(&script.path).stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
        assert!(!script.wait(launcher).unwrap());
        let script = Script::write("t", Path::new("/bin/sh"), &["-c".into(), "true".into()], ".sh").unwrap();
        let launcher = Command::new("/bin/sh").arg(&script.path).stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
        assert!(script.wait(launcher).unwrap());
    }
}
