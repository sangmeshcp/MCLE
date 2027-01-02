//! Reading certificate signing requests and certificates, and checking their signatures.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use ring::signature::{self, VerificationAlgorithm};
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const OID: u8 = 0x06;
const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;

const EXTENSION_REQUEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x0e];
const SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];

const RSA_SHA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01];
const ECDSA_SHA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03];
const RSA_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const EC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyType {
    Rsa,
    P256,
    P384,
}

/// One value of a distinguished name: the attribute's DER object identifier, the tag of its
/// string type and its text.
pub(crate) struct Attribute {
    pub oid: Vec<u8>,
    pub tag: u8,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AltName {
    Dns(String),
    Email(String),
    Uri(String),
    Ip(Vec<u8>),
}

pub(crate) struct PublicKey {
    pub kind: KeyType,
    /// The bits of the subject public key.
    pub bits: Vec<u8>,
}

/// What was signed, and how.
struct Signed {
    body: Vec<u8>,
    algorithm: Vec<u8>,
    signature: Vec<u8>,
}

pub(crate) struct Request {
    pub subject: Vec<Attribute>,
    pub key: PublicKey,
    pub alternative_names: Vec<AltName>,
}

pub(crate) struct Certificate {
    pub serial: Vec<u8>,
    pub subject: Vec<Attribute>,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
    pub key: PublicKey,
    /// Whether it is a certificate authority, and how many may follow it.
    pub authority: Option<Option<u8>>,
    signed: Signed,
}

impl Certificate {
    /// Whether `issuer`'s key made this certificate's signature.
    pub fn signed_by(&self, issuer: &PublicKey) -> bool {
        verify(&self.signed, issuer)
    }
}

/// The DER of each PEM block whose label is one of `labels`; `None` if a body is not base64 or
/// there is other text.
pub(crate) fn blocks(pem: &str, labels: &[&str]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut body: Option<String> = None;
    for line in pem.lines().map(str::trim) {
        let marker = |start: &str| {
            line.strip_prefix(start)
                .and_then(|l| l.strip_suffix("-----"))
                .is_some_and(|l| labels.contains(&l))
        };
        match &mut body {
            None if marker("-----BEGIN ") => body = Some(String::new()),
            None if line.is_empty() => {}
            None => return None,
            Some(b) if marker("-----END ") => {
                out.push(STANDARD.decode(b.as_bytes()).ok()?);
                body = None;
            }
            Some(b) => b.push_str(line),
        }
    }
    body.is_none().then_some(out)
}

struct Element<'a> {
    tag: u8,
    content: &'a [u8],
    whole: &'a [u8],
}

fn read(input: &[u8]) -> Option<(Element<'_>, &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 3 || rest.len() < n {
            return None;
        }
        let length = rest[..n]
            .iter()
            .fold(0usize, |a, b| (a << 8) | usize::from(*b));
        (length, &rest[n..])
    };
    if rest.len() < length {
        return None;
    }
    let element = Element {
        tag,
        content: &rest[..length],
        whole: &input[..input.len() - rest.len() + length],
    };
    Some((element, &rest[length..]))
}

fn children(mut input: &[u8]) -> Option<Vec<Element<'_>>> {
    let mut out = Vec::new();
    while !input.is_empty() {
        let (element, rest) = read(input)?;
        out.push(element);
        input = rest;
    }
    Some(out)
}

/// The members of `e`, which has the tag `tag`.
fn members<'a>(e: &Element<'a>, tag: u8) -> Option<Vec<Element<'a>>> {
    (e.tag == tag).then(|| children(e.content))?
}

fn bits(e: &Element) -> Option<Vec<u8>> {
    match (e.tag, e.content.split_first()?) {
        (BIT_STRING, (0, rest)) => Some(rest.to_vec()),
        _ => None,
    }
}

fn name(e: &Element) -> Option<Vec<Attribute>> {
    let mut out = Vec::new();
    for rdn in members(e, SEQUENCE)? {
        for pair in members(&rdn, SET)? {
            let pair = members(&pair, SEQUENCE)?;
            let [oid, value] = pair.as_slice() else {
                return None;
            };
            out.push(Attribute {
                oid: (oid.tag == OID).then(|| oid.content.to_vec())?,
                tag: value.tag,
                value: String::from_utf8(value.content.to_vec()).ok()?,
            });
        }
    }
    Some(out)
}

fn public_key(e: &Element) -> Option<PublicKey> {
    let parts = members(e, SEQUENCE)?;
    let [algorithm, key] = parts.as_slice() else {
        return None;
    };
    let algorithm = members(algorithm, SEQUENCE)?;
    let kind = match algorithm.first()?.content {
        RSA_KEY => KeyType::Rsa,
        EC_KEY => match algorithm.get(1)?.content {
            P256 => KeyType::P256,
            P384 => KeyType::P384,
            _ => return None,
        },
        _ => return None,
    };
    Some(PublicKey {
        kind,
        bits: bits(key)?,
    })
}

/// `SEQUENCE { body, signatureAlgorithm, signature }`.
fn signed(der: &[u8]) -> Option<(Signed, Vec<Element<'_>>)> {
    let (outer, rest) = read(der)?;
    let parts = members(&outer, SEQUENCE)?;
    let [body, algorithm, signature] = parts.as_slice() else {
        return None;
    };
    if !rest.is_empty() {
        return None;
    }
    let out = Signed {
        body: body.whole.to_vec(),
        algorithm: members(algorithm, SEQUENCE)?.first()?.content.to_vec(),
        signature: bits(signature)?,
    };
    Some((out, members(body, SEQUENCE)?))
}

