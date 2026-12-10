//! The wire format between dove and its daemon: length-prefixed frames over
//! loopback TCP, each a JSON control message or raw terminal bytes (PTY
//! output can be megabytes of replay; base64 would inflate it by a third).
//!
//! A frame is `[len: u32 LE][kind: u8][payload; len]`. The first frame on
//! every connection is the client's [`ClientMsg::Hello`].

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Bumped on any incompatible change to the messages below, so a dove talks
/// only to a daemon from the same build family.
pub const PROTOCOL_VERSION: u32 = 1;

/// The largest frame either side accepts: a full scrollback replay plus
/// headroom, small enough that a corrupt length can't make us allocate GBs.
pub(crate) const MAX_FRAME: usize = 16 << 20;

const KIND_CONTROL: u8 = 0;
const KIND_DATA: u8 = 1;

/// What to run in a new daemon-owned PTY.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SpawnSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Added on top of the daemon's environment and `TERM`/`COLORTERM`.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    /// Labels the UI uses to put the session back where it was.
    pub host: String,
    pub group: String,
    pub title: String,
}

/// A daemon session as `list`/`attach` report it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SessionInfo {
    pub id: u64,
    pub host: String,
    pub group: String,
    pub title: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Unix ms.
    pub started_ms: u64,
    /// Unix ms of the last PTY output, `started_ms` before any.
    pub last_output_ms: u64,
    pub attached: bool,
    /// Unix ms when the last attachment ended; `None` while attached or if
    /// never attached.
    pub detached_ms: Option<u64>,
    /// Set once the child has exited and its output is drained.
    pub exit_code: Option<i32>,
    pub scrollback_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) enum ClientMsg {
    /// `build` names the dove build the client expects (its daemon dir's
    /// name, see [`super::install`]); a daemon of another build refuses.
    Hello {
        token: String,
        version: u32,
        #[serde(default)]
        build: String,
    },
    List,
    Create(SpawnSpec),
    Kill {
        id: u64,
    },
    /// Turns the connection into that session's attachment: from then on
    /// data frames are input, and closing the connection detaches.
    Attach {
        id: u64,
        cols: u16,
        rows: u16,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) enum ServerMsg {
    HelloOk {
        pid: u32,
        started_ms: u64,
        version: u32,
        #[serde(default)]
        build: String,
    },
    Sessions(Vec<SessionInfo>),
    Created {
        id: u64,
    },
    Done,
    /// Followed by one data frame of `replay_len` bytes when non-zero, then
    /// live output.
    Attached {
        info: Box<SessionInfo>,
        offline_ms: Option<u64>,
        replay_len: u64,
    },
    Exited {
        code: i32,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
}

/// The `io::ErrorKind` a daemon error maps back to on the client.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum ErrorCode {
    NotFound,
    Unsupported,
    PermissionDenied,
    InvalidInput,
    Other,
}

impl ServerMsg {
    pub(crate) fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error { code, message: message.into() }
    }
}

