//! Keys and X.509 certificates, issued with the KMS engine's key pairs.

use crate::x509;
use mcle_cloud_oci::ocid;
use mcle_engine_kms::{KeySpec, KmsEngine};
use mcle_sdk::CloudError;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, SanType, SerialNumber,
};
use rsa::pkcs1::DecodeRsaPrivateKey as _;
use rsa::pkcs8::{EncodePrivateKey as _, LineEnding};
use serde_json::Value;
use time::OffsetDateTime;

/// Subject members and the attribute each becomes, in the order they are written.
const SUBJECT: [(&str, &[u64]); 17] = [
    ("country", &[2, 5, 4, 6]),
    ("stateOrProvinceName", &[2, 5, 4, 8]),
    ("localityName", &[2, 5, 4, 7]),
    ("street", &[2, 5, 4, 9]),
    ("organization", &[2, 5, 4, 10]),
    ("organizationalUnit", &[2, 5, 4, 11]),
    ("commonName", &[2, 5, 4, 3]),
    ("serialNumber", &[2, 5, 4, 5]),
    ("surname", &[2, 5, 4, 4]),
    ("givenName", &[2, 5, 4, 42]),
    ("title", &[2, 5, 4, 12]),
    ("initials", &[2, 5, 4, 43]),
    ("generationQualifier", &[2, 5, 4, 44]),
    ("distinguishedNameQualifier", &[2, 5, 4, 46]),
    ("pseudonym", &[2, 5, 4, 65]),
    ("userId", &[0, 9, 2342, 19200300, 100, 1, 1]),
    ("domainComponent", &[0, 9, 2342, 19200300, 100, 1, 25]),
];

fn crypto(e: impl std::fmt::Display) -> CloudError {
    CloudError::internal(e.to_string())
}

pub fn key_spec(key_algorithm: &str) -> Result<KeySpec, CloudError> {
    Ok(match key_algorithm {
        "RSA2048" => KeySpec::Rsa(2048),
        "RSA4096" => KeySpec::Rsa(4096),
        "ECDSA_P256" => KeySpec::EcP256,
        "ECDSA_P384" => KeySpec::EcP384,
        other => return Err(ocid::invalid(format!("Unknown key algorithm {other}"))),
    })
}

/// The key a certificate authority needs to sign with `signature`.
pub fn authority_key(signature: &str) -> Result<&'static str, CloudError> {
    Ok(match signature {
        "SHA256_WITH_RSA" | "SHA384_WITH_RSA" | "SHA512_WITH_RSA" => "RSA2048",
        "SHA256_WITH_ECDSA" => "ECDSA_P256",
        "SHA384_WITH_ECDSA" => "ECDSA_P384",
        other => {
            return Err(ocid::invalid(format!(
                "MCLE cannot sign with {other}: use SHA256, SHA384 or SHA512 with RSA, or SHA256 \
                 or SHA384 with ECDSA"
            )))
        }
    })
}

/// Whether a key of `key_algorithm` signs with `signature`.
pub fn signs(key_algorithm: &str, signature: &str) -> bool {
    match authority_key(signature) {
        Ok(needed) if needed.starts_with("RSA") => key_algorithm.starts_with("RSA"),
        Ok(needed) => key_algorithm == needed,
        Err(_) => false,
    }
}

pub fn new_key(kms: &KmsEngine, key_algorithm: &str) -> Result<String, CloudError> {
    let (der, _) = kms
        .key_pair(key_spec(key_algorithm)?)
        .map_err(|e| CloudError::internal(format!("{e:?}")))?;
    Ok(KeyPair::try_from(der.as_slice())
        .map_err(crypto)?
        .serialize_pem())
}

fn signing_key(pem: &str, signature: &str) -> Result<KeyPair, CloudError> {
    let algorithm = match signature {
        "SHA256_WITH_RSA" => &rcgen::PKCS_RSA_SHA256,
        "SHA384_WITH_RSA" => &rcgen::PKCS_RSA_SHA384,
        "SHA512_WITH_RSA" => &rcgen::PKCS_RSA_SHA512,
        "SHA256_WITH_ECDSA" => &rcgen::PKCS_ECDSA_P256_SHA256,
        "SHA384_WITH_ECDSA" => &rcgen::PKCS_ECDSA_P384_SHA384,
        other => return Err(ocid::invalid(format!("MCLE cannot sign with {other}"))),
    };
    KeyPair::from_pem_and_sign_algo(pem, algorithm).map_err(crypto)
}

fn distinguished_name(subject: &Value) -> Result<DistinguishedName, CloudError> {
    if subject["commonName"]
        .as_str()
        .unwrap_or_default()
        .is_empty()
    {
        return Err(ocid::invalid("subject.commonName is required"));
    }
    let mut dn = DistinguishedName::new();
    for (member, oid) in SUBJECT {
        let Some(value) = subject[member].as_str().filter(|v| !v.is_empty()) else {
            continue;
        };
        let kind = match member {
            "country" => DnType::CountryName,
            "stateOrProvinceName" => DnType::StateOrProvinceName,
            "localityName" => DnType::LocalityName,
            "organization" => DnType::OrganizationName,
            "organizationalUnit" => DnType::OrganizationalUnitName,
            "commonName" => DnType::CommonName,
            _ => DnType::CustomDnType(oid.to_vec()),
        };
        dn.push(kind, value);
    }
    Ok(dn)
}

