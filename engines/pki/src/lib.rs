#![forbid(unsafe_code)]
//! What a certificate authority does, whichever cloud it belongs to: keys, names, signing
//! requests, certificates and revocation lists, all with real signatures.

pub mod x509;

use mcle_engine_kms::{KeySpec, KmsEngine};
use rcgen::{
    CertificateParams, CertificateRevocationListParams, DistinguishedName, DnType, DnValue, Issuer,
    KeyIdMethod, KeyPair, KeyUsagePurpose, PublicKeyData, RevocationReason, RevokedCertParams,
    SanType, SerialNumber, SignatureAlgorithm,
};
use std::fmt;
use std::net::IpAddr;
use time::OffsetDateTime;
use x509::{AltName, Attribute, KeyType, PublicKey};

#[derive(Debug)]
pub enum PkiError {
    /// A distinguished name that cannot be written.
    Name(String),
    /// A subject alternative name that cannot be written.
    AltName(String),
    Internal(String),
}

impl fmt::Display for PkiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PkiError::Name(m) | PkiError::AltName(m) | PkiError::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for PkiError {}

fn internal(e: impl fmt::Display) -> PkiError {
    PkiError::Internal(e.to_string())
}

/// A new private key as PKCS#8 PEM.
pub fn new_key(kms: &KmsEngine, spec: KeySpec) -> Result<String, PkiError> {
    let (der, _) = kms
        .key_pair(spec)
        .map_err(|e| PkiError::Internal(format!("{e:?}")))?;
    Ok(KeyPair::try_from(der.as_slice())
        .map_err(internal)?
        .serialize_pem())
}

/// The public half of a key made by [`new_key`].
pub fn public_key(key_pem: &str) -> Result<PublicKey, PkiError> {
    let key = KeyPair::from_pem(key_pem).map_err(internal)?;
    x509::subject_public_key(&key.subject_public_key_info())
        .ok_or_else(|| PkiError::Internal("unreadable public key".into()))
}

/// The object identifier arcs of its DER content.
pub fn arcs(der: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut value = 0u64;
    for byte in der {
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            if out.is_empty() {
                let first = (value / 40).min(2);
                out.extend([first, value - first * 40]);
            } else {
                out.push(value);
            }
            value = 0;
        }
    }
    out
}

pub fn distinguished_name(attributes: &[Attribute]) -> Result<DistinguishedName, PkiError> {
    let mut out = DistinguishedName::new();
    for (i, a) in attributes.iter().enumerate() {
        if attributes[..i].iter().any(|b| b.oid == a.oid) {
            return Err(PkiError::Name(
                "MCLE cannot write a subject that repeats an attribute".into(),
            ));
        }
        let kind = match a.oid.as_slice() {
            [0x55, 4, 3] => DnType::CommonName,
            [0x55, 4, 6] => DnType::CountryName,
            [0x55, 4, 7] => DnType::LocalityName,
            [0x55, 4, 8] => DnType::StateOrProvinceName,
            [0x55, 4, 10] => DnType::OrganizationName,
            [0x55, 4, 11] => DnType::OrganizationalUnitName,
            other => DnType::CustomDnType(arcs(other)),
        };
        let bad =
            |_| PkiError::Name("A subject value has characters its type does not allow".into());
        let value = match a.tag {
            0x13 => DnValue::PrintableString(a.value.clone().try_into().map_err(bad)?),
            0x16 => DnValue::Ia5String(a.value.clone().try_into().map_err(bad)?),
            _ => DnValue::Utf8String(a.value.clone()),
        };
        out.push(kind, value);
    }
    Ok(out)
}

fn san(name: &AltName) -> Result<SanType, PkiError> {
    let bad = |_| PkiError::AltName("A subject alternative name is not valid".into());
    Ok(match name {
        AltName::Dns(n) => SanType::DnsName(n.clone().try_into().map_err(bad)?),
        AltName::Email(n) => SanType::Rfc822Name(n.clone().try_into().map_err(bad)?),
        AltName::Uri(n) => SanType::URI(n.clone().try_into().map_err(bad)?),
        AltName::Ip(b) => SanType::IpAddress(
            match b.len() {
                4 => <[u8; 4]>::try_from(b.as_slice()).map(IpAddr::from).ok(),
                16 => <[u8; 16]>::try_from(b.as_slice()).map(IpAddr::from).ok(),
                _ => None,
            }
            .ok_or_else(|| PkiError::AltName("An IP address in the request is not valid".into()))?,
        ),
    })
}

struct Subject<'a> {
    bits: &'a [u8],
    algorithm: &'static SignatureAlgorithm,
}

impl PublicKeyData for Subject<'_> {
    fn der_bytes(&self) -> &[u8] {
        self.bits
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        self.algorithm
    }
}

/// The algorithm rcgen names a public key by.
fn public_algorithm(kind: KeyType) -> &'static SignatureAlgorithm {
    match kind {
        KeyType::Rsa => &rcgen::PKCS_RSA_SHA256,
        KeyType::P256 => &rcgen::PKCS_ECDSA_P256_SHA256,
        KeyType::P384 => &rcgen::PKCS_ECDSA_P384_SHA384,
    }
}

/// The authority that signs: its name, key and signature algorithm. A self-signed certificate
/// names itself.
pub struct Signer<'a> {
    pub subject: &'a [Attribute],
    pub key_pem: &'a str,
    pub algorithm: &'static SignatureAlgorithm,
    /// The subject key identifier of the authority's certificate, which another issuer may
    /// have derived its own way. `None` derives it from the key.
    pub key_id: Option<&'a [u8]>,
}

