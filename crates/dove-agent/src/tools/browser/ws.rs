//! A minimal WebSocket client (RFC 6455) for the browser's DevTools endpoint
//! on localhost: the opening handshake, masked client frames, fragmented and
//! control frames. No TLS and no extensions; the endpoint needs neither.

use std::{
    hash::{BuildHasher, Hasher},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    time::{Duration, SystemTime},
};

use base64::Engine;

/// The largest message accepted (a full-page screenshot is a few MB).
const MAX_MESSAGE: u64 = 256 * 1024 * 1024;

const TEXT: u8 = 0x1;
const BINARY: u8 = 0x2;
const CONTINUATION: u8 = 0x0;
const CLOSE: u8 = 0x8;
const PING: u8 = 0x9;
const PONG: u8 = 0xA;

#[derive(Debug, PartialEq)]
pub(super) enum Message {
    Text(String),
    Ping(Vec<u8>),
    Close,
}

pub(super) struct Reader {
    stream: BufReader<TcpStream>,
    /// A fragmented message so far.
    partial: Vec<u8>,
}

pub(super) struct Writer {
    stream: TcpStream,
}

/// Connect to `ws://127.0.0.1:<port><path>`.
pub(super) fn connect(port: u16, path: &str, timeout: Duration) -> io::Result<(Reader, Writer)> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let stream = TcpStream::connect_timeout(&address, timeout)?;
    stream.set_nodelay(true)?;
    let mut writer = stream.try_clone()?;
    let mut key = [0u8; 16];
    key[..8].copy_from_slice(&random_u64().to_le_bytes());
    key[8..].copy_from_slice(&random_u64().to_le_bytes());
    let key = base64::engine::general_purpose::STANDARD.encode(key);
    write!(
        writer,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )?;
    writer.flush()?;
    stream.set_read_timeout(Some(timeout))?;
    let mut reader = BufReader::new(stream);
    let mut status = String::new();
    reader.read_line(&mut status)?;
    if status.split_whitespace().nth(1) != Some("101") {
        return Err(io::Error::other(format!("the DevTools endpoint refused the WebSocket: {}", status.trim())));
    }
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    reader.get_ref().set_read_timeout(None)?;
    Ok((Reader { stream: reader, partial: Vec::new() }, Writer { stream: writer }))
}

impl Reader {
    /// The next text message, ping or close; pongs are skipped.
    pub fn read_message(&mut self) -> io::Result<Message> {
        loop {
            let frame = read_frame(&mut self.stream)?;
            match frame.opcode {
                TEXT | BINARY => {
                    self.partial = frame.payload;
                }
                CONTINUATION => {
                    if self.partial.len() as u64 + frame.payload.len() as u64 > MAX_MESSAGE {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "WebSocket message too large"));
                    }
                    self.partial.extend_from_slice(&frame.payload);
                }
                CLOSE => return Ok(Message::Close),
                PING => return Ok(Message::Ping(frame.payload)),
                PONG => continue,
                other => {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, format!("unknown WebSocket opcode {other}")));
                }
            }
            if frame.fin {
                let bytes = std::mem::take(&mut self.partial);
                return String::from_utf8(bytes)
                    .map(Message::Text)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "WebSocket text is not UTF-8"));
            }
        }
    }
}

impl Writer {
    pub fn send_text(&mut self, text: &str) -> io::Result<()> {
        self.stream.write_all(&encode_frame(TEXT, text.as_bytes(), mask()))
    }

    pub fn send_pong(&mut self, payload: &[u8]) -> io::Result<()> {
        self.stream.write_all(&encode_frame(PONG, payload, mask()))
    }

    /// End the connection; the reader's next read fails.
    pub fn shutdown(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[derive(Debug, PartialEq)]
struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

/// One frame as a client sends it: always final, always masked.
fn encode_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | opcode);
    let len = payload.len();
    if len < 126 {
        frame.push(0x80 | len as u8);
    } else if len <= usize::from(u16::MAX) {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, byte)| byte ^ mask[i % 4]));
    frame
}

fn read_frame(reader: &mut impl Read) -> io::Result<Frame> {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head)?;
    let fin = head[0] & 0x80 != 0;
    let opcode = head[0] & 0x0F;
    let masked = head[1] & 0x80 != 0;
    let mut len = u64::from(head[1] & 0x7F);
    if len == 126 {
        let mut bytes = [0u8; 2];
        reader.read_exact(&mut bytes)?;
        len = u64::from(u16::from_be_bytes(bytes));
    } else if len == 127 {
        let mut bytes = [0u8; 8];
        reader.read_exact(&mut bytes)?;
        len = u64::from_be_bytes(bytes);
    }
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "WebSocket frame too large"));
    }
    let mask = if masked {
        let mut mask = [0u8; 4];
        reader.read_exact(&mut mask)?;
        Some(mask)
    } else {
        None
    };
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload)?;
    if let Some(mask) = mask {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
    }
    Ok(Frame { fin, opcode, payload })
}

/// Unpredictable enough for masks and handshake keys (std's per-instance
/// random hasher keys, mixed with the time).
fn random_u64() -> u64 {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos());
    hasher.finish()
}

fn mask() -> [u8; 4] {
    let bytes = random_u64().to_le_bytes();
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_at_every_length_encoding() {
        for len in [0usize, 5, 125, 126, 65_535, 65_536, 200_000] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let encoded = encode_frame(TEXT, &payload, [1, 2, 3, 4]);
            // A client frame is masked: the payload never appears as is.
            if len > 8 {
                assert!(!encoded.windows(8).any(|window| window == &payload[..8]), "len {len}");
            }
            let frame = read_frame(&mut encoded.as_slice()).unwrap();
            assert_eq!(frame, Frame { fin: true, opcode: TEXT, payload }, "len {len}");
        }
    }

    #[test]
    fn unmasked_server_frames_and_fragments_decode() {
        // "Hel" (not final) + continuation "lo" (final), as a server sends.
        let bytes = [&[0x01, 3][..], b"Hel", &[0x80, 2], b"lo"].concat();
        let mut first = bytes.as_slice();
        let frame = read_frame(&mut first).unwrap();
        assert_eq!((frame.fin, frame.opcode, frame.payload.as_slice()), (false, TEXT, &b"Hel"[..]));
        let frame = read_frame(&mut first).unwrap();
        assert_eq!((frame.fin, frame.opcode, frame.payload.as_slice()), (true, CONTINUATION, &b"lo"[..]));
        assert!(read_frame(&mut [0x81u8, 127, 0xFF, 0, 0, 0, 0, 0, 0, 0].as_slice()).is_err(), "oversized frame");
    }

    /// A browser still starting takes the connection but answers the
    /// handshake late: past the timeout that is a timeout, which the start
    /// says in words.
    #[test]
    fn an_unanswered_handshake_times_out() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let error = connect(port, "/devtools/browser/x", Duration::from_millis(200)).err().expect("no answer");
        assert!(matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut), "{error:?}");
    }
}
