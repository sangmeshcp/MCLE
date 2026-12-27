//! Just enough DER to take the RSA public key and validity out of an X.509 certificate.

use base64::Engine;
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

pub struct Certificate {
    pub modulus: Vec<u8>,
    pub exponent: Vec<u8>,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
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

fn take(der: &mut &[u8], tag: u8) -> Option<Vec<u8>> {
    let (t, body, rest) = element(der)?;
    if t != tag {
        return None;
    }
    let body = body.to_vec();
    *der = rest;
    Some(body)
}

fn time(der: &mut &[u8]) -> Option<OffsetDateTime> {
    let (tag, body, rest) = element(der)?;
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
    *der = rest;
    Some(PrimitiveDateTime::new(date, at).assume_utc())
}

/// An integer without the sign byte DER puts before a leading one bit.
fn unsigned(mut v: Vec<u8>) -> Vec<u8> {
    while v.first() == Some(&0) {
        v.remove(0);
    }
    v
}

/// The certificate in a PEM block; `None` unless it carries an RSA key.
pub fn parse(pem: &str) -> Option<Certificate> {
    let body = pem
        .split_once("-----BEGIN CERTIFICATE-----")?
        .1
        .split_once("-----END CERTIFICATE-----")?
        .0;
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.split_whitespace().collect::<String>())
        .ok()?;
    let cert = take(&mut der.as_slice(), 0x30)?;
    let tbs = take(&mut cert.as_slice(), 0x30)?;
    let mut tbs = tbs.as_slice();
    if tbs.first() == Some(&0xa0) {
        take(&mut tbs, 0xa0)?;
    }
    take(&mut tbs, 0x02)?; // serial
    take(&mut tbs, 0x30)?; // signature algorithm
    take(&mut tbs, 0x30)?; // issuer
    let validity = take(&mut tbs, 0x30)?;
    let mut validity = validity.as_slice();
    let not_before = time(&mut validity)?;
    let not_after = time(&mut validity)?;
    take(&mut tbs, 0x30)?; // subject
    let spki = take(&mut tbs, 0x30)?;
    let mut spki = spki.as_slice();
    let algorithm = take(&mut spki, 0x30)?;
    // rsaEncryption, 1.2.840.113549.1.1.1
    const RSA: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    if take(&mut algorithm.as_slice(), 0x06)? != RSA {
        return None;
    }
    let bits = take(&mut spki, 0x03)?;
    let key = take(&mut bits.get(1..)?, 0x30)?;
    let mut key = key.as_slice();
    Some(Certificate {
        modulus: unsigned(take(&mut key, 0x02)?),
        exponent: unsigned(take(&mut key, 0x02)?),
        not_before,
        not_after,
    })
}
