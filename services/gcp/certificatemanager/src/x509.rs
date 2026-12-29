//! The expiry and DNS names of a PEM certificate, read straight from its DER.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

pub struct Certificate {
    pub not_after: OffsetDateTime,
    pub dns_names: Vec<String>,
}

/// `(tag, contents, rest)` of the first element of `der`.
fn element(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = der.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    let mut len = usize::from(first);
    if first & 0x80 != 0 {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 3 {
            return None;
        }
        len = rest
            .get(..n)?
            .iter()
            .fold(0, |a, b| (a << 8) | usize::from(*b));
        rest = &rest[n..];
    }
    Some((tag, rest.get(..len)?, rest.get(len..)?))
}

fn time(tag: u8, body: &[u8]) -> Option<OffsetDateTime> {
    let s = std::str::from_utf8(body).ok()?.strip_suffix('Z')?;
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (year, s) = match tag {
        // UTCTime: years 50-99 are in the last century.
        0x17 => {
            let y: i32 = s.get(..2)?.parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, s.get(2..)?)
        }
        0x18 => (s.get(..4)?.parse().ok()?, s.get(4..)?),
        _ => return None,
    };
    let two = |i: usize| s.get(i..i + 2)?.parse::<u8>().ok();
    let date = Date::from_calendar_date(year, Month::try_from(two(0)?).ok()?, two(2)?).ok()?;
    let at = Time::from_hms(two(4)?, two(6)?, two(8)?).ok()?;
    Some(PrimitiveDateTime::new(date, at).assume_utc())
}

/// The `dNSName`s of a subjectAltName extension among `extensions`.
fn dns_names(mut extensions: &[u8]) -> Vec<String> {
    const SUBJECT_ALT_NAME: [u8; 3] = [0x55, 0x1d, 0x11];
    while let Some((_, extension, rest)) = element(extensions) {
        extensions = rest;
        let Some((0x06, oid, mut tail)) = element(extension) else {
            continue;
        };
        if oid != SUBJECT_ALT_NAME {
            continue;
        }
        // An optional `critical` flag precedes the value.
        if let Some((0x01, _, after)) = element(tail) {
            tail = after;
        }
        let Some((0x04, value, _)) = element(tail) else {
            break;
        };
        let Some((0x30, mut names, _)) = element(value) else {
            break;
        };
        let mut found = Vec::new();
        while let Some((tag, name, rest)) = element(names) {
            names = rest;
            if tag == 0x82 {
                found.push(String::from_utf8_lossy(name).into_owned());
            }
        }
        return found;
    }
    Vec::new()
}

/// The DER of the first `CERTIFICATE` block of `pem`.
fn der(pem: &str) -> Option<Vec<u8>> {
    let body = pem.split_once("-----BEGIN CERTIFICATE-----")?.1;
    let body = body.split_once("-----END CERTIFICATE-----")?.0;
    let text: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    STANDARD.decode(text).ok()
}

pub fn parse(pem: &str) -> Option<Certificate> {
    let der = der(pem)?;
    let (0x30, certificate, _) = element(&der)? else {
        return None;
    };
    let (0x30, mut tbs, _) = element(certificate)? else {
        return None;
    };
    // [0] version is absent from version 1 certificates.
    if let (0xa0, _, rest) = element(tbs)? {
        tbs = rest;
    }
    // serial number, signature algorithm, issuer
    for _ in 0..3 {
        tbs = element(tbs)?.2;
    }
    let (0x30, validity, mut rest) = element(tbs)? else {
        return None;
    };
    let (_, _, after) = element(validity)?;
    let (tag, body, _) = element(after)?;
    let not_after = time(tag, body)?;
    // subject, public key, optional unique ids, then [3] extensions
    let mut names = Vec::new();
    while let Some((tag, contents, after)) = element(rest) {
        if tag == 0xa3 {
            if let Some((0x30, extensions, _)) = element(contents) {
                names = dns_names(extensions);
            }
        }
        rest = after;
    }
    Some(Certificate {
        not_after,
        dns_names: names,
    })
}
