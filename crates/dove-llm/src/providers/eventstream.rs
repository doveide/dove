//! `application/vnd.amazon.eventstream` framing (Bedrock's streaming
//! responses): `total_len u32 | headers_len u32 | prelude_crc u32 |
//! headers | payload | message_crc u32`, big-endian, CRC-32 (IEEE). Header
//! values are decoded to strings.

use std::{collections::HashMap, io::Read};

use base64::{Engine as _, engine::general_purpose::STANDARD};

const PRELUDE_LEN: usize = 8;
const HEADER_BLOCK_OFFSET: usize = 12;
const MIN_MESSAGE_LEN: usize = 16;
/// aws-c-event-stream's whole-message cap.
pub const MAX_MESSAGE_LEN: usize = 24 * 1024 * 1024;
pub const MAX_HEADERS_LEN: usize = 128 * 1024;

/// One decoded message.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub headers: HashMap<String, String>,
    pub payload: Vec<u8>,
}

impl Message {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

/// CRC-32 (IEEE 802.3, zlib's), as `@aws-crypto/crc32`.
pub fn crc32(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
        let mut table = [0u32; 256];
        for (n, slot) in table.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *slot = c;
        }
        table
    });
    !bytes.iter().fold(!0u32, |crc, byte| TABLE[((crc ^ u32::from(*byte)) & 0xFF) as usize] ^ (crc >> 8))
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Decode one complete frame.
pub fn decode(frame: &[u8]) -> Result<Message, String> {
    if frame.len() < MIN_MESSAGE_LEN {
        return Err("event stream frame too short".into());
    }
    let total = declared_length(&frame[..HEADER_BLOCK_OFFSET])?;
    if total != frame.len() {
        return Err(format!("event stream framed length {total} != buffer {}", frame.len()));
    }
    let message_crc = be32(&frame[total - 4..]);
    if crc32(&frame[..total - 4]) != message_crc {
        return Err("event stream message CRC mismatch".into());
    }
    let headers_len = be32(&frame[4..8]) as usize;
    let headers = parse_headers(&frame[HEADER_BLOCK_OFFSET..HEADER_BLOCK_OFFSET + headers_len])?;
    Ok(Message { headers, payload: frame[HEADER_BLOCK_OFFSET + headers_len..total - 4].to_vec() })
}

/// Check the prelude CRC and the lengths; the frame's total length.
fn declared_length(prelude: &[u8]) -> Result<usize, String> {
    if crc32(&prelude[..PRELUDE_LEN]) != be32(&prelude[PRELUDE_LEN..PRELUDE_LEN + 4]) {
        return Err("event stream prelude CRC mismatch".into());
    }
    let total = be32(&prelude[0..4]) as usize;
    let headers_len = be32(&prelude[4..8]) as usize;
    if total < MIN_MESSAGE_LEN {
        return Err(format!("event stream total length {total} below minimum"));
    }
    if total > MAX_MESSAGE_LEN {
        return Err(format!("event stream total length {total} exceeds maximum {MAX_MESSAGE_LEN}"));
    }
    if headers_len > MAX_HEADERS_LEN || headers_len > total - MIN_MESSAGE_LEN {
        return Err(format!("event stream headers length {headers_len} exceeds the message"));
    }
    Ok(total)
}

fn parse_headers(block: &[u8]) -> Result<HashMap<String, String>, String> {
    let mut out = HashMap::new();
    let mut p = 0;
    let take = |p: &mut usize, n: usize, field: &str| -> Result<&[u8], String> {
        let bytes = block.get(*p..*p + n).ok_or_else(|| format!("event stream header {field} overruns the header block"))?;
        *p += n;
        Ok(bytes)
    };
    while p < block.len() {
        let name_len = take(&mut p, 1, "name")?[0] as usize;
        let name = String::from_utf8_lossy(take(&mut p, name_len, "name")?).into_owned();
        let kind = take(&mut p, 1, "type")?[0];
        let value = match kind {
            0 => "true".to_owned(),
            1 => "false".to_owned(),
            2 => (take(&mut p, 1, "byte")?[0] as i8).to_string(),
            3 => {
                let b = take(&mut p, 2, "short")?;
                i16::from_be_bytes([b[0], b[1]]).to_string()
            }
            4 => i32::from_be_bytes(take(&mut p, 4, "integer")?.try_into().unwrap_or_default()).to_string(),
            5 => i64::from_be_bytes(take(&mut p, 8, "long")?.try_into().unwrap_or_default()).to_string(),
            6 | 7 => {
                let b = take(&mut p, 2, "length")?;
                let len = u16::from_be_bytes([b[0], b[1]]) as usize;
                let bytes = take(&mut p, len, "value")?;
                if kind == 6 { STANDARD.encode(bytes) } else { String::from_utf8_lossy(bytes).into_owned() }
            }
            8 => {
                let ms = i64::from_be_bytes(take(&mut p, 8, "timestamp")?.try_into().unwrap_or_default());
                let (y, mo, d, h, mi, s) = crate::auth::hooks::time::utc_parts(ms);
                format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{:03}Z", ms.rem_euclid(1000))
            }
            9 => {
                let u = take(&mut p, 16, "uuid")?;
                let hex: String = u.iter().map(|byte| format!("{byte:02x}")).collect();
                format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
            }
            other => return Err(format!("event stream header type {other} is unknown")),
        };
        out.insert(name, value);
    }
    Ok(out)
}

