//! The Cast v2 wire format: each message is a protobuf `CastMessage` (cast_channel.proto) behind a
//! 4-byte big-endian length. Only the string-payload form is used (every namespace Atmosify needs
//! speaks JSON), so a hand-written codec for the seven fields replaces a protobuf dependency.

use anyhow::{Result, bail};

/// One `CastMessage` with a UTF-8 (JSON) payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub source: String,
    pub destination: String,
    pub namespace: String,
    pub payload: String,
}

/// Largest frame accepted (the protocol caps messages at 64 KiB).
pub const MAX_FRAME: usize = 64 * 1024;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn field_str(out: &mut Vec<u8>, field: u32, s: &str) {
    varint(out, u64::from(field << 3 | 2));
    varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

impl Message {
    pub fn new(source: &str, destination: &str, namespace: &str, payload: impl Into<String>) -> Message {
        Message { source: source.into(), destination: destination.into(), namespace: namespace.into(), payload: payload.into() }
    }

    /// The framed bytes: length prefix + protobuf.
    pub fn encode(&self) -> Vec<u8> {
        let mut pb = Vec::with_capacity(64 + self.payload.len());
        pb.extend_from_slice(&[0x08, 0x00]); // protocol_version = CASTV2_1_0
        field_str(&mut pb, 2, &self.source);
        field_str(&mut pb, 3, &self.destination);
        field_str(&mut pb, 4, &self.namespace);
        pb.extend_from_slice(&[0x28, 0x00]); // payload_type = STRING
        field_str(&mut pb, 6, &self.payload);
        let mut out = Vec::with_capacity(4 + pb.len());
        out.extend_from_slice(&(pb.len() as u32).to_be_bytes());
        out.extend_from_slice(&pb);
        out
    }

    /// Decode one protobuf body (without the length prefix). Unknown fields are skipped; a
    /// binary payload decodes as an empty string.
    pub fn decode(mut b: &[u8]) -> Result<Message> {
        fn take_varint(b: &mut &[u8]) -> Result<u64> {
            let mut v = 0u64;
            for shift in (0..64).step_by(7) {
                let Some((&x, rest)) = b.split_first() else { bail!("truncated varint") };
                *b = rest;
                v |= u64::from(x & 0x7f) << shift;
                if x & 0x80 == 0 {
                    return Ok(v);
                }
            }
            bail!("varint too long")
        }
        let mut m = Message::new("", "", "", "");
        while !b.is_empty() {
            let key = take_varint(&mut b)?;
            let (field, wire) = (key >> 3, key & 7);
            match wire {
                0 => {
                    take_varint(&mut b)?;
                }
                1 | 5 => {
                    let n = if wire == 1 { 8 } else { 4 };
                    if b.len() < n {
                        bail!("truncated fixed field");
                    }
                    b = &b[n..];
                }
                2 => {
                    let n = take_varint(&mut b)? as usize;
                    if b.len() < n {
                        bail!("truncated field {field}");
                    }
                    let (v, rest) = b.split_at(n);
                    b = rest;
                    let s = || String::from_utf8_lossy(v).into_owned();
                    match field {
                        2 => m.source = s(),
                        3 => m.destination = s(),
                        4 => m.namespace = s(),
                        6 => m.payload = s(),
                        _ => {}
                    }
                }
                _ => bail!("unsupported wire type {wire}"),
            }
        }
        Ok(m)
    }
}

/// Accumulates bytes from a socket read with a timeout (so a frame may arrive in pieces) and
/// yields whole messages.
#[derive(Default)]
pub struct Framer {
    buf: Vec<u8>,
}

impl Framer {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn pop(&mut self) -> Result<Option<Message>> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let n = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
        if n > MAX_FRAME {
            bail!("cast frame of {n} bytes: not a Cast device?");
        }
        if self.buf.len() < 4 + n {
            return Ok(None);
        }
        let m = Message::decode(&self.buf[4..4 + n]);
        self.buf.drain(..4 + n);
        m.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_in_pieces() {
        let m = Message::new("sender-0", "receiver-0", "urn:x-cast:com.google.cast.receiver", r#"{"type":"GET_STATUS","requestId":1}"#);
        let long = Message::new("a", "b", "c", "x".repeat(300)); // multi-byte length varint
        let mut bytes = m.encode();
        bytes.extend(long.encode());
        let mut f = Framer::default();
        let mut got = vec![];
        for chunk in bytes.chunks(7) {
            f.push(chunk);
            while let Some(x) = f.pop().unwrap() {
                got.push(x);
            }
        }
        assert_eq!(got, vec![m, long]);
    }

    #[test]
    fn known_encoding() {
        // Field numbers and wire types as in cast_channel.proto.
        let b = Message::new("s", "r", "n", "p").encode();
        assert_eq!(b, [0, 0, 0, 16, 0x08, 0, 0x12, 1, b's', 0x1a, 1, b'r', 0x22, 1, b'n', 0x28, 0, 0x32, 1, b'p']);
    }

    #[test]
    fn skips_unknown_fields() {
        // payload_binary (7) and an unknown fixed32 (field 9) are ignored.
        let mut pb = vec![0x08, 0x00, 0x12, 1, b's', 0x3a, 2, 1, 2, 0x4d, 1, 2, 3, 4, 0x32, 1, b'p'];
        let m = Message::decode(&pb).unwrap();
        assert_eq!((m.source.as_str(), m.payload.as_str()), ("s", "p"));
        pb.truncate(pb.len() - 1);
        assert!(Message::decode(&pb).is_err());
    }
}
