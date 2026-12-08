//! Local endpoints between doves and their tools, and the URL-scheme handler
//! ([`scheme`]).
//!
//! An [`Endpoint`] is a named pipe (`\\.\pipe\<name>`) on Windows and a Unix
//! socket (`<runtime dir>/<name>.sock`, the runtime dir being
//! `XDG_RUNTIME_DIR` or else the temporary folder) elsewhere. Both carry a
//! byte stream in each direction ([`Stream`]); one [`Listener`] serves
//! connections one at a time, each handed to its caller.

use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub mod scheme;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
use windows as imp;

/// Where a dove (or its tools) can be reached on this machine, by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    path: PathBuf,
}

impl Endpoint {
    /// The endpoint `name` of this user: `\\.\pipe\<name>` on Windows,
    /// `<runtime dir>/<name>.sock` elsewhere.
    pub fn for_name(name: &str) -> Self {
        Self { path: imp::dir().join(imp::file_name(name)) }
    }

    /// `<name>-<user>`: one per user of the machine (named pipes are shared
    /// by every session).
    pub fn for_user(name: &str) -> Self {
        Self::for_name(&format!("{name}-{}", user_part(&imp::user())))
    }

    /// Where it lives, for messages.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Connect to whoever listens. On Windows a pipe whose every instance is
    /// serving another client is retried for up to `wait`.
    pub fn connect(&self, wait: Duration) -> io::Result<Stream> {
        imp::connect(&self.path, wait).map(Stream)
    }

    /// Start serving the endpoint. Fails when another process serves it
    /// already (a socket nobody answers on any more is replaced).
    pub fn listen(&self) -> io::Result<Listener> {
        imp::Listener::bind(&self.path).map(Listener)
    }

    /// The names (as given to [`Endpoint::for_name`]) of the endpoints that
    /// start with `prefix` and are being served now.
    pub fn list(prefix: &str) -> io::Result<Vec<String>> {
        let dir = imp::dir();
        let mut names: Vec<String> = std::fs::read_dir(&dir)?
            .filter_map(Result::ok)
            .filter_map(|entry| endpoint_name(entry.file_name().to_str()?, prefix).map(str::to_owned))
            // A socket outlives its process: only the ones that answer.
            .filter(|name| imp::LISTING_IS_LIVE || imp::connect(&dir.join(imp::file_name(name)), Duration::ZERO).is_ok())
            .collect();
        names.sort_unstable();
        names.dedup();
        Ok(names)
    }
}

/// `user` reduced to what is safe in an endpoint name.
fn user_part(user: &str) -> String {
    user.chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').collect()
}

/// The endpoint name behind a directory entry `file`, when it starts with
/// `prefix`: sockets carry a `.sock` suffix, pipes none.
fn endpoint_name<'a>(file: &'a str, prefix: &str) -> Option<&'a str> {
    let name = if imp::SUFFIX.is_empty() { file } else { file.strip_suffix(imp::SUFFIX)? };
    name.starts_with(prefix).then_some(name)
}

/// One connection, both ways. `&Stream` reads and writes too, so one
/// thread can read lines through a `BufReader` while answering on it.
#[derive(Debug)]
pub struct Stream(imp::Stream);

impl Stream {
    /// Wait until the other end has read what was written (a pipe's buffers
    /// flushed), e.g. before the process exits. Sockets need nothing.
    pub fn drain(&self) -> io::Result<()> {
        imp::drain(&self.0)
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Read for &Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.0).read(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Write for &Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&self.0).flush()
    }
}

/// A served endpoint.
#[derive(Debug)]
pub struct Listener(imp::Listener);

impl Listener {
    /// Wait for the next client. On Windows the next pipe instance is up
    /// before this returns, so clients never find the name missing. On Unix
    /// the liveness checks of [`Endpoint::listen`] and [`Endpoint::list`]
    /// arrive here too, as connections that close without a word: a client
    /// that sends nothing is no request.
    pub fn accept(&mut self) -> io::Result<Stream> {
        self.0.accept().map(Stream)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};

    use super::*;

    #[test]
    fn user_names_are_reduced_to_safe_characters() {
        assert_eq!(user_part(r"DOMAIN\Ada Lovelace"), "DOMAINAdaLovelace");
        assert_eq!(user_part("ada_l-1"), "ada_l-1");
        assert_eq!(user_part("../x"), "x");
    }

    #[test]
    fn entries_name_their_endpoints() {
        let file = format!("dove-automation-12{}", imp::SUFFIX);
        assert_eq!(endpoint_name(&file, "dove-automation-"), Some("dove-automation-12"));
        assert_eq!(endpoint_name(&file, "dove-instance-"), None);
        if !imp::SUFFIX.is_empty() {
            // Not a socket of ours.
            assert_eq!(endpoint_name("dove-automation-12.log", "dove-automation-"), None);
        }
    }

    #[test]
    fn a_client_and_the_server_talk_both_ways() {
        let name = format!("dove-os-test-{}", std::process::id());
        let endpoint = Endpoint::for_name(&name);
        let mut listener = endpoint.listen().unwrap();
        // One server per name.
        assert!(endpoint.listen().is_err());
        let server = std::thread::spawn(move || {
            // The second `listen` above checked the socket by connecting
            // (Unix): that connection comes first and closes unheard.
            let (stream, line) = loop {
                let stream = listener.accept().unwrap();
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_ok_and(|read| read > 0) {
                    break (stream, line);
                }
            };
            (&stream).write_all(format!("got {line}").as_bytes()).unwrap();
            stream.drain().unwrap();
            listener
        });
        let stream = endpoint.connect(Duration::from_secs(5)).unwrap();
        (&stream).write_all(b"hello\n").unwrap();
        let mut answer = String::new();
        BufReader::new(&stream).read_line(&mut answer).unwrap();
        assert_eq!(answer, "got hello\n");
        assert!(Endpoint::list("dove-os-test-").unwrap().contains(&name));
        drop(stream);
        drop(server.join().unwrap());
        assert!(!Endpoint::list("dove-os-test-").unwrap().contains(&name));
        assert!(Endpoint::for_name(&format!("{name}-none")).connect(Duration::ZERO).is_err());
    }
}