fn verify(signed: &Signed, key: &PublicKey) -> bool {
    let (family, digest) = signed.algorithm.split_at(signed.algorithm.len().max(1) - 1);
    // The RSA arcs are 11, 12 and 13, the ECDSA arcs 2 and 3, for SHA-256, -384 and -512.
    let algorithm: &dyn VerificationAlgorithm = match (key.kind, family, digest) {
        (KeyType::Rsa, RSA_SHA, [11]) => &signature::RSA_PKCS1_2048_8192_SHA256,
        (KeyType::Rsa, RSA_SHA, [12]) => &signature::RSA_PKCS1_2048_8192_SHA384,
        (KeyType::Rsa, RSA_SHA, [13]) => &signature::RSA_PKCS1_2048_8192_SHA512,
        (KeyType::P256, ECDSA_SHA, [2]) => &signature::ECDSA_P256_SHA256_ASN1,
        (KeyType::P256, ECDSA_SHA, [3]) => &signature::ECDSA_P256_SHA384_ASN1,
        (KeyType::P384, ECDSA_SHA, [2]) => &signature::ECDSA_P384_SHA256_ASN1,
        (KeyType::P384, ECDSA_SHA, [3]) => &signature::ECDSA_P384_SHA384_ASN1,
        _ => return false,
    };
    signature::UnparsedPublicKey::new(algorithm, &key.bits)
        .verify(&signed.body, &signed.signature)
        .is_ok()
}

fn alternative_names(der: &[u8]) -> Option<Vec<AltName>> {
    let (list, _) = read(der)?;
    members(&list, SEQUENCE)?
        .iter()
        .map(|n| {
            let text = || String::from_utf8(n.content.to_vec()).ok();
            Some(match n.tag {
                0x81 => AltName::Email(text()?),
                0x82 => AltName::Dns(text()?),
                0x86 => AltName::Uri(text()?),
                0x87 => AltName::Ip(n.content.to_vec()),
                _ => return None,
            })
        })
        .collect()
}

/// `(identifier, value)` of each extension of a `SEQUENCE OF Extension`.
fn extensions<'a>(e: &Element<'a>) -> Option<Vec<(&'a [u8], &'a [u8])>> {
    members(e, SEQUENCE)?
        .iter()
        .map(|x| {
            let parts = members(x, SEQUENCE)?;
            let (id, value) = (parts.first()?, parts.last()?);
            (value.tag == OCTET_STRING).then_some((id.content, value.content))
        })
        .collect()
}

/// A signing request whose signature its own key made.
pub(crate) fn request(der: &[u8]) -> Option<Request> {
    let (signature, info) = signed(der)?;
    let [_version, subject, key, rest @ ..] = info.as_slice() else {
        return None;
    };
    let key = public_key(key)?;
    if !verify(&signature, &key) {
        return None;
    }
    let mut names = Vec::new();
    if let Some(attributes) = rest.first().filter(|a| a.tag == 0xa0) {
        for attribute in children(attributes.content)? {
            let parts = members(&attribute, SEQUENCE)?;
            let [id, values] = parts.as_slice() else {
                return None;
            };
            if id.content != EXTENSION_REQUEST {
                continue;
            }
            for (id, value) in extensions(members(values, SET)?.first()?)? {
                if id == SUBJECT_ALT_NAME {
                    names = alternative_names(value)?;
                }
            }
        }
    }
    Some(Request {
        subject: name(subject)?,
        key,
        alternative_names: names,
    })
}

fn time_of(e: &Element) -> Option<OffsetDateTime> {
    let text = std::str::from_utf8(e.content).ok()?.strip_suffix('Z')?;
    match e.tag {
        // Two-digit years run from 1950 to 2049.
        0x17 => {
            let century = if text.get(..2)? < "50" { "20" } else { "19" };
            timestamp(&format!("{century}{text}"))
        }
        0x18 => timestamp(text),
        _ => None,
    }
}

/// `YYYYMMDDHHMMSS` in UTC.
pub(crate) fn timestamp(text: &str) -> Option<OffsetDateTime> {
    if text.len() != 14 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |from: usize, to: usize| text[from..to].parse::<u16>().ok();
    let date = Date::from_calendar_date(
        i32::from(n(0, 4)?),
        Month::try_from(u8::try_from(n(4, 6)?).ok()?).ok()?,
        u8::try_from(n(6, 8)?).ok()?,
    )
    .ok()?;
    let time = Time::from_hms(
        u8::try_from(n(8, 10)?).ok()?,
        u8::try_from(n(10, 12)?).ok()?,
        u8::try_from(n(12, 14)?).ok()?,
    )
    .ok()?;
    Some(PrimitiveDateTime::new(date, time).assume_utc())
}

pub(crate) fn certificate(der: &[u8]) -> Option<Certificate> {
    let (signature, tbs) = signed(der)?;
    // The version is optional.
    let tbs = &tbs[usize::from(tbs.first()?.tag == 0xa0)..];
    let [serial, _, _, validity, subject, key, rest @ ..] = tbs else {
        return None;
    };
    let validity = members(validity, SEQUENCE)?;
    let mut authority = None;
    for wrapper in rest.iter().filter(|e| e.tag == 0xa3) {
        for (id, value) in extensions(&read(wrapper.content)?.0)? {
            if id == BASIC_CONSTRAINTS {
                let (list, _) = read(value)?;
                let parts = members(&list, SEQUENCE)?;
                if parts.first().is_some_and(|c| c.content != [0]) {
                    let path = parts.get(1).and_then(|p| p.content.last().copied());
                    authority = Some(path);
                }
            }
        }
    }
    Some(Certificate {
        serial: serial.content.to_vec(),
        subject: name(subject)?,
        not_before: time_of(validity.first()?)?,
        not_after: time_of(validity.get(1)?)?,
        key: public_key(key)?,
        authority,
        signed: signature,
    })
}
