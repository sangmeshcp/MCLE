//! Certificates. The emulator signs them with its own authority; no server checks them.

use crate::ca;
use crate::common::{all, conflict, exists, invalid, load, page, save, Req, R};
use crate::Iot;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_engine_kms::{KeySpec, KmsEngine};
use mcle_sdk::CloudError;
use rcgen::{
    CertificateParams, DnType, Issuer, KeyPair, PublicKeyData, SignatureAlgorithm, PKCS_RSA_SHA256,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) const STATUSES: [&str; 3] = ["ACTIVE", "INACTIVE", "REVOKED"];

fn crypto(e: impl std::fmt::Display) -> CloudError {
    CloudError::internal(e.to_string())
}

/// The DER of the first PEM block with `label`.
fn pem_der(pem: &str, labels: &[&str]) -> Option<Vec<u8>> {
    for label in labels {
        let begin = format!("-----BEGIN {label}-----");
        if let Some((_, rest)) = pem.split_once(&begin) {
            let (body, _) = rest.split_once(&format!("-----END {label}-----"))?;
            let text: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            return B64.decode(text).ok();
        }
    }
    None
}

/// The tag, contents and rest of the DER value that `der` begins with.
fn der_value(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = der.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    let mut length = usize::from(first);
    if first & 0x80 != 0 {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 3 || rest.len() < count {
            return None;
        }
        length = rest[..count]
            .iter()
            .fold(0, |n, b| (n << 8) | usize::from(*b));
        rest = &rest[count..];
    }
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

/// The public key of a certificate signing request.
struct RequestKey {
    key: Vec<u8>,
    algorithm: &'static SignatureAlgorithm,
}

impl PublicKeyData for RequestKey {
    fn der_bytes(&self) -> &[u8] {
        &self.key
    }
    fn algorithm(&self) -> &'static SignatureAlgorithm {
        self.algorithm
    }
}

fn request_key(csr: &str) -> R<RequestKey> {
    let bad = || invalid("the certificate signing request cannot be read");
    let der = pem_der(csr, &["CERTIFICATE REQUEST", "NEW CERTIFICATE REQUEST"]).ok_or_else(bad)?;
    let (0x30, request, _) = der_value(&der).ok_or_else(bad)? else {
        return Err(bad());
    };
    let (0x30, info, _) = der_value(request).ok_or_else(bad)? else {
        return Err(bad());
    };
    // version, subject, subjectPublicKeyInfo
    let (_, _, info) = der_value(info).ok_or_else(bad)?;
    let (_, _, info) = der_value(info).ok_or_else(bad)?;
    let (0x30, spki, _) = der_value(info).ok_or_else(bad)? else {
        return Err(bad());
    };
    let (0x30, algorithm, spki) = der_value(spki).ok_or_else(bad)? else {
        return Err(bad());
    };
    let (0x03, bits, _) = der_value(spki).ok_or_else(bad)? else {
        return Err(bad());
    };
    const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    let has = |oid: &[u8]| algorithm.windows(oid.len()).any(|w| w == oid);
    let algorithm = if has(RSA) {
        &PKCS_RSA_SHA256
    } else if has(P256) {
        &rcgen::PKCS_ECDSA_P256_SHA256
    } else {
        return Err(invalid("MCLE signs requests with RSA or P-256 keys only"));
    };
    Ok(RequestKey {
        key: bits.split_first().ok_or_else(bad)?.1.to_vec(),
        algorithm,
    })
}

