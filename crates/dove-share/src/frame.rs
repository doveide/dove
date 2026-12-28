//! What doves say to each other: JSON frames, each behind its length as a
//! big-endian u32.

use std::{ops::Range, sync::Arc};

use anyhow::{Result, bail};
use iroh::endpoint::{ReadExactError, RecvStream};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{PROTOCOL, PeerId, PeerInfo};

/// The largest pre-admission frame on the control stream.
pub(crate) const CONTROL_CAP: usize = 1 << 20;
/// The largest payload frame (ordered or bulk) on the wire.
pub(crate) const BULK_CAP: usize = 32 << 20;
/// Length in bytes of a hex-encoded iroh public key (32 bytes).
const PEER_ID_HEX_LEN: usize = 64;
/// Extra bytes the host adds when stamping a guest's frame: `"from":null` (4)
/// becomes `"from":"<64-hex>"` (66), an increase of 62 bytes.
pub(crate) const SENDER_STAMP_OVERHEAD: usize = (PEER_ID_HEX_LEN + 2) - "null".len();
/// The largest payload frame a guest may send with `from: None`, reserving
/// [`SENDER_STAMP_OVERHEAD`] bytes so the host can stamp `from: Some(&peer)`
/// and forward the frame within [`BULK_CAP`].
pub(crate) const GUEST_BULK_CAP: usize = BULK_CAP - SENDER_STAMP_OVERHEAD;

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

/// Encoded byte limit for a payload frame. Unstamped frames (`from: None`,
/// sent by guests) reserve [`SENDER_STAMP_OVERHEAD`] bytes so the host's
/// stamped forwarding frame always stays within [`BULK_CAP`].
pub(crate) fn payload_cap(from: Option<&PeerId>) -> usize {
    match from {
        Some(_) => BULK_CAP,
        None => GUEST_BULK_CAP,
    }
}

pub(crate) fn encode(frame: &Frame) -> Option<Bytes> {
    let cap = match frame {
        Frame::Payload { from, .. } => payload_cap(from.as_ref()),
        _ => BULK_CAP,
    };
    encode_with(frame, cap)
}

pub(crate) fn encode_payload(from: Option<&PeerId>, to: Option<&PeerId>, payload: &Value) -> Option<Bytes> {
    encode_with(&PayloadRef { from, to, payload }, payload_cap(from))
}

