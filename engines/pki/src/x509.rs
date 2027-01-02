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
const SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1d, 0x0e];
const AUTHORITY_KEY_ID: &[u8] = &[0x55, 0x1d, 0x23];
const KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const EXTENDED_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];

const RSA_SHA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01];
const ECDSA_SHA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03];
const RSA_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const EC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyType {
    Rsa,
    P256,
    P384,
}

/// One value of a distinguished name: the attribute's DER object identifier, the tag of its
/// string type and its text.
pub struct Attribute {
    pub oid: Vec<u8>,
    pub tag: u8,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AltName {
    Dns(String),
    Email(String),
    Uri(String),
    Ip(Vec<u8>),
}

pub struct PublicKey {
    pub kind: KeyType,
    /// The bits of the subject public key.
    pub bits: Vec<u8>,
    /// The whole DER `SubjectPublicKeyInfo`.
    pub spki: Vec<u8>,
}

impl PublicKey {
    /// The size of the modulus or of the curve's field, in bits.
    pub fn size_bits(&self) -> usize {
        match self.kind {
            KeyType::P256 => 256,
            KeyType::P384 => 384,
            KeyType::Rsa => read(&self.bits)
                .and_then(|(key, _)| members(&key, SEQUENCE))
                .and_then(|parts| {
                    let n = parts.first()?.content;
                    let n = n.strip_prefix(&[0]).unwrap_or(n);
                    Some(n.len() * 8)
                })
                .unwrap_or(0),
        }
    }
}

/// What was signed, and how.
struct Signed {
    body: Vec<u8>,
    algorithm: Vec<u8>,
    signature: Vec<u8>,
}

pub struct Request {
    pub subject: Vec<Attribute>,
    pub key: PublicKey,
    pub alternative_names: Vec<AltName>,
    /// The basic constraints asked for: whether it is an authority, and its path length.
    pub basic_constraints: Option<(bool, Option<u8>)>,
    /// The key usage bits asked for, numbered as RFC 5280 numbers them.
    pub key_usage: Vec<usize>,
    /// The identifiers (DER content) of the extended key usages asked for.
    pub extended_key_usage: Vec<Vec<u8>>,
    /// The identifiers (DER content) of the other extensions the request asks for.
    pub other_extensions: Vec<Vec<u8>>,
}

pub struct Certificate {
    pub serial: Vec<u8>,
    pub subject: Vec<Attribute>,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
    pub key: PublicKey,
    /// Whether it is a certificate authority, and how many may follow it.
    pub authority: Option<Option<u8>>,
    pub subject_key_id: Option<Vec<u8>>,
    pub authority_key_id: Option<Vec<u8>>,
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
pub fn blocks(pem: &str, labels: &[&str]) -> Option<Vec<Vec<u8>>> {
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
        spki: e.whole.to_vec(),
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

/// The positions set in a `BIT STRING`, the first bit being 0.
fn set_bits(value: &[u8]) -> Option<Vec<usize>> {
    let (element, _) = read(value)?;
    let bytes = (element.tag == BIT_STRING).then(|| element.content.get(1..))??;
    Some(
        (0..bytes.len() * 8)
            .filter(|i| bytes[i / 8] & (0x80 >> (i % 8)) != 0)
            .collect(),
    )
}

/// Whether a basic constraints value names an authority, and its path length.
fn is_authority(value: &[u8]) -> Option<(bool, Option<u8>)> {
    let (list, _) = read(value)?;
    let parts = members(&list, SEQUENCE)?;
    let authority = parts.first().is_some_and(|c| c.content != [0]);
    let path = parts.get(1).and_then(|p| p.content.last().copied());
    Some((authority, path))
}

/// A `SubjectPublicKeyInfo` of a key MCLE reads.
pub fn subject_public_key(der: &[u8]) -> Option<PublicKey> {
    let (element, rest) = read(der)?;
    rest.is_empty().then(|| public_key(&element))?
}

/// A signing request whose signature its own key made.
pub fn request(der: &[u8]) -> Option<Request> {
    let (signature, info) = signed(der)?;
    let [_version, subject, key, rest @ ..] = info.as_slice() else {
        return None;
    };
    let key = public_key(key)?;
    if !verify(&signature, &key) {
        return None;
    }
    let mut names = Vec::new();
    let mut other = Vec::new();
    let mut basic_constraints = None;
    let mut key_usage = Vec::new();
    let mut extended_key_usage = Vec::new();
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
                } else if id == BASIC_CONSTRAINTS {
                    basic_constraints = Some(is_authority(value)?);
                } else if id == KEY_USAGE {
                    key_usage = set_bits(value)?;
                } else if id == EXTENDED_KEY_USAGE {
                    let (list, _) = read(value)?;
                    extended_key_usage = members(&list, SEQUENCE)?
                        .iter()
                        .map(|u| u.content.to_vec())
                        .collect();
                } else {
                    other.push(id.to_vec());
                }
            }
        }
    }
    Some(Request {
        subject: name(subject)?,
        key,
        alternative_names: names,
        basic_constraints,
        key_usage,
        extended_key_usage,
        other_extensions: other,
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
pub fn timestamp(text: &str) -> Option<OffsetDateTime> {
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

pub fn certificate(der: &[u8]) -> Option<Certificate> {
    let (signature, tbs) = signed(der)?;
    // The version is optional.
    let tbs = &tbs[usize::from(tbs.first()?.tag == 0xa0)..];
    let [serial, _, _, validity, subject, key, rest @ ..] = tbs else {
        return None;
    };
    let validity = members(validity, SEQUENCE)?;
    let mut authority = None;
    let mut subject_key_id = None;
    let mut authority_key_id = None;
    for wrapper in rest.iter().filter(|e| e.tag == 0xa3) {
        for (id, value) in extensions(&read(wrapper.content)?.0)? {
            if id == BASIC_CONSTRAINTS {
                let (ca, path) = is_authority(value)?;
                authority = ca.then_some(path);
            } else if id == SUBJECT_KEY_ID {
                subject_key_id = Some(read(value)?.0.content.to_vec());
            } else if id == AUTHORITY_KEY_ID {
                let (list, _) = read(value)?;
                authority_key_id = members(&list, SEQUENCE)?
                    .iter()
                    .find(|e| e.tag == 0x80)
                    .map(|e| e.content.to_vec());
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
        subject_key_id,
        authority_key_id,
        signed: signature,
    })
}
