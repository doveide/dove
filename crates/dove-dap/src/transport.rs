//! DAP's base protocol: a `Content-Length` header block, a blank line, then
//! that many bytes of JSON. The same framing as LSP's, over an adapter's
//! stdio or a TCP socket.

use std::io::{self, BufRead, Read, Write};

/// A message larger than this is a broken stream, not a real message.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
/// A header line longer than this is a broken stream: real ones are about
/// 30 bytes (`Content-Length: 123`).
const MAX_HEADER_LINE: u64 = 8 * 1024;

/// Maximum headers in a single DAP frame header block.
const MAX_HEADERS: usize = 64;
/// Maximum consecutive blank lines tolerated between DAP messages.
const MAX_BLANK_LINES: usize = 64;

/// Read one message body. `None` at a clean end of stream (before any
/// header of a next message).
pub fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut length: Option<usize> = None;
    let mut headers: usize = 0;
    let mut blank_lines: usize = 0;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.by_ref().take(MAX_HEADER_LINE).read_line(&mut line)?;
        if read == 0 {
            return if length.is_none() && headers == 0 {
                Ok(None)
            } else {
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "stream ended in a header"))
            };
        }
        if read as u64 == MAX_HEADER_LINE && !line.ends_with('\n') {
            return Err(invalid(format!("a header line over {MAX_HEADER_LINE} bytes")));
        }
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            if length.is_some() {
                break;
            }
            if headers > 0 {
                return Err(invalid("header block missing Content-Length".into()));
            }
            // Blank lines between messages.
            blank_lines += 1;
            if blank_lines > MAX_BLANK_LINES {
                return Err(invalid(format!("more than {MAX_BLANK_LINES} blank lines before a message")));
            }
            continue;
        }
        headers += 1;
        if headers > MAX_HEADERS {
            return Err(invalid(format!("more than {MAX_HEADERS} headers in one message")));
        }
        let Some((name, value)) = header.split_once(':') else {
            return Err(invalid(format!("bad header line {header:?}")));
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            let value: usize = value.trim().parse().map_err(|_| invalid(format!("bad Content-Length {value:?}")))?;
            if value > MAX_MESSAGE {
                return Err(invalid(format!("message of {value} bytes")));
            }
            length = Some(value);
        }
        // Other headers (Content-Type) are ignored.
    }
    // Grow with the bytes that arrive, not the length the peer declares.
    let length = length.unwrap_or_default();
    let mut body = Vec::new();
    reader.take(length as u64).read_to_end(&mut body)?;
    if body.len() < length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(body))
}

/// Write one message body with its header, in one write so concurrent
/// writers holding the same lock never interleave.
pub fn write_message(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut frame = Vec::with_capacity(header.len() + body.len());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(body);
    writer.write_all(&frame)?;
    writer.flush()
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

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
    fn declared_length_is_not_reserved_before_the_body_arrives() {
        let mut data = format!("Content-Length: {MAX_MESSAGE}\r\n\r\n").into_bytes();
        data.extend_from_slice(b"{}");
        let mut reader = std::io::BufReader::with_capacity(64, Recorder { data, pos: 0, largest: 0 });
        let err = read_message(&mut reader).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(reader.get_ref().largest < 1 << 20, "asked for {} bytes", reader.get_ref().largest);
    }

    #[test]
    fn round_trip() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, br#"{"seq":1}"#).unwrap();
        write_message(&mut bytes, "{\"é\":2}".as_bytes()).unwrap();
        assert!(bytes.starts_with(b"Content-Length: 9\r\n\r\n{\"seq\":1}"));
        let mut reader = Cursor::new(bytes);
        assert_eq!(read_message(&mut reader).unwrap().unwrap(), br#"{"seq":1}"#);
        // The length counts bytes, not characters.
        assert_eq!(read_message(&mut reader).unwrap().unwrap(), "{\"é\":2}".as_bytes());
        assert!(read_message(&mut reader).unwrap().is_none());
    }

    #[test]
    fn other_headers_case_and_blank_lines() {
        let raw = b"\r\ncontent-length: 2\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n{}";
        let mut reader = Cursor::new(&raw[..]);
        assert_eq!(read_message(&mut reader).unwrap().unwrap(), b"{}");
        assert!(read_message(&mut reader).unwrap().is_none());
    }

    #[test]
    fn messages_split_across_reads() {
        // A reader that returns one byte at a time, as a pipe may.
        struct Trickle(Vec<u8>, usize);
        impl io::Read for Trickle {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.1 >= self.0.len() || buf.is_empty() {
                    return Ok(0);
                }
                buf[0] = self.0[self.1];
                self.1 += 1;
                Ok(1)
            }
        }
        let mut bytes = Vec::new();
        write_message(&mut bytes, br#"{"type":"event","event":"initialized","seq":3}"#).unwrap();
        write_message(&mut bytes, br#"{"type":"response","request_seq":1,"seq":4}"#).unwrap();
        let mut reader = io::BufReader::with_capacity(4, Trickle(bytes, 0));
        assert_eq!(read_message(&mut reader).unwrap().unwrap(), br#"{"type":"event","event":"initialized","seq":3}"#);
        assert_eq!(read_message(&mut reader).unwrap().unwrap(), br#"{"type":"response","request_seq":1,"seq":4}"#);
        assert!(read_message(&mut reader).unwrap().is_none());
    }

    #[test]
    fn broken_streams() {
        let mut reader = Cursor::new(&b"Content-Length: x\r\n\r\n"[..]);
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut reader = Cursor::new(&b"Content-Length: 10\r\n\r\n{}"[..]);
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let mut reader = Cursor::new(&b"garbage\r\n"[..]);
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut reader = Cursor::new(&b"Content-Length: 2\r\n"[..]);
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let mut reader = Cursor::new(&b"Content-Length: 999999999999\r\n\r\n"[..]);
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_header_line_without_an_end_is_refused_at_the_cap() {
        let stream = vec![b'a'; MAX_HEADER_LINE as usize * 4];
        let mut reader = Cursor::new(&stream[..]);
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(reader.position(), MAX_HEADER_LINE, "read past the cap");
    }

    #[test]
    fn excessive_headers_and_blank_lines_are_refused() {
        let mut many_headers = String::new();
        for i in 0..=MAX_HEADERS {
            many_headers.push_str(&format!("X-Pad-{i}: v\r\n"));
        }
        many_headers.push_str("Content-Length: 2\r\n\r\n{}");
        let mut reader = Cursor::new(many_headers.into_bytes());
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::InvalidData);

        let blanks = "\r\n".repeat(MAX_BLANK_LINES + 1);
        let mut reader = Cursor::new(blanks.into_bytes());
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::InvalidData);

        let mut reader = Cursor::new(&b"Content-Type: application/vscode-jsonrpc\r\n\r\n"[..]);
        assert_eq!(read_message(&mut reader).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