/// Encode a `Frame::Payload` directly from already-serialized JSON bytes for
/// `payload`, avoiding a `serde_json::Value` DOM round-trip on bulk paths.
pub(crate) fn encode_raw_payload(from: Option<&PeerId>, to: Option<&PeerId>, raw_payload: &[u8]) -> Option<Bytes> {
    let cap = payload_cap(from);
    let mut header = Vec::with_capacity(4 + 192);
    header.extend_from_slice(&[0; 4]);
    header.extend_from_slice(br#"{"t":"payload","from":"#);
    if let Err(err) = serde_json::to_writer(&mut header, &from) {
        log::warn!("Live Share: couldn't encode a frame: {err}");
        return None;
    }
    header.extend_from_slice(br#","to":"#);
    if let Err(err) = serde_json::to_writer(&mut header, &to) {
        log::warn!("Live Share: couldn't encode a frame: {err}");
        return None;
    }
    header.extend_from_slice(br#","payload":"#);
    let len = (header.len() - 4).saturating_add(raw_payload.len()).saturating_add(1);
    if len > cap {
        log::warn!("Live Share: dropped a {len}-byte payload (the limit is {cap})");
        return None;
    }
    let mut out = Vec::with_capacity(4 + len);
    out.extend_from_slice(&header);
    out.extend_from_slice(raw_payload);
    out.push(b'}');
    out[..4].copy_from_slice(&(len as u32).to_be_bytes());
    Some(out.into())
}

/// Scan a top-level JSON `Frame::Payload` object without building a
/// `serde_json::Value` DOM for its `"payload"` field. Returns `Ok(None)` for
/// valid non-payload frame tags, `Ok(Some((to, payload_range)))` for a payload
/// frame, or `Err` on malformed JSON.
pub(crate) fn split_payload_frame(body: &[u8]) -> Result<Option<(Option<PeerId>, Range<usize>)>> {
    let mut pos = skip_ws(body, 0);
    if body.get(pos) != Some(&b'{') {
        bail!("frame is not a JSON object");
    }
    pos = skip_ws(body, pos + 1);
    let mut is_payload = false;
    let mut saw_tag = false;
    let mut to: Option<PeerId> = None;
    let mut payload_range: Option<Range<usize>> = None;

    if body.get(pos) == Some(&b'}') {
        bail!("empty frame object");
    }
    loop {
        let key_range = scan_string(body, pos)?;
        let key: String = serde_json::from_slice(&body[key_range.clone()])?;
        pos = skip_ws(body, key_range.end);
        if body.get(pos) != Some(&b':') {
            bail!("expected ':' after object key");
        }
        pos = skip_ws(body, pos + 1);
        let val_range = scan_value(body, pos)?;
        match key.as_str() {
            "t" => {
                let tag: String = serde_json::from_slice(&body[val_range.clone()])?;
                saw_tag = true;
                is_payload = tag == "payload";
            }
            "to" => {
                to = serde_json::from_slice::<Option<PeerId>>(&body[val_range.clone()])?;
            }
            "payload" => {
                payload_range = Some(val_range.clone());
            }
            _ => {
                let _: serde::de::IgnoredAny = serde_json::from_slice(&body[val_range.clone()])?;
            }
        }
        pos = skip_ws(body, val_range.end);
        match body.get(pos) {
            Some(b',') => pos = skip_ws(body, pos + 1),
            Some(b'}') => {
                pos = skip_ws(body, pos + 1);
                break;
            }
            _ => bail!("expected ',' or '}}' in frame object"),
        }
    }
    if pos != body.len() {
        bail!("trailing bytes after frame JSON");
    }
    if !saw_tag {
        bail!("missing frame tag");
    }
    if !is_payload {
        return Ok(None);
    }
    let Some(range) = payload_range else {
        bail!("payload frame missing payload field");
    };
    Ok(Some((to, range)))
}

fn skip_ws(bytes: &[u8], mut pos: usize) -> usize {
    while matches!(bytes.get(pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        pos += 1;
    }
    pos
}

fn scan_string(bytes: &[u8], start: usize) -> Result<Range<usize>> {
    if bytes.get(start) != Some(&b'"') {
        bail!("expected JSON string");
    }
    let mut pos = start + 1;
    while pos < bytes.len() {
        match bytes[pos] {
            b'"' => return Ok(start..pos + 1),
            b'\\' => {
                pos += 2;
                if pos > bytes.len() {
                    bail!("unterminated JSON string escape");
                }
            }
            0..=0x1f => bail!("unescaped control byte in JSON string"),
            _ => pos += 1,
        }
    }
    bail!("unterminated JSON string")
}

fn scan_value(bytes: &[u8], start: usize) -> Result<Range<usize>> {
    match bytes.get(start) {
        Some(b'"') => scan_string(bytes, start),
        Some(b'{' | b'[') => {
            let mut pos = start;
            let mut depth = 0usize;
            while pos < bytes.len() {
                match bytes[pos] {
                    b'"' => {
                        let range = scan_string(bytes, pos)?;
                        pos = range.end;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.checked_sub(1).ok_or_else(|| anyhow::anyhow!("unbalanced closing bracket"))?;
                        pos += 1;
                        if depth == 0 {
                            return Ok(start..pos);
                        }
                        continue;
                    }
                    _ => {}
                }
                pos += 1;
            }
            bail!("unterminated JSON container")
        }
        Some(_) => {
            let mut pos = start;
            while pos < bytes.len() && !matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']') {
                pos += 1;
            }
            if pos == start {
                bail!("empty JSON value");
            }
            Ok(start..pos)
        }
        None => bail!("unexpected end of JSON"),
    }
}

fn encode_with(value: &impl Serialize, cap: usize) -> Option<Bytes> {
    let mut out = vec![0; 4];
    if let Err(err) = serde_json::to_writer(&mut out, value) {
        log::warn!("Live Share: couldn't encode a frame: {err}");
        return None;
    }
    let len = out.len() - 4;
    if len > cap {
        log::warn!("Live Share: dropped a {len}-byte payload (the limit is {cap})");
        return None;
    }
    out[..4].copy_from_slice(&(len as u32).to_be_bytes());
    Some(out.into())
}

/// The next frame's JSON, or `None` when the stream finished cleanly.
pub(crate) async fn read_raw(recv: &mut RecvStream, cap: usize) -> Result<Option<Vec<u8>>> {
    read_raw_with(recv, || cap).await
}

/// Like [`read_raw`], reading the current cap after the length prefix arrives
/// so admitting a peer raises its limit without racing the next frame.
pub(crate) async fn read_raw_with(recv: &mut RecvStream, cap: impl FnOnce() -> usize) -> Result<Option<Vec<u8>>> {
    let mut len = [0; 4];
    match recv.read_exact(&mut len).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let len = u32::from_be_bytes(len) as usize;
    let cap = cap();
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
    read_with(recv, || cap).await
}

pub(crate) async fn read_with(recv: &mut RecvStream, cap: impl FnOnce() -> usize) -> Result<Option<Frame>> {
    match read_raw_with(recv, cap).await? {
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
        let again: Frame = serde_json::from_slice(&bytes[4..]).expect("an encoded frame reads back");
        assert_eq!(serde_json::to_value(&frame).ok(), serde_json::to_value(&again).ok(), "a frame changed on the way through");
        if let Frame::Payload { from, to, payload } = &frame {
            let sent = encode_payload(from.as_ref(), to.as_ref(), payload).expect("a payload that encoded once encodes");
            assert_eq!(*sent, *bytes, "a payload by reference encodes like the frame");
            let (split_to, range) = split_payload_frame(&bytes[4..]).expect("encoded payload splits").expect("is payload");
            assert_eq!(split_to.as_ref(), to.as_ref());
            let raw_sent =
                encode_raw_payload(from.as_ref(), to.as_ref(), &bytes[4 + range.start..4 + range.end]).expect("raw payload encodes");
            assert_eq!(*raw_sent, *bytes, "raw payload encodes identically to Value payload");
            if from.is_none() {
                let stamped_from = PeerId::from("0".repeat(PEER_ID_HEX_LEN));
                let stamped = encode_payload(Some(&stamped_from), to.as_ref(), payload)
                    .expect("a guest payload that encodes fits when stamped by the host");
                assert_eq!(stamped.len() - bytes.len(), SENDER_STAMP_OVERHEAD);
                let raw_stamped = encode_raw_payload(Some(&stamped_from), to.as_ref(), &bytes[4 + range.start..4 + range.end])
                    .expect("a raw guest payload that encodes fits when stamped by the host");
                assert_eq!(*raw_stamped, *stamped, "raw stamped payload encodes identically to Value stamped payload");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A float in a payload reads exactly as sent, and the host forwards it
    /// unchanged (#408). The first is the fuzzer's input.
    #[test]
    fn floats_cross_unchanged() {
        for sent in ["-92233722368547758092", "-9.223372236854775e19", "0.30000000000000004", "2.2250738585072014e-308", "0.1"] {
            let expected: f64 = sent.parse().unwrap();
            let body = format!(r#"{{"t":"payload","payload":[{sent}]}}"#);
            let Frame::Payload { payload, .. } = serde_json::from_slice(body.as_bytes()).unwrap() else { panic!("not a payload") };
            assert_eq!(payload[0].as_f64(), Some(expected), "{sent} read as");
            let forwarded = encode_payload(None, None, &payload).unwrap();
            let Frame::Payload { payload, .. } = serde_json::from_slice(&forwarded[4..]).unwrap() else { panic!("not a payload") };
            assert_eq!(payload[0].as_f64(), Some(expected), "{sent} forwarded as");
            // Zero-DOM raw forwarding preserves floats bit-for-bit as well.
            let (_, range) = split_payload_frame(body.as_bytes()).unwrap().unwrap();
            let raw_fwd = encode_raw_payload(None, None, &body.as_bytes()[range]).unwrap();
            let Frame::Payload { payload, .. } = serde_json::from_slice(&raw_fwd[4..]).unwrap() else { panic!("not a payload") };
            assert_eq!(payload[0].as_f64(), Some(expected), "{sent} raw-forwarded as");
        }
    }

    #[test]
    fn split_payload_frame_extracts_target_and_rejects_malformed_json() {
        let to = PeerId::from("abcd1234");
        let body = r#"{"payload":{"nested":[1,"a\"b}","true"]},"to":"abcd1234","t":"payload","from":null}"#;
        let (parsed_to, range) = split_payload_frame(body.as_bytes()).unwrap().unwrap();
        assert_eq!(parsed_to, Some(to.clone()));
        assert_eq!(&body[range.clone()], r#"{"nested":[1,"a\"b}","true"]}"#);
        let raw = encode_raw_payload(Some(&PeerId::from("sender1")), parsed_to.as_ref(), &body.as_bytes()[range]).unwrap();
        let decoded: Frame = serde_json::from_slice(&raw[4..]).unwrap();
        assert!(matches!(decoded, Frame::Payload { from: Some(f), to: Some(t), .. } if f == PeerId::from("sender1") && t == to));

        // Non-payload frame returns Ok(None).
        assert!(split_payload_frame(br#"{"t":"ping","nonce":7}"#).unwrap().is_none());
        // Malformed frames return Err.
        assert!(split_payload_frame(br#"{"t":"payload""#).is_err());
        assert!(split_payload_frame(br#"{"t":"payload","payload":{"unterminated":1}"#).is_err());
    }

    #[test]
    fn sender_stamp_overhead_matches_real_peer_id() {
        let sender = crate::Identity::generate().id();
        let target = crate::Identity::generate().id();
        assert_eq!(sender.as_str().len(), PEER_ID_HEX_LEN);

        let payload = serde_json::json!({"hello": "world", "nums": [1, 2, 3]});
        let raw = serde_json::to_vec(&payload).unwrap();

        for to in [None, Some(&target)] {
            let unstamped = encode_payload(None, to, &payload).expect("unstamped encodes");
            let stamped = encode_payload(Some(&sender), to, &payload).expect("stamped encodes");
            assert_eq!(stamped.len() - unstamped.len(), SENDER_STAMP_OVERHEAD);

            let raw_unstamped = encode_raw_payload(None, to, &raw).expect("raw unstamped encodes");
            let raw_stamped = encode_raw_payload(Some(&sender), to, &raw).expect("raw stamped encodes");
            assert_eq!(*raw_unstamped, *unstamped);
            assert_eq!(*raw_stamped, *stamped);
            assert_eq!(raw_stamped.len() - raw_unstamped.len(), SENDER_STAMP_OVERHEAD);

            let frame_unstamped =
                encode(&Frame::Payload { from: None, to: to.cloned(), payload: payload.clone() }).expect("frame unstamped");
            let frame_stamped =
                encode(&Frame::Payload { from: Some(sender.clone()), to: to.cloned(), payload: payload.clone() }).expect("frame stamped");
            assert_eq!(*frame_unstamped, *unstamped);
            assert_eq!(*frame_stamped, *stamped);
        }
    }

    #[test]
    fn guest_payload_cap_reserves_exact_sender_stamp_headroom() {
        let sender = crate::Identity::generate().id();
        let target = crate::Identity::generate().id();

        let make_raw_string = |str_len: usize, fill: u8| -> Vec<u8> {
            let mut raw = vec![fill; str_len + 2];
            raw[0] = b'"';
            raw[str_len + 1] = b'"';
            raw
        };

        for to in [None, Some(&target)] {
            let empty_guest_len = encode_payload(None, to, &Value::String(String::new())).unwrap().len() - 4;
            let exact_str_len = GUEST_BULK_CAP - empty_guest_len;

            // Exact guest cap: guest encodes, and host-stamped frame lands on exact BULK_CAP.
            let max_raw = make_raw_string(exact_str_len, b'a');
            let guest_raw = encode_raw_payload(None, to, &max_raw).expect("exact GUEST_BULK_CAP raw encodes on guest");
            assert_eq!(guest_raw.len() - 4, GUEST_BULK_CAP);
            let host_raw = encode_raw_payload(Some(&sender), to, &max_raw).expect("raw stamped exact GUEST_BULK_CAP fits BULK_CAP");
            assert_eq!(host_raw.len() - 4, BULK_CAP);

            let max_val = Value::String("a".repeat(exact_str_len));
            let guest_bytes = encode_payload(None, to, &max_val).expect("exact GUEST_BULK_CAP encodes on guest");
            assert_eq!(*guest_bytes, *guest_raw);
            let guest_frame =
                encode(&Frame::Payload { from: None, to: to.cloned(), payload: max_val.clone() }).expect("Frame::Payload encodes");
            assert_eq!(*guest_frame, *guest_raw);
            let host_bytes = encode_payload(Some(&sender), to, &max_val).expect("stamped exact GUEST_BULK_CAP fits BULK_CAP");
            assert_eq!(*host_bytes, *host_raw);

            // Any length in (GUEST_BULK_CAP, BULK_CAP] must be rejected on guest encode
            // and on stamped host encode so nothing can enter the silent-drop window.
            for bad_guest_len in [GUEST_BULK_CAP + 1, BULK_CAP] {
                let over_raw = make_raw_string(bad_guest_len - empty_guest_len, b'b');
                assert!(encode_raw_payload(None, to, &over_raw).is_none(), "guest encode_raw_payload should reject {bad_guest_len}");
                assert!(
                    encode_raw_payload(Some(&sender), to, &over_raw).is_none(),
                    "host encode_raw_payload should reject stamped {bad_guest_len}"
                );
            }

            let over_val = Value::String("b".repeat(exact_str_len + 1));
            assert!(encode_payload(None, to, &over_val).is_none(), "guest encode_payload should reject GUEST_BULK_CAP + 1");
            assert!(
                encode(&Frame::Payload { from: None, to: to.cloned(), payload: over_val.clone() }).is_none(),
                "guest encode(Frame::Payload) should reject GUEST_BULK_CAP + 1"
            );
            assert!(encode_payload(Some(&sender), to, &over_val).is_none(), "host encode_payload should reject stamped GUEST_BULK_CAP + 1");
        }
    }
}