/// Messages read from a byte stream, frames split across reads anywhere.
pub struct Reader<R> {
    inner: R,
    done: bool,
}

impl<R: Read> Reader<R> {
    pub fn new(inner: R) -> Self {
        Self { inner, done: false }
    }

    fn fill(&mut self, buffer: &mut [u8]) -> Result<bool, String> {
        let mut filled = 0;
        while filled < buffer.len() {
            match self.inner.read(&mut buffer[filled..]) {
                Ok(0) if filled == 0 => return Ok(false),
                Ok(0) => return Err("event stream ended inside a frame".into()),
                Ok(n) => filled += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("network error: {error}")),
            }
        }
        Ok(true)
    }
}

impl<R: Read> Iterator for Reader<R> {
    type Item = Result<Message, String>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let mut prelude = [0u8; HEADER_BLOCK_OFFSET];
        let result = (|| {
            if !self.fill(&mut prelude)? {
                return Ok(None);
            }
            let total = declared_length(&prelude)?;
            let mut frame = vec![0u8; total];
            frame[..HEADER_BLOCK_OFFSET].copy_from_slice(&prelude);
            if !self.fill(&mut frame[HEADER_BLOCK_OFFSET..])? {
                return Err("event stream ended inside a frame".to_owned());
            }
            decode(&frame).map(Some)
        })();
        match result {
            Ok(Some(message)) => Some(Ok(message)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(error) => {
                self.done = true;
                Some(Err(error))
            }
        }
    }
}

/// Encode a frame with string headers (tests and fixtures).
#[cfg(test)]
pub fn encode(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut block = Vec::new();
    for (name, value) in headers {
        block.push(name.len() as u8);
        block.extend_from_slice(name.as_bytes());
        block.push(7);
        block.extend_from_slice(&(value.len() as u16).to_be_bytes());
        block.extend_from_slice(value.as_bytes());
    }
    let total = HEADER_BLOCK_OFFSET + block.len() + payload.len() + 4;
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&(total as u32).to_be_bytes());
    frame.extend_from_slice(&(block.len() as u32).to_be_bytes());
    let prelude_crc = crc32(&frame);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(&block);
    frame.extend_from_slice(payload);
    let crc = crc32(&frame);
    frame.extend_from_slice(&crc.to_be_bytes());
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads one byte at a time: frames cross every boundary.
    struct Trickle(Vec<u8>, usize);

    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.1 >= self.0.len() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0[self.1];
            self.1 += 1;
            Ok(1)
        }
    }

    #[test]
    fn crc_and_round_trip_across_split_reads() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let mut bytes = encode(&[(":event-type", "messageStart"), (":message-type", "event")], br#"{"role":"assistant"}"#);
        bytes.extend(encode(&[(":message-type", "event")], b"{}"));
        let messages: Vec<Message> = Reader::new(Trickle(bytes, 0)).collect::<Result<_, _>>().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].header(":event-type"), Some("messageStart"));
        assert_eq!(messages[0].payload, br#"{"role":"assistant"}"#);
    }

    #[test]
    fn corrupt_and_truncated_frames_fail() {
        let mut frame = encode(&[(":message-type", "event")], b"{}");
        let last = frame.len() - 5;
        frame[last] ^= 0xFF;
        assert_eq!(decode(&frame).unwrap_err(), "event stream message CRC mismatch");
        let mut bad_prelude = encode(&[], b"x");
        bad_prelude[9] ^= 1;
        assert!(decode(&bad_prelude).unwrap_err().contains("prelude CRC"));
        let whole = encode(&[(":message-type", "event")], b"{\"a\":1}");
        let mut reader = Reader::new(&whole[..whole.len() - 3]);
        assert!(reader.next().unwrap().unwrap_err().contains("ended inside a frame"));
        assert!(reader.next().is_none());
    }

    #[test]
    fn typed_headers_decode() {
        let mut block = vec![1, b'b', 0, 1, b'i', 4, 0, 0, 1, 0, 1, b't', 8];
        block.extend_from_slice(&1_794_564_000_500i64.to_be_bytes());
        let total = HEADER_BLOCK_OFFSET + block.len() + 4;
        let mut frame = Vec::new();
        frame.extend_from_slice(&(total as u32).to_be_bytes());
        frame.extend_from_slice(&(block.len() as u32).to_be_bytes());
        let prelude = crc32(&frame);
        frame.extend_from_slice(&prelude.to_be_bytes());
        frame.extend_from_slice(&block);
        let crc = crc32(&frame);
        frame.extend_from_slice(&crc.to_be_bytes());
        let message = decode(&frame).unwrap();
        assert_eq!(message.header("b"), Some("true"));
        assert_eq!(message.header("i"), Some("256"));
        assert_eq!(message.header("t"), Some("2026-11-13T10:00:00.500Z"));
    }
}