impl ErrorCode {
    pub(crate) fn into_io(self, message: String) -> io::Error {
        let kind = match self {
            Self::NotFound => io::ErrorKind::NotFound,
            Self::Unsupported => io::ErrorKind::Unsupported,
            Self::PermissionDenied => io::ErrorKind::PermissionDenied,
            Self::InvalidInput => io::ErrorKind::InvalidInput,
            Self::Other => io::ErrorKind::Other,
        };
        io::Error::new(kind, message)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Frame {
    Control(Vec<u8>),
    Data(Vec<u8>),
}

pub(crate) fn write_control<T: Serialize>(w: &mut impl Write, msg: &T) -> io::Result<()> {
    let json = serde_json::to_vec(msg).map_err(io::Error::other)?;
    write_frame(w, KIND_CONTROL, &json)
}

pub(crate) fn write_data(w: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    write_frame(w, KIND_DATA, bytes)
}

fn write_frame(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
    }
    let mut header = [0u8; 5];
    header[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[4] = kind;
    w.write_all(&header)?;
    w.write_all(payload)?;
    w.flush()
}

/// The next frame, or `None` when the peer closed between frames.
pub(crate) fn read_frame(r: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut header = [0u8; 5];
    let mut got = 0;
    while got < header.len() {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    // Grow with the bytes that arrive, not the length the peer declares.
    let mut payload = Vec::new();
    r.take(len as u64).read_to_end(&mut payload)?;
    if payload.len() < len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    match header[4] {
        KIND_CONTROL => Ok(Some(Frame::Control(payload))),
        KIND_DATA => Ok(Some(Frame::Data(payload))),
        kind => Err(io::Error::new(io::ErrorKind::InvalidData, format!("unknown frame kind {kind}"))),
    }
}

pub(crate) fn parse_control<T: DeserializeOwned>(json: &[u8]) -> io::Result<T> {
    serde_json::from_slice(json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// What the fuzz targets in `fuzz/` call.
#[cfg(fuzzing)]
pub mod fuzz {
    use std::fmt::Debug;

    use super::*;

    /// Bytes from the other end of a daemon connection, read frame by frame
    /// as the daemon and the client read them. Every frame and message that
    /// reads writes back to the same one.
    pub fn stream(mut data: &[u8]) {
        while let Ok(Some(frame)) = read_frame(&mut data) {
            match frame {
                Frame::Control(json) => {
                    if let Ok(msg) = parse_control::<ClientMsg>(&json) {
                        round_trip(&msg);
                    }
                    if let Ok(msg) = parse_control::<ServerMsg>(&json) {
                        round_trip(&msg);
                    }
                }
                Frame::Data(bytes) => {
                    let mut wire = Vec::new();
                    write_data(&mut wire, &bytes).expect("a data frame that was read can be written");
                    assert_eq!(read_frame(&mut wire.as_slice()).unwrap(), Some(Frame::Data(bytes)));
                }
            }
        }
    }

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(msg: &T) {
        let mut wire = Vec::new();
        if write_control(&mut wire, msg).is_err() {
            // Larger than a frame once written; the writer refuses it.
            return;
        }
        let Some(Frame::Control(json)) = read_frame(&mut wire.as_slice()).unwrap() else { panic!("a control frame read back as data") };
        assert_eq!(&parse_control::<T>(&json).expect("a written message reads back"), msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hands out `data`, then end of stream, and remembers the largest
    /// buffer a caller asked it to fill.
    struct Recorder {
        data: Vec<u8>,
        pos: usize,
        largest: usize,
    }

    impl std::io::Read for Recorder {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.largest = self.largest.max(buf.len());
            let n = buf.len().min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn declared_length_is_not_reserved_before_the_payload_arrives() {
        let mut data = (MAX_FRAME as u32).to_le_bytes().to_vec();
        data.push(KIND_DATA);
        data.extend_from_slice(b"abc");
        let mut reader = Recorder { data, pos: 0, largest: 0 };
        let err = read_frame(&mut reader).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(reader.largest < 1 << 20, "asked for {} bytes", reader.largest);
    }

    #[test]
    fn frames_roundtrip() {
        let spec = SpawnSpec {
            program: "sh".into(),
            args: vec!["-c".into(), "echo hi".into()],
            cwd: Some(PathBuf::from("/tmp")),
            env: vec![("A".into(), "b".into())],
            cols: 80,
            rows: 24,
            host: "local".into(),
            group: "g".into(),
            title: "t".into(),
        };
        let binary: Vec<u8> = (0..=255).collect();
        let mut wire = Vec::new();
        let hello = ClientMsg::Hello { token: "abc".into(), version: PROTOCOL_VERSION, build: "b1".into() };
        write_control(&mut wire, &hello).unwrap();
        write_data(&mut wire, &binary).unwrap();
        write_control(&mut wire, &ClientMsg::Create(spec.clone())).unwrap();
        write_data(&mut wire, &[]).unwrap();

        let mut r = wire.as_slice();
        let Some(Frame::Control(json)) = read_frame(&mut r).unwrap() else { panic!("expected control") };
        assert_eq!(parse_control::<ClientMsg>(&json).unwrap(), hello);
        assert_eq!(read_frame(&mut r).unwrap(), Some(Frame::Data(binary)));
        let Some(Frame::Control(json)) = read_frame(&mut r).unwrap() else { panic!("expected control") };
        assert_eq!(parse_control::<ClientMsg>(&json).unwrap(), ClientMsg::Create(spec));
        assert_eq!(read_frame(&mut r).unwrap(), Some(Frame::Data(Vec::new())));
        assert_eq!(read_frame(&mut r).unwrap(), None);
    }

    #[test]
    fn bad_frames_are_errors() {
        // Truncated payload.
        let mut wire = Vec::new();
        write_data(&mut wire, b"hello").unwrap();
        wire.truncate(wire.len() - 2);
        assert_eq!(read_frame(&mut wire.as_slice()).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        // Truncated header.
        assert_eq!(read_frame(&mut &[1u8, 0][..]).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        // A length past the cap is refused before allocating.
        let mut huge = ((MAX_FRAME + 1) as u32).to_le_bytes().to_vec();
        huge.push(KIND_DATA);
        assert_eq!(read_frame(&mut huge.as_slice()).unwrap_err().kind(), io::ErrorKind::InvalidData);
        // Unknown kind.
        assert_eq!(read_frame(&mut &[0u8, 0, 0, 0, 9][..]).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
