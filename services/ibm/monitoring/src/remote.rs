//! Prometheus remote write: a snappy-compressed (block format) protobuf `WriteRequest`.

use std::collections::BTreeMap;

pub struct TimeSeries {
    pub labels: BTreeMap<String, String>,
    pub samples: Vec<(i64, f64)>,
}

fn varint(d: &[u8], p: &mut usize) -> Result<u64, String> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *d.get(*p).ok_or("truncated varint")?;
        *p += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err("varint too long".into())
}

pub fn snappy(d: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut p = 0;
    let n = varint(d, &mut p)? as usize;
    if n > limit {
        return Err("decompressed body too large".into());
    }
    let mut out = Vec::with_capacity(n);
    let le = |b: &[u8]| b.iter().rev().fold(0usize, |a, x| a << 8 | *x as usize);
    while p < d.len() {
        let tag = d[p];
        p += 1;
        let (len, off) = match tag & 3 {
            0 => {
                let mut len = (tag >> 2) as usize;
                if len >= 60 {
                    let k = len - 59;
                    len = le(d.get(p..p + k).ok_or("truncated literal")?);
                    p += k;
                }
                let lit = d.get(p..p + len + 1).ok_or("truncated literal")?;
                out.extend_from_slice(lit);
                p += len + 1;
                continue;
            }
            1 => {
                let b = *d.get(p).ok_or("truncated copy")? as usize;
                p += 1;
                (
                    4 + ((tag >> 2) & 7) as usize,
                    ((tag as usize >> 5) << 8) | b,
                )
            }
            2 => {
                let o = le(d.get(p..p + 2).ok_or("truncated copy")?);
                p += 2;
                (1 + (tag >> 2) as usize, o)
            }
            _ => {
                let o = le(d.get(p..p + 4).ok_or("truncated copy")?);
                p += 4;
                (1 + (tag >> 2) as usize, o)
            }
        };
        if off == 0 || off > out.len() {
            return Err("bad copy offset".into());
        }
        let start = out.len() - off;
        for k in 0..len {
            out.push(out[start + k]);
        }
        if out.len() > n {
            return Err("decompressed length mismatch".into());
        }
    }
    if out.len() != n {
        return Err("decompressed length mismatch".into());
    }
    Ok(out)
}

/// The fields of one message: `(field number, wire value)`.
enum Field<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
}

fn fields(d: &[u8]) -> Result<Vec<(u64, Field<'_>)>, String> {
    let mut p = 0;
    let mut out = vec![];
    while p < d.len() {
        let key = varint(d, &mut p)?;
        let f = match key & 7 {
            0 => Field::Varint(varint(d, &mut p)?),
            1 => {
                let b = d.get(p..p + 8).ok_or("truncated fixed64")?;
                p += 8;
                Field::Fixed64(u64::from_le_bytes(b.try_into().map_err(|_| "bad fixed64")?))
            }
            2 => {
                let n = varint(d, &mut p)? as usize;
                let b = d.get(p..p + n).ok_or("truncated field")?;
                p += n;
                Field::Bytes(b)
            }
            5 => {
                p += 4;
                Field::Varint(0)
            }
            w => return Err(format!("unsupported wire type {w}")),
        };
        out.push((key >> 3, f));
    }
    Ok(out)
}

fn text(b: &[u8]) -> Result<String, String> {
    String::from_utf8(b.to_vec()).map_err(|_| "label is not UTF-8".to_string())
}

pub fn write_request(d: &[u8]) -> Result<Vec<TimeSeries>, String> {
    let mut out = vec![];
    for (n, f) in fields(d)? {
        let (1, Field::Bytes(ts)) = (n, f) else {
            continue;
        };
        let mut series = TimeSeries {
            labels: BTreeMap::new(),
            samples: vec![],
        };
        for (n, f) in fields(ts)? {
            match (n, f) {
                (1, Field::Bytes(l)) => {
                    let (mut k, mut v) = (String::new(), String::new());
                    for (n, f) in fields(l)? {
                        match (n, f) {
                            (1, Field::Bytes(b)) => k = text(b)?,
                            (2, Field::Bytes(b)) => v = text(b)?,
                            _ => {}
                        }
                    }
                    series.labels.insert(k, v);
                }
                (2, Field::Bytes(s)) => {
                    let (mut v, mut t) = (0f64, 0i64);
                    for (n, f) in fields(s)? {
                        match (n, f) {
                            (1, Field::Fixed64(b)) => v = f64::from_bits(b),
                            (2, Field::Varint(x)) => t = x as i64,
                            _ => {}
                        }
                    }
                    series.samples.push((t, v));
                }
                _ => {}
            }
        }
        out.push(series);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn decodes() {
        // Literal "abcd", then a 1-byte-offset copy of 4 bytes at offset 4: "abcdabcd".
        assert_eq!(
            snappy(&[8, 0x0c, b'a', b'b', b'c', b'd', 0x01, 4], 100).unwrap(),
            b"abcdabcd"
        );
        assert!(snappy(&[8, 0x0c, b'a'], 100).is_err());
        // WriteRequest{timeseries: [{labels: [{__name__: "up"}], samples: [{value: 1.0, timestamp: 5}]}]}
        let label = [&[0x0a, 8][..], b"__name__", &[0x12, 2], b"up"].concat();
        let sample = [&[0x09][..], &1.0f64.to_le_bytes(), &[0x10, 5]].concat();
        let ts = [
            &[0x0a, label.len() as u8][..],
            &label,
            &[0x12, sample.len() as u8],
            &sample,
        ]
        .concat();
        let req = [&[0x0a, ts.len() as u8][..], &ts].concat();
        let got = write_request(&req).unwrap();
        assert_eq!(got[0].labels["__name__"], "up");
        assert_eq!(got[0].samples, vec![(5, 1.0)]);
    }
}
