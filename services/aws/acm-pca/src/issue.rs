//! Keys, names and certificates: what an authority signs with rcgen.

use crate::{invalid_args, malformed};
use mcle_engine_kms::{KeySpec, KmsEngine};
use mcle_engine_pki::x509::{self, Attribute, KeyType};
use mcle_engine_pki::PkiError;
pub(crate) use mcle_engine_pki::Signer;
use mcle_sdk::CloudError;
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyUsagePurpose,
    SerialNumber, SignatureAlgorithm,
};
use serde_json::Value;
use time::OffsetDateTime;

/// Subject members, the attribute each becomes (DER of its identifier) and whether its value is
/// a `PrintableString`, in the order they are written.
const SUBJECT: [(&str, &[u8], bool); 14] = [
    ("Country", &[0x55, 4, 6], true),
    ("State", &[0x55, 4, 8], false),
    ("Locality", &[0x55, 4, 7], false),
    ("Organization", &[0x55, 4, 10], false),
    ("OrganizationalUnit", &[0x55, 4, 11], false),
    ("CommonName", &[0x55, 4, 3], false),
    ("SerialNumber", &[0x55, 4, 5], true),
    ("Surname", &[0x55, 4, 4], false),
    ("GivenName", &[0x55, 4, 42], false),
    ("Title", &[0x55, 4, 12], false),
    ("Initials", &[0x55, 4, 43], false),
    ("GenerationQualifier", &[0x55, 4, 44], false),
    ("DistinguishedNameQualifier", &[0x55, 4, 46], true),
    ("Pseudonym", &[0x55, 4, 65], false),
];

fn failed(e: PkiError) -> CloudError {
    match e {
        PkiError::Name(m) => invalid_args(m),
        PkiError::AltName(m) => malformed(m),
        PkiError::Internal(m) => CloudError::internal(m),
    }
}

/// `(the KMS key spec, the key type)` of a `KeyAlgorithm`.
pub(crate) fn key_algorithm(name: &str) -> Result<(KeySpec, KeyType), CloudError> {
    Ok(match name {
        "RSA_2048" => (KeySpec::Rsa(2048), KeyType::Rsa),
        "RSA_3072" => (KeySpec::Rsa(3072), KeyType::Rsa),
        "RSA_4096" => (KeySpec::Rsa(4096), KeyType::Rsa),
        "EC_prime256v1" => (KeySpec::EcP256, KeyType::P256),
        "EC_secp384r1" => (KeySpec::EcP384, KeyType::P384),
        other => {
            return Err(invalid_args(format!(
                "MCLE does not make {other} keys: use RSA_2048, RSA_3072, RSA_4096, \
                 EC_prime256v1 or EC_secp384r1"
            )))
        }
    })
}

/// The signature a key of `key` makes for a `SigningAlgorithm`.
pub(crate) fn signature(
    name: &str,
    key: KeyType,
) -> Result<&'static SignatureAlgorithm, CloudError> {
    Ok(match (name, key) {
        ("SHA256WITHRSA", KeyType::Rsa) => &rcgen::PKCS_RSA_SHA256,
        ("SHA384WITHRSA", KeyType::Rsa) => &rcgen::PKCS_RSA_SHA384,
        ("SHA512WITHRSA", KeyType::Rsa) => &rcgen::PKCS_RSA_SHA512,
        ("SHA256WITHECDSA", KeyType::P256) => &rcgen::PKCS_ECDSA_P256_SHA256,
        ("SHA384WITHECDSA", KeyType::P384) => &rcgen::PKCS_ECDSA_P384_SHA384,
        _ => {
            return Err(invalid_args(format!(
                "MCLE cannot sign with {name} and this authority's key"
            )))
        }
    })
}

/// A new private key as PKCS#8 PEM.
pub(crate) fn new_key(kms: &KmsEngine, spec: KeySpec) -> Result<String, CloudError> {
    mcle_engine_pki::new_key(kms, spec).map_err(failed)
}

/// The distinguished name of a `Subject`.
pub(crate) fn subject_attributes(subject: &Value) -> Result<Vec<Attribute>, CloudError> {
    let Some(members) = subject.as_object().filter(|m| !m.is_empty()) else {
        return Err(invalid_args("The Subject is required"));
    };
    if let Some(unknown) = members
        .keys()
        .find(|k| !SUBJECT.iter().any(|(m, _, _)| m == k))
    {
        return Err(invalid_args(format!(
            "MCLE does not write the subject member {unknown}"
        )));
    }
    let mut out = Vec::new();
    for (member, oid, printable) in SUBJECT {
        if let Some(value) = subject[member].as_str().filter(|v| !v.is_empty()) {
            if value.len() > 128 || (member == "Country" && value.len() != 2) {
                return Err(invalid_args(format!("Invalid {member}")));
            }
            out.push(Attribute {
                oid: oid.to_vec(),
                tag: if printable { 0x13 } else { 0x0c },
                value: value.to_string(),
            });
        }
    }
    Ok(out)
}

