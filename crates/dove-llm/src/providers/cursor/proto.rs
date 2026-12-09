//! A minimal protobuf wire codec for Cursor's agent protocol, plus the
//! `google.protobuf.Value` JSON mapping Cursor uses for MCP arguments and
//! tool schemas.
//!
//! dove reads and writes only the fields it uses, by number, and skips
//! everything else.

use anyhow::{Context as _, bail};

use crate::types::Json;

/// A message being written. Scalars at their proto3 default are omitted
/// (as protobuf-es does for non-`optional` fields); the `*_always` forms
/// write `optional` fields that must be present.
#[derive(Default)]
pub(crate) struct Enc(Vec<u8>);

impl Enc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }

    fn key(&mut self, field: u32, wire: u8) {
        put_varint(&mut self.0, (u64::from(field) << 3) | u64::from(wire));
    }

    pub fn uint(&mut self, field: u32, value: u64) -> &mut Self {
        if value != 0 {
            self.uint_always(field, value);
        }
        self
    }

    pub fn uint_always(&mut self, field: u32, value: u64) -> &mut Self {
        self.key(field, 0);
        put_varint(&mut self.0, value);
        self
    }

    /// `int32`/`int64`: negative values are ten-byte two's complement.
    pub fn int(&mut self, field: u32, value: i64) -> &mut Self {
        self.uint(field, value as u64)
    }

    pub fn bool(&mut self, field: u32, value: bool) -> &mut Self {
        if value {
            self.uint_always(field, 1);
        }
        self
    }

    pub fn bool_always(&mut self, field: u32, value: bool) -> &mut Self {
        self.uint_always(field, u64::from(value))
    }

    pub fn double(&mut self, field: u32, value: f64) -> &mut Self {
        self.key(field, 1);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn bytes(&mut self, field: u32, value: &[u8]) -> &mut Self {
        if !value.is_empty() {
            self.bytes_always(field, value);
        }
        self
    }

    pub fn bytes_always(&mut self, field: u32, value: &[u8]) -> &mut Self {
        self.key(field, 2);
        put_varint(&mut self.0, value.len() as u64);
        self.0.extend_from_slice(value);
        self
    }

    pub fn string(&mut self, field: u32, value: &str) -> &mut Self {
        self.bytes(field, value.as_bytes())
    }

    pub fn string_always(&mut self, field: u32, value: &str) -> &mut Self {
        self.bytes_always(field, value.as_bytes())
    }

    /// A nested message, written even when empty (a set oneof case or a
    /// present singular message).
    pub fn message(&mut self, field: u32, build: impl FnOnce(&mut Enc)) -> &mut Self {
        let mut inner = Enc::new();
        build(&mut inner);
        self.bytes_always(field, &inner.0)
    }

    /// One `map<string, bytes>` entry.
    pub fn map_entry(&mut self, field: u32, key: &str, value: &[u8]) -> &mut Self {
        self.message(field, |entry| {
            entry.string(1, key).bytes(2, value);
        })
    }

    /// Copy an already-encoded field verbatim.
    pub fn raw_field(&mut self, field: u32, value: &Value<'_>) -> &mut Self {
        match *value {
            Value::Varint(number) => {
                self.uint_always(field, number);
            }
            Value::Fixed64(number) => {
                self.key(field, 1);
                self.0.extend_from_slice(&number.to_le_bytes());
            }
            Value::Bytes(bytes) => {
                self.bytes_always(field, bytes);
            }
            Value::Fixed32(number) => {
                self.key(field, 5);
                self.0.extend_from_slice(&number.to_le_bytes());
            }
        }
        self
    }
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// One decoded field value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

/// A decoded message: its fields in wire order.
#[derive(Clone, Debug, Default)]
pub(crate) struct Msg<'a> {
    pub fields: Vec<(u32, Value<'a>)>,
}

impl<'a> Msg<'a> {
    pub fn decode(bytes: &'a [u8]) -> anyhow::Result<Self> {
        let mut fields = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let key = varint(bytes, &mut at)?;
            let field = u32::try_from(key >> 3).context("protobuf field number out of range")?;
            if field == 0 {
                bail!("protobuf field number 0");
            }
            let value = match key & 7 {
                0 => Value::Varint(varint(bytes, &mut at)?),
                1 => Value::Fixed64(u64::from_le_bytes(take(bytes, &mut at, 8)?.try_into().unwrap_or_default())),
                2 => {
                    let len = usize::try_from(varint(bytes, &mut at)?).context("protobuf length out of range")?;
                    Value::Bytes(take(bytes, &mut at, len)?)
                }
                5 => Value::Fixed32(u32::from_le_bytes(take(bytes, &mut at, 4)?.try_into().unwrap_or_default())),
                wire => bail!("unsupported protobuf wire type {wire}"),
            };
            fields.push((field, value));
        }
        Ok(Self { fields })
    }

    /// The last value of `field` (proto3 "last one wins").
    pub fn get(&self, field: u32) -> Option<Value<'a>> {
        self.fields.iter().rev().find(|(number, _)| *number == field).map(|(_, value)| *value)
    }

    pub fn has(&self, field: u32) -> bool {
        self.fields.iter().any(|(number, _)| *number == field)
    }

    pub fn bytes(&self, field: u32) -> Option<&'a [u8]> {
        match self.get(field)? {
            Value::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub fn string(&self, field: u32) -> String {
        self.bytes(field).map(|bytes| String::from_utf8_lossy(bytes).into_owned()).unwrap_or_default()
    }

    pub fn uint(&self, field: u32) -> u64 {
        match self.get(field) {
            Some(Value::Varint(number) | Value::Fixed64(number)) => number,
            Some(Value::Fixed32(number)) => u64::from(number),
            _ => 0,
        }
    }

    pub fn bool(&self, field: u32) -> bool {
        self.uint(field) != 0
    }

    /// A nested message; an absent field decodes as the empty message.
    pub fn msg(&self, field: u32) -> Option<Msg<'a>> {
        Msg::decode(self.bytes(field)?).ok()
    }

    /// Every value of a repeated length-delimited field.
    pub fn all_bytes(&self, field: u32) -> Vec<&'a [u8]> {
        self.fields
            .iter()
            .filter_map(|(number, value)| match value {
                Value::Bytes(bytes) if *number == field => Some(*bytes),
                _ => None,
            })
            .collect()
    }

    pub fn all_msgs(&self, field: u32) -> Vec<Msg<'a>> {
        self.all_bytes(field).into_iter().filter_map(|bytes| Msg::decode(bytes).ok()).collect()
    }

    /// The set case of a oneof made of message fields: the last field in
    /// `cases` present on the wire.
    pub fn oneof(&self, cases: &[u32]) -> Option<(u32, Msg<'a>)> {
        self.fields.iter().rev().find(|(number, _)| cases.contains(number)).and_then(|(number, value)| match value {
            Value::Bytes(bytes) => Msg::decode(bytes).ok().map(|msg| (*number, msg)),
            _ => None,
        })
    }

    /// The first length-delimited field whose number is not in `known`
    /// (a oneof member this build does not model).
    pub fn first_unknown(&self, known: &[u32], min: u32) -> Option<u32> {
        self.fields
            .iter()
            .find_map(|(number, value)| (matches!(value, Value::Bytes(_)) && *number >= min && !known.contains(number)).then_some(*number))
    }

    /// `map<string, bytes>` entries, in wire order (a later key replaces an
    /// earlier one).
    pub fn bytes_map(&self, field: u32) -> Vec<(String, &'a [u8])> {
        let mut out: Vec<(String, &'a [u8])> = Vec::new();
        for entry in self.all_msgs(field) {
            let key = entry.string(1);
            let value = entry.bytes(2).unwrap_or_default();
            match out.iter_mut().find(|(existing, _)| *existing == key) {
                Some(slot) => slot.1 = value,
                None => out.push((key, value)),
            }
        }
        out
    }
}