impl Signer<'_> {
    fn issuer(&self) -> Result<Issuer<'static, KeyPair>, PkiError> {
        let key =
            KeyPair::from_pem_and_sign_algo(self.key_pem, self.algorithm).map_err(internal)?;
        let mut authority = CertificateParams::default();
        authority.distinguished_name = distinguished_name(self.subject)?;
        authority.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        // The authority key identifier of what it signs, matching its certificate's.
        authority.key_identifier_method = match self.key_id {
            Some(id) => KeyIdMethod::PreSpecified(id.to_vec()),
            None => KeyIdMethod::Sha256,
        };
        Ok(Issuer::new(authority, key))
    }
}

/// The PEM certificate for `key`, made from `params` with `subject` and `names` filled in.
pub fn issue(
    mut params: CertificateParams,
    subject: &[Attribute],
    names: &[AltName],
    key: &PublicKey,
    signer: &Signer,
) -> Result<String, PkiError> {
    params.distinguished_name = distinguished_name(subject)?;
    for name in names {
        params.subject_alt_names.push(san(name)?);
    }
    let subject = Subject {
        bits: &key.bits,
        algorithm: public_algorithm(key.kind),
    };
    Ok(params
        .signed_by(&subject, &signer.issuer()?)
        .map_err(internal)?
        .pem())
}

/// A signing request for a key and a name, asking for the key usages and basic constraints
/// `params` holds.
pub fn signing_request(
    mut p: CertificateParams,
    subject: &[Attribute],
    names: &[AltName],
    key_pem: &str,
    algorithm: &'static SignatureAlgorithm,
) -> Result<String, PkiError> {
    let key = KeyPair::from_pem_and_sign_algo(key_pem, algorithm).map_err(internal)?;
    p.distinguished_name = distinguished_name(subject)?;
    for name in names {
        p.subject_alt_names.push(san(name)?);
    }
    p.serialize_request(&key)
        .and_then(|r| r.pem())
        .map_err(internal)
}

/// One entry of a revocation list.
pub struct Revoked<'a> {
    pub serial: &'a [u8],
    pub at: OffsetDateTime,
    /// The RFC 5280 reason code.
    pub reason: u8,
}

/// The PEM revocation list number `number` that `signer` publishes.
pub fn revocation_list(
    signer: &Signer,
    revoked: &[Revoked],
    this_update: OffsetDateTime,
    next_update: OffsetDateTime,
    number: u64,
) -> Result<String, PkiError> {
    let entries = revoked
        .iter()
        .map(|r| RevokedCertParams {
            serial_number: SerialNumber::from(r.serial.to_vec()),
            revocation_time: r.at,
            reason_code: match r.reason {
                1 => Some(RevocationReason::KeyCompromise),
                2 => Some(RevocationReason::CaCompromise),
                3 => Some(RevocationReason::AffiliationChanged),
                4 => Some(RevocationReason::Superseded),
                5 => Some(RevocationReason::CessationOfOperation),
                6 => Some(RevocationReason::CertificateHold),
                9 => Some(RevocationReason::PrivilegeWithdrawn),
                10 => Some(RevocationReason::AaCompromise),
                _ => None,
            },
            invalidity_date: None,
        })
        .collect();
    CertificateRevocationListParams {
        this_update,
        next_update,
        crl_number: SerialNumber::from(number),
        issuing_distribution_point: None,
        revoked_certs: entries,
        key_identifier_method: match signer.key_id {
            Some(id) => KeyIdMethod::PreSpecified(id.to_vec()),
            None => KeyIdMethod::Sha256,
        },
    }
    .signed_by(&signer.issuer()?)
    .and_then(|c| c.pem())
    .map_err(internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{BasicConstraints, IsCa};

    #[test]
    fn what_it_signs_it_can_read_and_verify() {
        let host = mcle_core::build_host(&mcle_core::CoreOptions::default()).unwrap();
        let kms = KmsEngine::new(&host);
        let key = new_key(&kms, KeySpec::EcP256).unwrap();
        let name = [Attribute {
            oid: vec![0x55, 4, 3],
            tag: 0x0c,
            value: "root".into(),
        }];
        let signer = Signer {
            subject: &name,
            key_pem: &key,
            algorithm: &rcgen::PKCS_ECDSA_P256_SHA256,
            key_id: None,
        };
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let public = public_key(&key).unwrap();
        let pem = issue(params.clone(), &name, &[], &public, &signer).unwrap();
        let der = x509::blocks(&pem, &["CERTIFICATE"]).unwrap();
        let certificate = x509::certificate(&der[0]).unwrap();
        assert!(certificate.signed_by(&public));
        assert_eq!(certificate.authority, Some(Some(1)));
        assert_eq!(certificate.key.spki, public.spki);

        let names = [AltName::Dns("a.example.com".into())];
        let csr =
            signing_request(params, &name, &names, &key, &rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let der = x509::blocks(&csr, &["CERTIFICATE REQUEST"]).unwrap();
        let request = x509::request(&der[0]).unwrap();
        assert_eq!(request.alternative_names, names);
        assert_eq!(request.basic_constraints, Some((true, Some(1))));
        assert_eq!(request.key_usage, vec![5]);

        let now = OffsetDateTime::UNIX_EPOCH;
        let revoked = [Revoked {
            serial: &[1, 2, 3],
            at: now,
            reason: 1,
        }];
        let next = now + time::Duration::days(1);
        let list = revocation_list(&signer, &revoked, now, next, 2).unwrap();
        assert!(list.starts_with("-----BEGIN X509 CRL-----"));
    }
}