/// What a template makes of a certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Template {
    Root,
    Subordinate(u8),
    EndEntity,
    ServerAuth,
    ClientAuth,
    CodeSigning,
    OcspSigning,
}

impl Template {
    pub fn parse(arn: &str) -> Result<Template, CloudError> {
        let name = match arn {
            "" => "EndEntityCertificate/V1",
            arn => arn
                .strip_prefix("arn:aws:acm-pca:::template/")
                .ok_or_else(|| invalid_args(format!("Invalid TemplateArn {arn}")))?,
        };
        Ok(match name {
            "RootCACertificate/V1" => Template::Root,
            "SubordinateCACertificate_PathLen0/V1" => Template::Subordinate(0),
            "SubordinateCACertificate_PathLen1/V1" => Template::Subordinate(1),
            "SubordinateCACertificate_PathLen2/V1" => Template::Subordinate(2),
            "SubordinateCACertificate_PathLen3/V1" => Template::Subordinate(3),
            "EndEntityCertificate/V1" => Template::EndEntity,
            "EndEntityServerAuthCertificate/V1" => Template::ServerAuth,
            "EndEntityClientAuthCertificate/V1" => Template::ClientAuth,
            "CodeSigningCertificate/V1" => Template::CodeSigning,
            "OCSPSigningCertificate/V1" => Template::OcspSigning,
            other => {
                return Err(invalid_args(format!(
                    "MCLE does not have the template {other}"
                )))
            }
        })
    }

    fn apply(self, p: &mut CertificateParams) {
        use ExtendedKeyUsagePurpose as Eku;
        use KeyUsagePurpose as Ku;
        let authority = vec![Ku::DigitalSignature, Ku::KeyCertSign, Ku::CrlSign];
        let both = vec![Ku::DigitalSignature, Ku::KeyEncipherment];
        let (is_ca, usages, extended) = match self {
            Template::Root => (IsCa::Ca(BasicConstraints::Unconstrained), authority, vec![]),
            Template::Subordinate(n) => (
                IsCa::Ca(BasicConstraints::Constrained(n)),
                authority,
                vec![],
            ),
            Template::EndEntity => (
                IsCa::ExplicitNoCa,
                both,
                vec![Eku::ServerAuth, Eku::ClientAuth],
            ),
            Template::ServerAuth => (IsCa::ExplicitNoCa, both, vec![Eku::ServerAuth]),
            Template::ClientAuth => (
                IsCa::ExplicitNoCa,
                vec![Ku::DigitalSignature],
                vec![Eku::ClientAuth],
            ),
            Template::CodeSigning => (
                IsCa::ExplicitNoCa,
                vec![Ku::DigitalSignature],
                vec![Eku::CodeSigning],
            ),
            Template::OcspSigning => (
                IsCa::ExplicitNoCa,
                vec![Ku::DigitalSignature],
                vec![Eku::OcspSigning],
            ),
        };
        p.is_ca = is_ca;
        p.key_usages = usages;
        p.extended_key_usages = extended;
    }
}

pub(crate) struct Order<'a> {
    pub request: &'a x509::Request,
    pub template: Template,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
    pub serial: &'a [u8],
}

/// The PEM certificate of `order`.
pub(crate) fn issue(order: &Order, signer: &Signer) -> Result<String, CloudError> {
    let mut p = CertificateParams::default();
    p.not_before = order.not_before;
    p.not_after = order.not_after;
    p.serial_number = Some(SerialNumber::from(order.serial.to_vec()));
    order.template.apply(&mut p);
    p.use_authority_key_identifier_extension = order.template != Template::Root;
    let request = order.request;
    mcle_engine_pki::issue(
        p,
        &request.subject,
        &request.alternative_names,
        &request.key,
        signer,
    )
    .map_err(failed)
}

/// A signing request for an authority's key and name.
pub(crate) fn signing_request(
    subject: &[Attribute],
    key_pem: &str,
    algorithm: &'static SignatureAlgorithm,
) -> Result<String, CloudError> {
    mcle_engine_pki::signing_request(
        CertificateParams::default(),
        subject,
        &[],
        key_pem,
        algorithm,
    )
    .map_err(failed)
}
