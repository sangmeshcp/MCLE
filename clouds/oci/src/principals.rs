//! Instance principal material (IMDS leaf certificate and key) and security tokens.

use mcle_sdk::Host;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    PKCS_RSA_SHA256,
};
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use rsa::{Generate, PrivateKey};
use serde_json::{json, Value};
use std::sync::OnceLock;

pub const INSTANCE_ID: &str = "ocid1.instance.oc1.iad.mcle";
pub const COMPARTMENT_ID: &str = "ocid1.compartment.oc1..mcle";
pub const TOKEN_LIFETIME_SECS: i64 = 1200;

pub struct InstanceIdentity {
    pub cert_pem: String,
    pub key_pem: String,
    pub intermediate_pem: String,
}

fn rsa_key() -> Result<KeyPair, String> {
    let pem = PrivateKey::generate()
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| e.to_string())?;
    KeyPair::from_pem_and_sign_algo(&pem, &PKCS_RSA_SHA256).map_err(|e| e.to_string())
}

fn build(tenancy: &str) -> Result<InstanceIdentity, String> {
    let ca_key = KeyPair::generate().map_err(|e| e.to_string())?;
    let mut ca = CertificateParams::default();
    ca.distinguished_name
        .push(DnType::CommonName, "MCLE OCI Instance Intermediate");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca.self_signed(&ca_key).map_err(|e| e.to_string())?;
    let issuer = Issuer::new(ca, ca_key);

    let key = rsa_key()?;
    let mut leaf = CertificateParams::default();
    // The SDK reads the tenancy from the subject's `opc-tenant:` attribute.
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, INSTANCE_ID);
    dn.push(
        DnType::OrganizationalUnitName,
        format!("opc-instance:{INSTANCE_ID}"),
    );
    dn.push(
        DnType::OrganizationalUnitName,
        format!("opc-compartment:{COMPARTMENT_ID}"),
    );
    dn.push(
        DnType::OrganizationalUnitName,
        format!("opc-tenant:{tenancy}"),
    );
    leaf.distinguished_name = dn;
    let cert = leaf.signed_by(&key, &issuer).map_err(|e| e.to_string())?;
    Ok(InstanceIdentity {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
        intermediate_pem: ca_cert.pem(),
    })
}

/// The instance's certificate and RSA key, generated on first use (RSA keygen is slow,
/// so this stays off the startup path).
pub fn instance_identity(tenancy: &str) -> Result<&'static InstanceIdentity, String> {
    static ID: OnceLock<Result<InstanceIdentity, String>> = OnceLock::new();
    ID.get_or_init(|| build(tenancy))
        .as_ref()
        .map_err(Clone::clone)
}

/// A security token (`ST$<token>` key id) for `subject`. `ptype` is `instance`,
/// `resource` or `user`; `public_key` is the session key the caller will sign with.
pub fn security_token(
    host: &Host,
    tenancy: &str,
    subject: &str,
    ptype: &str,
    public_key: &str,
) -> String {
    let iat = host.clock.now().unix_timestamp();
    mcle_identity::issue_unsigned_jwt(&json!({
        "sub": subject,
        "iss": "authService.oracle.com",
        "aud": "oci",
        "ptype": ptype,
        "ttype": "x509",
        "tenant": tenancy,
        "opc-tenant": tenancy,
        "opc-compartment": COMPARTMENT_ID,
        "opc-instance": if ptype == "instance" { Value::from(subject) } else { Value::Null },
        "jwk": public_key,
        "iat": iat,
        "exp": iat + TOKEN_LIFETIME_SECS,
        "jti": uuid::Uuid::new_v4().to_string(),
    }))
}

/// Principal fields from a security token: `(subject, tenancy, principal type)`.
pub fn from_security_token(token: &str) -> Option<(String, String, String)> {
    let c = mcle_identity::jwt_claims(token)?;
    let s = |k: &str| c.get(k).and_then(Value::as_str).map(str::to_string);
    let tenancy = s("tenant")
        .or_else(|| s("res_tenant"))
        .or_else(|| s("opc-tenant"))?;
    let ptype = s("ptype").unwrap_or_else(|| "resource".into());
    Some((s("sub")?, tenancy, ptype))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn instance_certificate_carries_tenancy() {
        let id = instance_identity("ocid1.tenancy.oc1..t").unwrap();
        assert!(id.key_pem.contains("BEGIN PRIVATE KEY"));
        let der = rustls_pemfile_der(&id.cert_pem);
        assert!(der
            .windows(b"opc-tenant:ocid1.tenancy.oc1..t".len())
            .any(|w| w == b"opc-tenant:ocid1.tenancy.oc1..t"));
    }

    fn rustls_pemfile_der(pem: &str) -> Vec<u8> {
        use base64::Engine;
        let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap()
    }
}
