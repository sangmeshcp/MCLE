//! Reading the parts of an imported certificate that OCI reports.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

pub struct Parsed {
    pub serial: String,
    pub signature: Vec<u8>,
    pub subject: Vec<(Vec<u8>, String)>,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
    /// The bits of the subject public key.
    pub public_key: Vec<u8>,
    pub dns: Vec<String>,
    pub ips: Vec<String>,
}

/// The DER of every `CERTIFICATE` block; `None` if one is not base64.
pub fn certificates(pem: &str) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut body: Option<String> = None;
    for line in pem.lines().map(str::trim) {
        match (line, &mut body) {
            ("-----BEGIN CERTIFICATE-----", None) => body = Some(String::new()),
            ("-----END CERTIFICATE-----", Some(b)) => {
                out.push(STANDARD.decode(b.as_bytes()).ok()?);
                body = None;
            }
            (l, Some(b)) => b.push_str(l),
            _ => {}
        }
    }
    body.is_none().then_some(out)
}

/// The first tag-length-value of `input`: tag, content and what follows.
fn read(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let length = rest[..n]
            .iter()
            .fold(0usize, |a, b| (a << 8) | usize::from(*b));
        (length, &rest[n..])
    };
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

fn children(mut input: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    while let Some((tag, content, rest)) = read(input) {
        out.push((tag, content));
        input = rest;
    }
    out
}

fn time_of(tag: u8, value: &[u8]) -> Option<OffsetDateTime> {
    let s = std::str::from_utf8(value).ok()?.strip_suffix('Z')?;
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (year, rest) = match (tag, s.len()) {
        (0x17, 12) => {
            let y: i32 = s[..2].parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, &s[2..])
        }
        (0x18, 14) => (s[..4].parse().ok()?, &s[4..]),
        _ => return None,
    };
    let n = |i: usize| rest[i..i + 2].parse::<u8>().ok();
    let date = Date::from_calendar_date(year, Month::try_from(n(0)?).ok()?, n(2)?).ok()?;
    let time = Time::from_hms(n(4)?, n(6)?, n(8)?).ok()?;
    Some(PrimitiveDateTime::new(date, time).assume_utc())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse(der: &[u8]) -> Option<Parsed> {
    let (0x30, certificate, _) = read(der)? else {
        return None;
    };
    let parts = children(certificate);
    let [(0x30, tbs), (0x30, algorithm), ..] = parts.as_slice() else {
        return None;
    };
    let mut fields = children(tbs);
    if fields.first()?.0 == 0xa0 {
        fields.remove(0);
    }
    let [(0x02, serial), _, _, (0x30, validity), (0x30, subject), (0x30, spki), ..] =
        fields.as_slice()
    else {
        return None;
    };
    let times = children(validity);
    let [(t0, before), (t1, after)] = times.as_slice() else {
        return None;
    };
    let key = children(spki);
    let (0x03, bits) = key.get(1)? else {
        return None;
    };
    let mut names = Vec::new();
    for (_, rdn) in children(subject) {
        for (_, attribute) in children(rdn) {
            let pair = children(attribute);
            if let [(0x06, oid), (_, value)] = pair.as_slice() {
                names.push((oid.to_vec(), String::from_utf8_lossy(value).into_owned()));
            }
        }
    }
    let (mut dns, mut ips) = (Vec::new(), Vec::new());
    for (_, extensions) in fields.iter().filter(|f| f.0 == 0xa3) {
        for (_, list) in children(extensions) {
            for (_, extension) in children(list) {
                let pieces = children(extension);
                // 2.5.29.17, the subject alternative names.
                if pieces.first() != Some(&(0x06, &[0x55, 0x1d, 0x11][..])) {
                    continue;
                }
                let Some((_, value)) = pieces.last() else {
                    continue;
                };
                for (_, alternative) in children(value) {
                    for (tag, name) in children(alternative) {
                        match tag {
                            0x82 => dns.push(String::from_utf8_lossy(name).into_owned()),
                            0x87 => {
                                if let Ok(v4) = <[u8; 4]>::try_from(name) {
                                    ips.push(std::net::Ipv4Addr::from(v4).to_string());
                                } else if let Ok(v6) = <[u8; 16]>::try_from(name) {
                                    ips.push(std::net::Ipv6Addr::from(v6).to_string());
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    Some(Parsed {
        serial: hex(serial),
        signature: children(algorithm).first()?.1.to_vec(),
        subject: names,
        not_before: time_of(*t0, before)?,
        not_after: time_of(*t1, after)?,
        public_key: bits.get(1..)?.to_vec(),
        dns,
        ips,
    })
}