pub(crate) fn id_of(der: &[u8]) -> String {
    Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Iot {
    /// A certificate for `key`, signed by this instance's authority.
    fn issue(&self, req: &Req, key: &impl PublicKeyData) -> R<(String, String)> {
        let pem = match self.authority.get(&req.ctx.sandbox, "key") {
            Some(k) => k,
            None => {
                let new = KeyPair::generate().map_err(crypto)?.serialize_pem();
                self.authority.put(&req.ctx.sandbox, "key", &new)?;
                new
            }
        };
        let mut authority = CertificateParams::default();
        authority
            .distinguished_name
            .push(DnType::CommonName, "MCLE IoT CA");
        let issuer = Issuer::new(authority, KeyPair::from_pem(&pem).map_err(crypto)?);
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, "AWS IoT Certificate");
        let now = self.host.clock.now();
        params.not_before = now;
        params.not_after = now
            .replace_year(2049)
            .unwrap_or_else(|_| now + time::Duration::days(3650));
        // Two certificates of one key must differ.
        params.serial_number = Some(self.host.ids.next_u64().into());
        let cert = params.signed_by(key, &issuer).map_err(crypto)?;
        Ok((cert.pem(), id_of(cert.der())))
    }

    fn keep(&self, req: &Req, id: &str, pem: &str, status: &str) -> R<String> {
        if self.certs.get(&req.ctx.sandbox, &req.key(id)).is_some() {
            return Err(exists("the certificate is already registered"));
        }
        let now = self.now();
        let record = json!({
            "pem": pem, "status": status, "created": now, "modified": now,
        });
        save(&self.certs, req, id, &record)?;
        Ok(req.arn(&format!("cert/{id}")))
    }

    pub(crate) fn certs_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "CreateKeysAndCertificate" => self.create_keys(req),
            "CreateCertificateFromCsr" => self.sign_request(req),
            "RegisterCertificate" | "RegisterCertificateWithoutCA" => self.register_cert(req),
            "DescribeCertificate" => self.describe_cert(req),
            "ListCertificates" => self.list_certs(req),
            "UpdateCertificate" => self.update_cert(req),
            "DeleteCertificate" => self.delete_cert(req),
            _ => return None,
        })
    }

    fn new_status(req: &Req) -> &'static str {
        if req.flag("setAsActive") {
            "ACTIVE"
        } else {
            "INACTIVE"
        }
    }

    fn create_keys(&self, req: &Req) -> R<Value> {
        let (der, _) = KmsEngine::new(&self.host)
            .key_pair(KeySpec::Rsa(2048))
            .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        let key = KeyPair::try_from(der.as_slice()).map_err(crypto)?;
        let (pem, id) = self.issue(req, &key)?;
        let arn = self.keep(req, &id, &pem, Self::new_status(req))?;
        Ok(json!({
            "certificateArn": arn,
            "certificateId": id,
            "certificatePem": pem,
            "keyPair": { "PublicKey": key.public_key_pem(), "PrivateKey": key.serialize_pem() },
        }))
    }

    fn sign_request(&self, req: &Req) -> R<Value> {
        let key = request_key(&req.required("certificateSigningRequest")?)?;
        let (pem, id) = self.issue(req, &key)?;
        let arn = self.keep(req, &id, &pem, Self::new_status(req))?;
        Ok(json!({ "certificateArn": arn, "certificateId": id, "certificatePem": pem }))
    }

    fn register_cert(&self, req: &Req) -> R<Value> {
        let pem = req.required("certificatePem")?;
        let (der, certificate) = ca::parse(&pem)?;
        let status = match req.body()["status"].as_str() {
            Some(s) if STATUSES.contains(&s) => s.to_string(),
            Some(s) => return Err(invalid(format!("MCLE does not register status {s}"))),
            None => Self::new_status(req).to_string(),
        };
        let signer = match req.ctx.op.as_str() {
            "RegisterCertificate" => {
                Some(self.signing_ca(req, &certificate, req.body()["caCertificatePem"].as_str())?)
            }
            _ => None,
        };
        let id = id_of(&der);
        let arn = self.keep(req, &id, &pem, &status)?;
        if let Some(signer) = signer {
            let mut record = load(&self.certs, req, &id, "Certificate")?;
            record["ca"] = json!(signer);
            save(&self.certs, req, &id, &record)?;
        }
        Ok(json!({ "certificateArn": arn, "certificateId": id }))
    }

    pub(crate) fn cert_view(req: &Req, id: &str, c: &Value) -> Value {
        json!({
            "certificateArn": req.arn(&format!("cert/{id}")),
            "certificateId": id,
            "status": c["status"],
            "creationDate": c["created"],
            "certificateMode": "DEFAULT",
        })
    }

    fn describe_cert(&self, req: &Req) -> R<Value> {
        let id = req.required("certificateId")?;
        let c = load(&self.certs, req, &id, "Certificate")?;
        let mut out = Self::cert_view(req, &id, &c);
        out["certificatePem"] = c["pem"].clone();
        out["lastModifiedDate"] = c["modified"].clone();
        out["ownedBy"] = json!(req.account);
        if !c["ca"].is_null() {
            out["caCertificateId"] = c["ca"].clone();
        }
        Ok(json!({ "certificateDescription": out }))
    }

    fn list_certs(&self, req: &Req) -> R<Value> {
        let mut items: Vec<Value> = all(&self.certs, req)
            .into_iter()
            .map(|(id, c)| Self::cert_view(req, &id, &c))
            .collect();
        if req.flag("isAscendingOrder") {
            items.sort_by(|a, b| {
                a["creationDate"]
                    .as_f64()
                    .partial_cmp(&b["creationDate"].as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        page(req, "certificates", items, true)
    }

    fn update_cert(&self, req: &Req) -> R<Value> {
        let id = req.required("certificateId")?;
        let mut c = load(&self.certs, req, &id, "Certificate")?;
        let status = req.required("newStatus")?;
        if !STATUSES.contains(&status.as_str()) {
            return Err(invalid(format!("MCLE does not support status {status}")));
        }
        if c["status"] == "REVOKED" && status != "REVOKED" {
            return Err(conflict(
                "CertificateStateException",
                "a revoked certificate stays revoked",
            ));
        }
        c["status"] = json!(status);
        c["modified"] = json!(self.now());
        save(&self.certs, req, &id, &c)?;
        Ok(json!({}))
    }

    fn delete_cert(&self, req: &Req) -> R<Value> {
        let id = req.required("certificateId")?;
        let c = load(&self.certs, req, &id, "Certificate")?;
        if c["status"] == "ACTIVE" {
            return Err(conflict(
                "CertificateStateException",
                "an ACTIVE certificate cannot be deleted; deactivate it first",
            ));
        }
        let arn = req.arn(&format!("cert/{id}"));
        let attached = all(&self.things, req)
            .iter()
            .any(|(_, t)| !t["principals"][&arn].is_null());
        if attached {
            return Err(conflict(
                "DeleteConflictException",
                "the certificate is attached to a thing",
            ));
        }
        let policies = self.policies_of(req, &arn);
        if !policies.is_empty() && !req.flag("forceDelete") {
            return Err(conflict(
                "DeleteConflictException",
                "policies are attached to the certificate",
            ));
        }
        for name in policies {
            self.unattach(req, &name, &arn)?;
        }
        self.certs.delete(&req.ctx.sandbox, &req.key(&id));
        Ok(json!({}))
    }

    /// Whether `principal` can carry a policy or be attached to a thing.
    pub(crate) fn principal(&self, req: &Req, principal: &str) -> R<()> {
        match principal.strip_prefix(&req.arn("cert/")) {
            Some(id) => {
                load(&self.certs, req, id, "Certificate")?;
                Ok(())
            }
            // Cognito identities and other principals are named, not looked up.
            None if principal.contains(':') && !principal.starts_with("arn:aws:iot:") => Ok(()),
            None => Err(invalid(format!("invalid principal {principal}"))),
        }
    }
}
