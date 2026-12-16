//! `read_native_bytes`: the file's bytes at a virtual address, with the file
//! offset they come from. A read may stop short at the end of the file
//! backing (`allow_short`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::common::{hex, parse_address};

/// `read_native_bytes` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadNativeBytes {
    pub binary_id: String,
    pub address: u64,
    pub length: usize,
}

impl ReadNativeBytes {
    pub const MAX_LENGTH: usize = 4096;

    fn length(&self) -> usize {
        self.length.clamp(1, Self::MAX_LENGTH)
    }

    pub fn arguments(&self) -> Value {
        json!({
            "binary_id": self.binary_id,
            "address": hex(self.address),
            "length": self.length(),
            "allow_short": true,
        })
    }

    /// The bytes of a reply to [`Self::arguments`]; a reply for another
    /// binary or address, or with more bytes than asked, is refused.
    pub fn parse(&self, reply: &Value) -> Result<HexBytes, String> {
        if reply["binary_id"].as_str() != Some(self.binary_id.as_str()) || parse_address(&reply["address"]) != Some(self.address) {
            return Err("read_native_bytes returned a different binary or address".to_owned());
        }
        let requested_length = self.length();
        let data = reply["data_base64"].as_str().ok_or("missing or invalid data_base64")?;
        if data.is_empty() || data.len() > 4 * requested_length.div_ceil(3) {
            return Err("read_native_bytes returned an invalid byte count".to_owned());
        }
        let bytes = STANDARD.decode(data).map_err(|error| format!("read_native_bytes returned invalid base64 ({error})"))?;
        if bytes.is_empty() || bytes.len() > requested_length {
            return Err("read_native_bytes returned an invalid byte count".to_owned());
        }
        Ok(HexBytes {
            address: self.address,
            file_offset: reply["file_offset"].as_u64().ok_or("missing or invalid file_offset")?,
            source_index: reply["source_index"].as_u64().and_then(|index| u32::try_from(index).ok()).unwrap_or(0),
            requested_length,
            bytes,
        })
    }
}

/// Observed bytes and where they are, from one read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexBytes {
    pub address: u64,
    pub file_offset: u64,
    /// Which file of the image (0: the binary itself).
    pub source_index: u32,
    pub requested_length: usize,
    pub bytes: Vec<u8>,
}

impl HexBytes {
    /// The read stopped at the end of the file backing.
    pub fn is_short(&self) -> bool {
        self.bytes.len() < self.requested_length
    }

    /// The address after the last byte.
    pub fn end(&self) -> u64 {
        self.address.saturating_add(self.bytes.len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "867816f8a714a87f5f573ebbe3a526931fbe787cc03b4ec7ac8a970c9d8c0264";

    fn request(length: usize) -> ReadNativeBytes {
        ReadNativeBytes { binary_id: ID.to_owned(), address: 0x1_4000_1000, length }
    }

    #[test]
    fn a_read_decodes_its_bytes_and_file_offset() {
        let request = request(16);
        assert_eq!(request.arguments(), json!({"binary_id": ID, "address": "0x140001000", "length": 16, "allow_short": true}));
        let reply = json!({"address": "0x140001000", "binary_id": ID, "data_base64": "zMzMzMzMzMzMzMzMzMzMzA==", "file_offset": 4096, "source_index": 0});
        let read = request.parse(&reply).unwrap();
        assert_eq!(read.bytes, [0xcc; 16]);
        assert_eq!((read.file_offset, read.end(), read.is_short()), (4096, 0x1_4000_1010, false));
        let short = json!({"address": "0x140001000", "binary_id": ID, "data_base64": "zMw=", "file_offset": 4096});
        assert!(request.parse(&short).unwrap().is_short());
    }

    #[test]
    fn a_reply_for_something_else_or_too_long_is_refused() {
        let other = json!({"address": "0x140001010", "binary_id": ID, "data_base64": "zA==", "file_offset": 4096});
        assert!(request(16).parse(&other).is_err());
        let long = json!({"address": "0x140001000", "binary_id": ID, "data_base64": "zMzMzA==", "file_offset": 4096});
        assert!(request(2).parse(&long).is_err());
        let invalid = json!({"address": "0x140001000", "binary_id": ID, "data_base64": "!!!!", "file_offset": 4096});
        assert!(request(16).parse(&invalid).is_err());
        let no_offset = json!({"address": "0x140001000", "binary_id": ID, "data_base64": "zA=="});
        assert!(request(16).parse(&no_offset).is_err());
        assert_eq!(request(100_000).arguments()["length"], 4096);
    }
}
