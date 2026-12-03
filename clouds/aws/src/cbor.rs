//! CBOR (RFC 8949) ↔ JSON for `smithy.protocols#rpcv2Cbor`.
//!
//! Decoding maps byte strings to base64 strings and tag-1 timestamps to epoch seconds, the same
//! forms the JSON protocols use, so shapers and facades see one representation. Encoding needs
//! the shape types JSON loses: `kind` names timestamp and floating-point members.

use base64::Engine;
use serde_json::{Map, Number, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Timestamp,
    Float,
}

pub fn decode(raw: &[u8]) -> Result<Value, String> {
    let mut d = Decoder { b: raw, off: 0 };
    let v = d.item(0)?;
    if d.off != raw.len() {
        return Err("trailing bytes after CBOR item".into());
    }
    Ok(v)
}

struct Decoder<'a> {
    b: &'a [u8],
    off: usize,
}

const MAX_DEPTH: usize = 64;

impl Decoder<'_> {
    fn byte(&mut self) -> Result<u8, String> {
        let v = *self.b.get(self.off).ok_or("unexpected end of CBOR")?;
        self.off += 1;
        Ok(v)
    }

    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self.off.checked_add(n).filter(|e| *e <= self.b.len());
        let end = end.ok_or("CBOR length exceeds input")?;
        let s = &self.b[self.off..end];
        self.off = end;
        Ok(s)
    }

    /// The argument of an initial byte with additional info `info`; `None` for indefinite length.
    fn arg(&mut self, info: u8) -> Result<Option<u64>, String> {
        Ok(Some(match info {
            0..=23 => u64::from(info),
            24 => u64::from(self.byte()?),
            25 => u64::from(u16::from_be_bytes(self.fixed()?)),
            26 => u64::from(u32::from_be_bytes(self.fixed()?)),
            27 => u64::from_be_bytes(self.fixed()?),
            31 => return Ok(None),
            _ => return Err(format!("reserved CBOR additional info {info}")),
        }))
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut a = [0u8; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }

    fn len(&mut self, info: u8) -> Result<Option<usize>, String> {
        self.arg(info)?
            .map(|n| usize::try_from(n).map_err(|_| "CBOR length too large".to_string()))
            .transpose()
    }

    fn at_break(&self) -> bool {
        self.b.get(self.off) == Some(&0xff)
    }

    /// Concatenated chunks of a (possibly indefinite-length) byte or text string.
    fn chunks(&mut self, major: u8, info: u8) -> Result<Vec<u8>, String> {
        match self.len(info)? {
            Some(n) => Ok(self.take(n)?.to_vec()),
            None => {
                let mut out = vec![];
                while !self.at_break() {
                    let ib = self.byte()?;
                    if ib >> 5 != major {
                        return Err("mismatched chunk in indefinite string".into());
                    }
                    let n = self.len(ib & 0x1f)?.ok_or("nested indefinite string")?;
                    out.extend_from_slice(self.take(n)?);
                }
                self.off += 1;
                Ok(out)
            }
        }
    }

    fn item(&mut self, depth: usize) -> Result<Value, String> {
        if depth > MAX_DEPTH {
            return Err("CBOR nesting too deep".into());
        }
        let ib = self.byte()?;
        let (major, info) = (ib >> 5, ib & 0x1f);
        Ok(match major {
            0 => Value::from(self.arg(info)?.ok_or("indefinite integer")?),
            1 => {
                let n = self.arg(info)?.ok_or("indefinite integer")?;
                i64::try_from(n)
                    .map(|n| Value::from(-1 - n))
                    .unwrap_or_else(|_| float(-1.0 - n as f64))
            }
            2 => Value::String(
                base64::engine::general_purpose::STANDARD.encode(self.chunks(2, info)?),
            ),
            3 => Value::String(
                String::from_utf8(self.chunks(3, info)?)
                    .map_err(|_| "invalid UTF-8 in CBOR text")?,
            ),
            4 => {
                let mut items = vec![];
                match self.len(info)? {
                    Some(n) => {
                        for _ in 0..n {
                            items.push(self.item(depth + 1)?);
                        }
                    }
                    None => {
                        while !self.at_break() {
                            items.push(self.item(depth + 1)?);
                        }
                        self.off += 1;
                    }
                }
                Value::Array(items)
            }
            5 => {
                let mut m = Map::new();
                let n = self.len(info)?;
                let mut i = 0;
                while n.map_or(!self.at_break(), |n| i < n) {
                    let k = match self.item(depth + 1)? {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    let v = self.item(depth + 1)?;
                    m.insert(k, v);
                    i += 1;
                }
                if n.is_none() {
                    self.off += 1;
                }
                Value::Object(m)
            }
            // Tags: 1 (epoch timestamp) keeps its number; other tags are transparent.
            6 => {
                self.arg(info)?;
                self.item(depth + 1)?
            }
            _ => match info {
                20 => Value::Bool(false),
                21 => Value::Bool(true),
                22 | 23 => Value::Null,
                25 => float(half(u16::from_be_bytes(self.fixed()?))),
                26 => float(f64::from(f32::from_be_bytes(self.fixed()?))),
                27 => float(f64::from_be_bytes(self.fixed()?)),
                _ => return Err(format!("unsupported CBOR simple value {info}")),
            },
        })
    }
}

fn float(f: f64) -> Value {
    Number::from_f64(f)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn half(h: u16) -> f64 {
    let exp = (h >> 10) & 0x1f;
    let mant = f64::from(h & 0x3ff);
    let v = match exp {
        0 => mant * 2f64.powi(-24),
        31 if mant == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        _ => (1.0 + mant / 1024.0) * 2f64.powi(i32::from(exp) - 15),
    };
    if h & 0x8000 != 0 {
        -v
    } else {
        v
    }
}

/// Encodes `v`; `kind(member)` gives the type of an object member (applied to list elements too).
pub fn encode(v: &Value, kind: &dyn Fn(&str) -> Kind) -> Vec<u8> {
    let mut out = vec![];
    write(v, Kind::Plain, kind, &mut out);
    out
}

fn head(major: u8, n: u64, out: &mut Vec<u8>) {
    let m = major << 5;
    match n {
        0..=23 => out.push(m | n as u8),
        24..=0xff => out.extend([m | 24, n as u8]),
        0x100..=0xffff => {
            out.push(m | 25);
            out.extend((n as u16).to_be_bytes());
        }
        0x1_0000..=0xffff_ffff => {
            out.push(m | 26);
            out.extend((n as u32).to_be_bytes());
        }
        _ => {
            out.push(m | 27);
            out.extend(n.to_be_bytes());
        }
    }
}

fn write_f64(f: f64, out: &mut Vec<u8>) {
    out.push(0xfb);
    out.extend(f.to_be_bytes());
}

fn write_int(n: &Number, out: &mut Vec<u8>) {
    if let Some(u) = n.as_u64() {
        head(0, u, out);
    } else if let Some(i) = n.as_i64() {
        head(1, (-1 - i) as u64, out);
    } else {
        write_f64(n.as_f64().unwrap_or_default(), out);
    }
}

fn epoch(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                .ok()
                .map(|t| t.unix_timestamp_nanos() as f64 / 1e9)
        }
        _ => None,
    }
}

