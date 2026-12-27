//! The parts of PEM, DER and SSH public keys that IAM's certificate and key operations read.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use time::{Date, Month, OffsetDateTime};

/// The label and bytes of the first PEM block.
pub fn block(text: &str) -> Option<(&str, Vec<u8>)> {
    let rest = text.split_once("-----BEGIN ")?.1;
    let (label, rest) = rest.split_once("-----")?;
    let (body, _) = rest.split_once(&format!("-----END {label}-----"))?;
    let body: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    Some((label, STANDARD.decode(body).ok()?))
}

pub fn armor(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let lines: Vec<&str> = b64
        .as_bytes()
        .chunks(64)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----",
        lines.join("\n")
    )
}

/// `(tag, content, rest)` of the first DER value.
fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, b) = b.split_first()?;
    let (&first, b) = b.split_first()?;
    let (len, b) = match first {
        0..=0x7f => (usize::from(first), b),
        0x81..=0x84 => {
            let n = usize::from(first & 0x7f);
            let len = b
                .get(..n)?
                .iter()
                .fold(0usize, |l, &x| (l << 8) | usize::from(x));
            (len, &b[n..])
        }
        _ => return None,
    };
    Some((tag, b.get(..len)?, &b[len..]))
}

fn expect(b: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    tlv(b)
        .filter(|(t, ..)| *t == tag)
        .map(|(_, c, rest)| (c, rest))
}

fn time_value(tag: u8, v: &[u8]) -> Option<OffsetDateTime> {
    let s = std::str::from_utf8(v).ok()?.strip_suffix('Z')?;
    let (year, s) = match tag {
        0x17 => {
            let y: i32 = s.get(..2)?.parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, s.get(2..)?)
        }
        0x18 => (s.get(..4)?.parse().ok()?, s.get(4..)?),
        _ => return None,
    };
    let part = |i: usize| s.get(i..i + 2).and_then(|p| p.parse::<u8>().ok());
    Date::from_calendar_date(year, Month::try_from(part(0)?).ok()?, part(2)?)
        .ok()?
        .with_hms(part(4)?, part(6)?, part(8)?)
        .ok()
        .map(|t| t.assume_utc())
}

/// The `notAfter` of a PEM X.509 certificate; `None` when it is not one. The signature is not
/// checked.
pub fn certificate_expiry(text: &str) -> Option<OffsetDateTime> {
    let (label, der) = block(text)?;
    if label != "CERTIFICATE" {
        return None;
    }
    let (cert, _) = expect(&der, 0x30)?;
    let (mut tbs, _) = expect(cert, 0x30)?;
    if tbs.first() == Some(&0xa0) {
        tbs = tlv(tbs)?.2;
    }
    // Serial number, signature algorithm and issuer come before the validity.
    for _ in 0..3 {
        tbs = tlv(tbs)?.2;
    }
    let (validity, _) = expect(tbs, 0x30)?;
    let (_, _, not_after) = tlv(validity)?;
    let (tag, value, _) = tlv(not_after)?;
    time_value(tag, value)
}

pub fn is_private_key(text: &str) -> bool {
    block(text).is_some_and(|(label, der)| label.ends_with("PRIVATE KEY") && !der.is_empty())
}

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n
            .to_be_bytes()
            .into_iter()
            .skip_while(|&b| b == 0)
            .collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(content);
    out
}

/// `rsaEncryption` with NULL parameters.
const RSA_ALGORITHM: [u8; 15] = [
    0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
];

/// An RSA public key: exponent and modulus as minimal positive big-endian integers.
pub struct RsaKey {
    e: Vec<u8>,
    n: Vec<u8>,
}

fn positive(v: &[u8]) -> Vec<u8> {
    let mut v: Vec<u8> = v.iter().copied().skip_while(|&b| b == 0).collect();
    if v.first().is_none_or(|&b| b & 0x80 != 0) {
        v.insert(0, 0);
    }
    v
}

fn ssh_field(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
    let rest = &b[4..];
    Some((rest.get(..n)?, &rest[n..]))
}

impl RsaKey {
    fn from_pkcs1(b: &[u8]) -> Option<Self> {
        let (seq, _) = expect(b, 0x30)?;
        let (n, rest) = expect(seq, 0x02)?;
        let (e, _) = expect(rest, 0x02)?;
        Some(RsaKey {
            e: positive(e),
            n: positive(n),
        })
    }

    fn from_spki(b: &[u8]) -> Option<Self> {
        let (seq, _) = expect(b, 0x30)?;
        let bits = seq.strip_prefix(&RSA_ALGORITHM)?;
        let (bits, _) = expect(bits, 0x03)?;
        Self::from_pkcs1(bits.get(1..)?)
    }

    /// An `ssh-rsa AAAA… comment` line.
    pub fn from_ssh(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        if words.next()? != "ssh-rsa" {
            return None;
        }
        let blob = STANDARD.decode(words.next()?).ok()?;
        let (kind, rest) = ssh_field(&blob)?;
        let (e, rest) = ssh_field(rest)?;
        let (n, _) = ssh_field(rest)?;
        (kind == b"ssh-rsa").then(|| RsaKey {
            e: positive(e),
            n: positive(n),
        })
    }

    pub fn from_pem(text: &str) -> Option<Self> {
        match block(text)? {
            ("PUBLIC KEY", der) => Self::from_spki(&der),
            ("RSA PUBLIC KEY", der) => Self::from_pkcs1(&der),
            _ => None,
        }
    }

    pub fn bits(&self) -> usize {
        let n: &[u8] = self.n.strip_prefix(&[0]).unwrap_or(&self.n);
        n.first()
            .map_or(0, |b| n.len() * 8 - b.leading_zeros() as usize)
    }

    fn blob(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for field in [&b"ssh-rsa"[..], &self.e, &self.n] {
            out.extend((field.len() as u32).to_be_bytes());
            out.extend_from_slice(field);
        }
        out
    }

    pub fn ssh(&self) -> String {
        format!("ssh-rsa {}", STANDARD.encode(self.blob()))
    }

    pub fn pem(&self) -> String {
        let pkcs1 = der(0x30, &[der(0x02, &self.n), der(0x02, &self.e)].concat());
        let mut bits = vec![0];
        bits.extend(pkcs1);
        let spki = der(0x30, &[RSA_ALGORITHM.to_vec(), der(0x03, &bits)].concat());
        armor("PUBLIC KEY", &spki)
    }

    /// The MD5 fingerprint of the SSH form, as colon-separated hex.
    pub fn fingerprint(&self) -> String {
        let hex = mcle_cloud_aws::md5::hex(&self.blob());
        let pairs: Vec<&str> = hex
            .as_bytes()
            .chunks(2)
            .filter_map(|c| std::str::from_utf8(c).ok())
            .collect();
        pairs.join(":")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_and_pem_forms_round_trip() {
        let key = RsaKey {
            e: vec![1, 0, 1],
            n: positive(&[0xc3; 256]),
        };
        let back = RsaKey::from_pem(&key.pem()).unwrap();
        assert_eq!(back.ssh(), key.ssh());
        assert_eq!(RsaKey::from_ssh(&key.ssh()).unwrap().pem(), key.pem());
        assert_eq!(key.bits(), 2048);
        assert!(RsaKey::from_ssh("ssh-rsa AAAA").is_none());
    }
}