fn varint(bytes: &[u8], at: &mut usize) -> anyhow::Result<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at).context("truncated protobuf varint")?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    bail!("protobuf varint too long")
}

fn take<'a>(bytes: &'a [u8], at: &mut usize, len: usize) -> anyhow::Result<&'a [u8]> {
    let end = at.checked_add(len).filter(|end| *end <= bytes.len()).context("truncated protobuf field")?;
    let slice = &bytes[*at..end];
    *at = end;
    Ok(slice)
}

// ----- google.protobuf.Value ------------------------------------------------

/// `value` as `google.protobuf.Value` bytes (null 1, number 2, string 3,
/// bool 4, struct 5, list 6).
pub(crate) fn encode_json_value(value: &Json) -> Vec<u8> {
    let mut enc = Enc::new();
    write_json_value(&mut enc, value);
    enc.finish()
}

fn write_json_value(enc: &mut Enc, value: &Json) {
    match value {
        Json::Null => {
            enc.uint_always(1, 0);
        }
        Json::Number(number) => {
            enc.double(2, number.as_f64().filter(|value| value.is_finite()).unwrap_or(0.0));
        }
        Json::String(text) => {
            enc.string_always(3, text);
        }
        Json::Bool(flag) => {
            enc.bool_always(4, *flag);
        }
        Json::Object(map) => {
            enc.message(5, |structure| {
                for (key, item) in map {
                    structure.message(1, |entry| {
                        entry.string(1, key).message(2, |inner| write_json_value(inner, item));
                    });
                }
            });
        }
        Json::Array(items) => {
            enc.message(6, |list| {
                for item in items {
                    list.message(1, |inner| write_json_value(inner, item));
                }
            });
        }
    }
}

