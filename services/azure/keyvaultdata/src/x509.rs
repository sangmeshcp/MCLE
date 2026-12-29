//! The DER that certificates need: reading a certificate's subject, validity and public key, and
//! writing and reading unencrypted PKCS#12.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const OID: u8 = 0x06;
const OCTETS: u8 = 0x04;
const EXPLICIT: u8 = 0xa0;

/// 1.2.840.113549.1.7.1, `data`.
const DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
/// 1.2.840.113549.1.12.10.1.1, `keyBag`.
const KEY_BAG: &[u8] = &[
    0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x0c, 0x0a, 0x01, 0x01,
];
/// 1.2.840.113549.1.12.10.1.3, `certBag`.
const CERT_BAG: &[u8] = &[
    0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x0c, 0x0a, 0x01, 0x03,
];
/// 1.2.840.113549.1.9.22.1, `x509Certificate`.
const X509_CERT: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x16, 0x01];

/// Tag, content, the whole element, and what follows it.
type Element<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

/// The first tag-length-value of `input`.
fn read(input: &[u8]) -> Option<Element<'_>> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, header) = if first < 0x80 {
        (usize::from(first), 2)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let length = rest[..n]
            .iter()
            .fold(0usize, |a, b| (a << 8) | usize::from(*b));
        (length, 2 + n)
    };
    let end = header.checked_add(length)?;
    if input.len() < end {
        return None;
    }
    Some((tag, &input[header..end], &input[..end], &input[end..]))
}

fn children(mut input: &[u8]) -> Vec<(u8, &[u8], &[u8])> {
    let mut out = Vec::new();
    while let Some((tag, content, whole, rest)) = read(input) {
        out.push((tag, content, whole));
        input = rest;
    }
    out
}

fn inside(input: &[u8], tag: u8) -> Option<&[u8]> {
    read(input).filter(|r| r.0 == tag).map(|r| r.1)
}

fn write(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if content.len() < 0x80 {
        out.push(content.len() as u8);
    } else {
        let bytes = content.len().to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | (bytes.len() - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
    out.extend_from_slice(content);
    out
}

fn sequence(parts: &[Vec<u8>]) -> Vec<u8> {
    write(SEQUENCE, &parts.concat())
}

fn content_info(data: &[u8]) -> Vec<u8> {
    sequence(&[write(OID, DATA), write(EXPLICIT, &write(OCTETS, data))])
}

/// A PKCS#12 file with no password: the private key, then the certificates, leaf first.
pub fn pkcs12(key: &[u8], certificates: &[Vec<u8>]) -> Vec<u8> {
    let mut bags = vec![sequence(&[write(OID, KEY_BAG), write(EXPLICIT, key)])];
    for der in certificates {
        let cert = sequence(&[write(OID, X509_CERT), write(EXPLICIT, &write(OCTETS, der))]);
        bags.push(sequence(&[write(OID, CERT_BAG), write(EXPLICIT, &cert)]));
    }
    let safe = sequence(&[content_info(&sequence(&bags))]);
    sequence(&[write(0x02, &[3]), content_info(&safe)])
}

/// Key and certificates of an unencrypted PKCS#12 file.
pub fn read_pkcs12(der: &[u8]) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
    let pfx = children(inside(der, SEQUENCE)?);
    let data = |info: &[u8]| -> Option<Vec<u8>> {
        let parts = children(info);
        let (_, oid, _) = parts.first()?;
        if *oid != DATA {
            return None;
        }
        inside(parts.get(1)?.1, OCTETS).map(<[u8]>::to_vec)
    };
    let safe = data(pfx.get(1)?.1)?;
    let (mut key, mut certificates) = (None, Vec::new());
    for (_, info, _) in children(inside(&safe, SEQUENCE)?) {
        let contents = data(info)?;
        for (_, bag, _) in children(inside(&contents, SEQUENCE)?) {
            let parts = children(bag);
            let (oid, value) = (parts.first()?.1, parts.get(1)?.1);
            if oid == KEY_BAG {
                key = Some(value.to_vec());
            } else if oid == CERT_BAG {
                let cert = children(inside(value, SEQUENCE)?);
                certificates.push(inside(cert.get(1)?.1, OCTETS)?.to_vec());
            }
        }
    }
    Some((key?, certificates))
}

pub fn pem(label: &str, der: &[u8]) -> String {
    let b = STANDARD.encode(der);
    let lines: Vec<&str> = b
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

/// The `(label, DER)` blocks of PEM text.
pub fn pem_blocks(text: &str) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut label: Option<String> = None;
    let mut body = String::new();
    for line in text.lines().map(str::trim) {
        if let Some(l) = line
            .strip_prefix("-----BEGIN ")
            .and_then(|l| l.strip_suffix("-----"))
        {
            label = Some(l.to_string());
            body.clear();
        } else if line.starts_with("-----END ") {
            if let (Some(l), Ok(der)) = (label.take(), STANDARD.decode(&body)) {
                out.push((l, der));
            }
        } else if label.is_some() {
            body.push_str(line);
        }
    }
    out
}

pub struct Certificate {
    pub subject: String,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
    /// DER `SubjectPublicKeyInfo`.
    pub public_key: Vec<u8>,
}

fn time_of(tag: u8, text: &[u8]) -> Option<OffsetDateTime> {
    let text = std::str::from_utf8(text).ok()?.strip_suffix('Z')?;
    let (year, rest) = match tag {
        // UTCTime has two-digit years, from 1950.
        0x17 => {
            let y: i32 = text.get(..2)?.parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, text.get(2..)?)
        }
        _ => (text.get(..4)?.parse().ok()?, text.get(4..)?),
    };
    let two = |i: usize| rest.get(i..i + 2)?.parse::<u8>().ok();
    let date = Date::from_calendar_date(year, Month::try_from(two(0)?).ok()?, two(2)?).ok()?;
    let time = Time::from_hms(two(4)?, two(6)?, two(8).unwrap_or(0)).ok()?;
    Some(PrimitiveDateTime::new(date, time).assume_utc())
}

