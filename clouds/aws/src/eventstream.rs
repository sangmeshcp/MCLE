//! `application/vnd.amazon.eventstream`: each message is a prelude (total and header lengths,
//! CRC-32 of those), headers, payload and a CRC-32 of everything before it.

use serde_json::Value;

pub const CONTENT_TYPE: &str = "application/vnd.amazon.eventstream";

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// Appends one message with string headers. Header names and values are ours, so they fit
/// their one- and two-byte lengths.
fn frame(out: &mut Vec<u8>, headers: &[(&str, &str)], payload: &[u8]) {
    let mut h = Vec::new();
    for (name, value) in headers {
        h.push(name.len() as u8);
        h.extend_from_slice(name.as_bytes());
        h.push(7);
        h.extend_from_slice(&(value.len() as u16).to_be_bytes());
        h.extend_from_slice(value.as_bytes());
    }
    let start = out.len();
    let total = 16 + h.len() + payload.len();
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&(h.len() as u32).to_be_bytes());
    let prelude = crc32(&out[start..]);
    out.extend_from_slice(&prelude.to_be_bytes());
    out.extend_from_slice(&h);
    out.extend_from_slice(payload);
    let message = crc32(&out[start..]);
    out.extend_from_slice(&message.to_be_bytes());
}

/// The event `kind` with a JSON payload.
pub fn event(out: &mut Vec<u8>, kind: &str, payload: &Value) {
    frame(
        out,
        &[
            (":message-type", "event"),
            (":event-type", kind),
            (":content-type", "application/json"),
        ],
        payload.to_string().as_bytes(),
    );
}

/// The event `kind` with a payload of its own type, or none.
pub fn raw_event(out: &mut Vec<u8>, kind: &str, content_type: Option<&str>, payload: &[u8]) {
    let mut headers = vec![(":message-type", "event"), (":event-type", kind)];
    if let Some(t) = content_type {
        headers.push((":content-type", t));
    }
    frame(out, &headers, payload);
}

/// A modeled exception, which ends the stream. `kind` is the member name, such as
/// `throttlingException`.
pub fn exception(out: &mut Vec<u8>, kind: &str, message: &str) {
    frame(
        out,
        &[
            (":message-type", "exception"),
            (":exception-type", kind),
            (":content-type", "application/json"),
        ],
        serde_json::json!({ "message": message })
            .to_string()
            .as_bytes(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let mut out = Vec::new();
        event(&mut out, "messageStop", &serde_json::json!({}));
        let n = out.len();
        assert_eq!(out[..4], (n as u32).to_be_bytes());
        assert_eq!(out[8..12], crc32(&out[..8]).to_be_bytes());
        assert_eq!(out[n - 4..], crc32(&out[..n - 4]).to_be_bytes());
    }
}
