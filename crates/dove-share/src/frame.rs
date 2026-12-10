//! What doves say to each other: JSON frames, each behind its length as a
//! big-endian u32.

use std::sync::Arc;

use anyhow::{Result, bail};
use iroh::endpoint::{ReadExactError, RecvStream};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{PROTOCOL, PeerId, PeerInfo};

/// The largest frame on the control stream.
pub(crate) const CONTROL_CAP: usize = 1 << 20;
/// The largest bulk frame (one per stream).
pub(crate) const BULK_CAP: usize = 32 << 20;

/// An encoded frame, length included; cheap to share between recipients.
pub(crate) type Bytes = Arc<[u8]>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum Frame {
    Hello {
        protocol: u32,
        info: PeerInfo,
    },
    Welcome {
        host: PeerInfo,
        peers: Vec<PeerInfo>,
    },
    Denied {
        reason: String,
    },
    /// `from` is stamped by the host; what a guest puts there is ignored.
    Payload {
        #[serde(default)]
        from: Option<PeerId>,
        #[serde(default)]
        to: Option<PeerId>,
        payload: Value,
    },
    PeerJoined {
        info: PeerInfo,
    },
    PeerLeft {
        peer: PeerId,
        reason: String,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    Bye {
        reason: String,
    },
}

/// [`Frame::Payload`] by reference, so a payload is encoded without a copy.
#[derive(Serialize)]
#[serde(tag = "t", rename = "payload")]
struct PayloadRef<'a> {
    from: Option<&'a PeerId>,
    to: Option<&'a PeerId>,
    payload: &'a Value,
}

pub(crate) fn encode(frame: &Frame) -> Option<Bytes> {
    encode_with(frame)
}

pub(crate) fn encode_payload(from: Option<&PeerId>, to: Option<&PeerId>, payload: &Value) -> Option<Bytes> {
    encode_with(&PayloadRef { from, to, payload })
}

fn encode_with(value: &impl Serialize) -> Option<Bytes> {
    let mut out = vec![0; 4];
    if let Err(err) = serde_json::to_writer(&mut out, value) {
        log::warn!("Live Share: couldn't encode a frame: {err}");
        return None;
    }
    let len = out.len() - 4;
    if len > BULK_CAP {
        log::warn!("Live Share: dropped a {len}-byte payload (the limit is {BULK_CAP})");
        return None;
    }
    out[..4].copy_from_slice(&(len as u32).to_be_bytes());
    Some(out.into())
}

/// Whether an encoded frame is too big for the control stream.
pub(crate) fn is_bulk(bytes: &[u8]) -> bool {
    bytes.len() - 4 > CONTROL_CAP
}

/// The next frame's JSON, or `None` when the stream finished cleanly.
pub(crate) async fn read_raw(recv: &mut RecvStream, cap: usize) -> Result<Option<Vec<u8>>> {
    let mut len = [0; 4];
    match recv.read_exact(&mut len).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > cap {
        bail!("a {len}-byte frame is over the {cap}-byte limit");
    }
    // Grow with the chunks that arrive, not the length the peer declares.
    let mut body = Vec::with_capacity(len.min(64 << 10));
    while body.len() < len {
        match recv.read_chunk(len - body.len()).await? {
            Some(chunk) => body.extend_from_slice(&chunk),
            None => bail!("the stream finished {} bytes into a {len}-byte frame", body.len()),
        }
    }
    Ok(Some(body))
}

pub(crate) async fn read(recv: &mut RecvStream, cap: usize) -> Result<Option<Frame>> {
    match read_raw(recv, cap).await? {
        Some(body) => Ok(Some(serde_json::from_slice(&body)?)),
        None => Ok(None),
    }
}

/// The joining dove's info from its first frame, or why it can't join.
pub(crate) fn hello(body: &[u8]) -> Result<PeerInfo, String> {
    let value: Value = serde_json::from_slice(body).map_err(|_| "That isn't a Live Share dove.".to_owned())?;
    if value.get("t").and_then(Value::as_str) != Some("hello") {
        return Err("That isn't a Live Share dove.".to_owned());
    }
    let protocol = value.get("protocol").and_then(Value::as_u64).unwrap_or(0);
    if protocol != u64::from(PROTOCOL) {
        return Err(format!("The host's dove speaks Live Share protocol {PROTOCOL} and yours speaks {protocol}. Update the older dove."));
    }
    match serde_json::from_value::<Frame>(value) {
        Ok(Frame::Hello { info, .. }) => Ok(info),
        _ => Err("That isn't a Live Share dove.".to_owned()),
    }
}

/// What the fuzz targets in `fuzz/` call.
#[cfg(fuzzing)]
pub mod fuzz {
    use super::*;

    /// A frame's body from a peer, read as the host reads the first one on
    /// a connection and as either side reads every later one. A frame that
    /// reads encodes to one that reads back the same, and a payload encodes
    /// the same whether it is forwarded or sent.
    pub fn frame(body: &[u8]) {
        let _ = hello(body);
        let Ok(frame) = serde_json::from_slice::<Frame>(body) else { return };
        let Some(bytes) = encode(&frame) else { return };
        let len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        assert_eq!(len, bytes.len() - 4, "the length prefix is the body's");
        let _ = is_bulk(&bytes);
        let again: Frame = serde_json::from_slice(&bytes[4..]).expect("an encoded frame reads back");
        let (before, after) = (serde_json::to_value(&frame).ok(), serde_json::to_value(&again).ok());
        // serde_json (without `float_roundtrip`) can read a float back one
        // bit off (#408); no payload dove sends has floats.
        if !before.as_ref().is_some_and(has_float) {
            assert_eq!(before, after, "a frame changed on the way through");
        }
        if let Frame::Payload { from, to, payload } = &frame {
            let sent = encode_payload(from.as_ref(), to.as_ref(), payload).expect("a payload that encoded once encodes");
            assert_eq!(*sent, *bytes, "a payload by reference encodes like the frame");
        }
    }

    fn has_float(value: &Value) -> bool {
        match value {
            Value::Number(number) => number.is_f64(),
            Value::Array(items) => items.iter().any(has_float),
            Value::Object(fields) => fields.values().any(has_float),
            _ => false,
        }
    }
}