/// The subject members of an imported certificate's subject.
pub fn subject_of(names: &[(Vec<u8>, String)]) -> Value {
    let mut out = serde_json::Map::new();
    for (member, oid) in SUBJECT {
        // DER of the object identifier's content.
        let mut der = vec![(oid[0] * 40 + oid[1]) as u8];
        for arc in &oid[2..] {
            let mut bytes = vec![(arc & 0x7f) as u8];
            let mut rest = arc >> 7;
            while rest > 0 {
                bytes.push(0x80 | (rest & 0x7f) as u8);
                rest >>= 7;
            }
            der.extend(bytes.into_iter().rev());
        }
        if let Some((_, v)) = names.iter().find(|(o, _)| *o == der) {
            out.insert(member.into(), Value::String(v.clone()));
        }
    }
    Value::Object(out)
}

pub struct Profile<'a> {
    pub subject: &'a Value,
    /// `[{"type": "DNS"|"IP", "value": …}]`.
    pub alternative_names: &'a Value,
    /// `None` for a certificate authority.
    pub leaf: Option<&'a str>,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
    pub serial: &'a [u8],
}

/// The authority that signs: its subject, key and signature algorithm.
pub struct Signer<'a> {
    pub subject: &'a Value,
    pub key_pem: &'a str,
    pub signature: &'a str,
}

fn authority_usages() -> Vec<KeyUsagePurpose> {
    vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ]
}

fn parameters(profile: &Profile) -> Result<CertificateParams, CloudError> {
    let mut p = CertificateParams::default();
    p.distinguished_name = distinguished_name(profile.subject)?;
    p.not_before = profile.not_before;
    p.not_after = profile.not_after;
    p.serial_number = Some(SerialNumber::from(profile.serial.to_vec()));
    for name in profile.alternative_names.as_array().into_iter().flatten() {
        let value = name["value"].as_str().unwrap_or_default();
        let bad = || ocid::invalid(format!("Invalid subject alternative name {value:?}"));
        p.subject_alt_names.push(match name["type"].as_str() {
            Some("DNS") if !value.is_empty() => {
                SanType::DnsName(value.to_string().try_into().map_err(|_| bad())?)
            }
            Some("IP") => SanType::IpAddress(value.parse().map_err(|_| bad())?),
            _ => return Err(bad()),
        });
    }
    let Some(kind) = profile.leaf else {
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p.key_usages = authority_usages();
        return Ok(p);
    };
    let server = ExtendedKeyUsagePurpose::ServerAuth;
    let client = ExtendedKeyUsagePurpose::ClientAuth;
    p.extended_key_usages = match kind {
        "TLS_SERVER_OR_CLIENT" => vec![server, client],
        "TLS_SERVER" => vec![server],
        "TLS_CLIENT" => vec![client],
        "TLS_CODE_SIGN" => vec![ExtendedKeyUsagePurpose::CodeSigning],
        other => return Err(ocid::invalid(format!("Unknown profile type {other}"))),
    };
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    if kind != "TLS_CODE_SIGN" {
        p.key_usages.push(KeyUsagePurpose::KeyEncipherment);
    }
    Ok(p)
}

/// The PEM certificate for `key_pem`, signed by `signer`, or by itself without one.
pub fn issue(
    profile: &Profile,
    key_pem: &str,
    own_signature: &str,
    signer: Option<&Signer>,
) -> Result<String, CloudError> {
    let mut params = parameters(profile)?;
    let Some(signer) = signer else {
        let key = signing_key(key_pem, own_signature)?;
        return Ok(params.self_signed(&key).map_err(crypto)?.pem());
    };
    params.use_authority_key_identifier_extension = true;
    let mut authority = CertificateParams::default();
    authority.distinguished_name = distinguished_name(signer.subject)?;
    authority.key_usages = authority_usages();
    let issuer = Issuer::new(authority, signing_key(signer.key_pem, signer.signature)?);
    let key = KeyPair::from_pem(key_pem).map_err(crypto)?;
    Ok(params.signed_by(&key, &issuer).map_err(crypto)?.pem())
}

/// An imported private key as PKCS#8 PEM, if it is the key of `certificate`.
pub fn imported_key(pem: &str, certificate: &x509::Parsed) -> Result<String, CloudError> {
    let bad = |why: &str| ocid::invalid(format!("The private key {why}"));
    if pem.contains("ENCRYPTED") {
        return Err(bad("is encrypted, which MCLE does not support"));
    }
    let pem = if pem.contains("BEGIN RSA PRIVATE KEY") {
        rsa::PrivateKey::from_pkcs1_pem(pem.trim())
            .ok()
            .and_then(|k| k.to_pkcs8_pem(LineEnding::LF).ok())
            .map(|k| k.to_string())
            .ok_or_else(|| bad("cannot be read"))?
    } else {
        pem.to_string()
    };
    let key = KeyPair::from_pem(&pem).map_err(|_| bad("cannot be read"))?;
    if rcgen::PublicKeyData::der_bytes(&key) != certificate.public_key {
        return Err(bad("does not belong to the certificate"));
    }
    Ok(key.serialize_pem())
}

/// The key and signature algorithm names of an imported certificate.
pub fn algorithms(certificate: &x509::Parsed) -> (&'static str, &'static str) {
    let key = match certificate.public_key.len() {
        65 => "ECDSA_P256",
        97 => "ECDSA_P384",
        n if n > 400 => "RSA4096",
        _ => "RSA2048",
    };
    // The last arc of the signature's object identifier.
    let rsa = certificate.signature.starts_with(&[0x2a, 0x86, 0x48, 0x86]);
    let signature = match (rsa, certificate.signature.last()) {
        (true, Some(12)) => "SHA384_WITH_RSA",
        (true, Some(13)) => "SHA512_WITH_RSA",
        (false, Some(3)) => "SHA384_WITH_ECDSA",
        (false, Some(4)) => "SHA512_WITH_ECDSA",
        (false, _) => "SHA256_WITH_ECDSA",
        _ => "SHA256_WITH_RSA",
    };
    (key, signature)
}