/// `google.protobuf.Value` bytes as JSON.
pub(crate) fn decode_json_value(bytes: &[u8]) -> anyhow::Result<Json> {
    let msg = Msg::decode(bytes)?;
    let Some(&(field, value)) = msg.fields.iter().rev().find(|(number, _)| (1..=6).contains(number)) else {
        bail!("google.protobuf.Value has no kind");
    };
    Ok(match (field, value) {
        (1, _) => Json::Null,
        (2, Value::Fixed64(bits)) => {
            let number = f64::from_bits(bits);
            if number.is_finite() && number.fract() == 0.0 && number.abs() < 9.0e15 {
                Json::from(number as i64)
            } else {
                serde_json::Number::from_f64(number).map_or(Json::Null, Json::Number)
            }
        }
        (3, Value::Bytes(text)) => Json::String(String::from_utf8_lossy(text).into_owned()),
        (4, Value::Varint(flag)) => Json::Bool(flag != 0),
        (5, Value::Bytes(structure)) => {
            let mut map = serde_json::Map::new();
            for entry in Msg::decode(structure)?.all_msgs(1) {
                let item = match entry.bytes(2) {
                    Some(bytes) => decode_json_value(bytes)?,
                    None => Json::Null,
                };
                map.insert(entry.string(1), item);
            }
            Json::Object(map)
        }
        (6, Value::Bytes(list)) => {
            Json::Array(Msg::decode(list)?.all_bytes(1).into_iter().map(decode_json_value).collect::<anyhow::Result<_>>()?)
        }
        _ => bail!("malformed google.protobuf.Value"),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn varints_and_nested_messages_round_trip() {
        let mut enc = Enc::new();
        enc.uint(1, 300).string(2, "héllo").message(3, |inner| {
            inner.bool(1, true).int(2, -1);
        });
        enc.uint(4, 0).string(5, "");
        let bytes = enc.finish();
        let msg = Msg::decode(&bytes).unwrap();
        assert_eq!(msg.uint(1), 300);
        assert_eq!(msg.string(2), "héllo");
        assert!(!msg.has(4) && !msg.has(5), "defaults are omitted");
        let inner = msg.msg(3).unwrap();
        assert!(inner.bool(1));
        assert_eq!(inner.uint(2) as i64, -1);
    }

    #[test]
    fn json_values_round_trip_through_protobuf_value() {
        let value = json!({"path": "src/main.rs", "limit": 20, "ratio": 0.5, "flags": [true, null, "x"], "nested": {}});
        let decoded = decode_json_value(&encode_json_value(&value)).unwrap();
        assert_eq!(decoded, value);
    }

    #[test]
    fn known_bytes_decode() {
        // protobuf-es encodes `{ text: "hi" }` for `TextDeltaUpdate` as 0a 02 68 69.
        let msg = Msg::decode(&[0x0a, 0x02, b'h', b'i']).unwrap();
        assert_eq!(msg.string(1), "hi");
        assert!(Msg::decode(&[0x0a, 0x05, b'h']).is_err(), "truncated field");
    }
}