fn write(v: &Value, k: Kind, kind: &dyn Fn(&str) -> Kind, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.push(0xf6),
        Value::Bool(b) => out.push(if *b { 0xf5 } else { 0xf4 }),
        Value::Array(items) => {
            head(4, items.len() as u64, out);
            for i in items {
                write(i, k, kind, out);
            }
        }
        Value::Object(m) => {
            head(5, m.len() as u64, out);
            for (key, val) in m {
                head(3, key.len() as u64, out);
                out.extend(key.as_bytes());
                write(val, kind(key), kind, out);
            }
        }
        _ if k == Kind::Timestamp && epoch(v).is_some() => {
            out.push(0xc1);
            let secs = epoch(v).unwrap_or_default();
            if secs.fract() == 0.0 && secs.abs() < 1e15 {
                write_int(&Number::from(secs as i64), out);
            } else {
                write_f64(secs, out);
            }
        }
        Value::Number(n) if k == Kind::Float => write_f64(n.as_f64().unwrap_or_default(), out),
        Value::Number(n) => write_int(n, out),
        Value::String(s) => {
            head(3, s.len() as u64, out);
            out.extend(s.as_bytes());
        }
    }
}

/// An rpcv2Cbor response; `hint` looks up `cbor.time.<member>` / `cbor.float.<member>`.
pub fn output<'a>(
    status: u16,
    v: &Value,
    hint: &dyn Fn(&str) -> Option<&'a str>,
) -> mcle_sdk::OpOutput {
    let kind = |k: &str| {
        if hint(&format!("cbor.time.{k}")).is_some() {
            Kind::Timestamp
        } else if hint(&format!("cbor.float.{k}")).is_some() {
            Kind::Float
        } else {
            Kind::Plain
        }
    };
    mcle_sdk::OpOutput {
        status,
        headers: vec![("smithy-protocol".into(), "rpc-v2-cbor".into())],
        body: mcle_sdk::io::Body::Bytes {
            content_type: "application/cbor".into(),
            data: encode(v, &kind).into(),
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_with_types() {
        let kind = |k: &str| match k {
            "T" => Kind::Timestamp,
            "F" => Kind::Float,
            _ => Kind::Plain,
        };
        let v =
            json!({"a": [1, -2, "x"], "F": 80, "T": "2026-01-01T00:00:00Z", "b": true, "n": null});
        let bytes = encode(&v, &kind);
        let back = decode(&bytes).unwrap();
        assert_eq!(back["a"], json!([1, -2, "x"]));
        assert_eq!(back["F"], json!(80.0));
        assert_eq!(back["T"], json!(1767225600));
        assert_eq!(back["b"], json!(true));
        // `F` is a float64 (0xfb) and `T` is tag 1 over an integer.
        assert!(bytes.windows(2).any(|w| w == [b'F', 0xfb]));
        assert!(bytes.windows(3).any(|w| w == [b'T', 0xc1, 0x1a]));
    }

    #[test]
    fn decodes_indefinite_lengths_halves_and_bytes() {
        // {_ "k": [_ 1, 2], "h": 1.5 (half), "b": h'0102', "s": (_ "ab" "c")}
        let raw = [
            0xbf, 0x61, b'k', 0x9f, 0x01, 0x02, 0xff, 0x61, b'h', 0xf9, 0x3e, 0x00, 0x61, b'b',
            0x42, 0x01, 0x02, 0x61, b's', 0x7f, 0x62, b'a', b'b', 0x61, b'c', 0xff, 0xff,
        ];
        assert_eq!(
            decode(&raw).unwrap(),
            json!({"k": [1, 2], "h": 1.5, "b": "AQI=", "s": "abc"})
        );
        assert!(decode(&[0x9f, 0x01]).is_err());
        assert!(decode(&[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err());
    }
}