/// `CN=…,O=…` for a DER `Name`.
fn name_of(name: &[u8]) -> String {
    let mut parts = Vec::new();
    for (_, set, _) in children(name).into_iter().filter(|c| c.0 == SET) {
        for (_, pair, _) in children(set) {
            let pair = children(pair);
            let (Some(oid), Some(value)) = (pair.first(), pair.get(1)) else {
                continue;
            };
            let key = match oid.1 {
                [0x55, 0x04, 0x03] => "CN",
                [0x55, 0x04, 0x06] => "C",
                [0x55, 0x04, 0x07] => "L",
                [0x55, 0x04, 0x08] => "S",
                [0x55, 0x04, 0x0a] => "O",
                [0x55, 0x04, 0x0b] => "OU",
                _ => continue,
            };
            parts.push(format!("{key}={}", String::from_utf8_lossy(value.1)));
        }
    }
    parts.join(",")
}

pub fn certificate(der: &[u8]) -> Option<Certificate> {
    let outer = inside(der, SEQUENCE)?;
    let tbs = inside(outer, SEQUENCE)?;
    let mut fields = children(tbs);
    if fields.first()?.0 == EXPLICIT {
        fields.remove(0);
    }
    // serial, signature algorithm, issuer, validity, subject, public key.
    let validity = children(fields.get(3)?.1);
    let at = |i: usize| {
        let v = validity.get(i)?;
        time_of(v.0, v.1)
    };
    Some(Certificate {
        subject: name_of(fields.get(4)?.1),
        not_before: at(0)?,
        not_after: at(1)?,
        public_key: fields.get(5)?.2.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkcs12_round_trips() {
        let key = sequence(&[write(0x02, &[1])]);
        let certs = vec![vec![7u8; 200], vec![8u8; 3]];
        let pfx = pkcs12(&key, &certs);
        assert_eq!(read_pkcs12(&pfx), Some((key, certs)));
    }

    #[test]
    fn pem_round_trips() {
        let text = pem("CERTIFICATE", &[1, 2, 3]);
        assert_eq!(
            pem_blocks(&text),
            vec![("CERTIFICATE".into(), vec![1, 2, 3])]
        );
    }
}
