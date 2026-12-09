//! The sound theme's `message-new-instant`: libcanberra's player finds it
//! in the user's theme; without it, `paplay` plays the freedesktop theme's
//! file. A player is waited on by a thread of its own (no zombie).

use std::{
    io::ErrorKind,
    path::Path,
    process::{Command, Stdio},
};

use crate::{Error, Result};

const EVENT: &str = "message-new-instant";
const FILE: &str = "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga";

pub fn notice() -> Result<()> {
    match play(Command::new("canberra-gtk-play").args(["-i", EVENT])) {
        Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound && Path::new(FILE).exists() => {
            match play(Command::new("paplay").arg(FILE)) {
                Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound => Err(Error::Unsupported("canberra-gtk-play or paplay")),
                played => played,
            }
        }
        Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound => {
            Err(Error::Unsupported("canberra-gtk-play or the freedesktop sound theme"))
        }
        played => played,
    }
}

fn play(command: &mut Command) -> Result<()> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    std::thread::Builder::new().name("notice sound".into()).spawn(move || child.wait())?;
    Ok(())
}
