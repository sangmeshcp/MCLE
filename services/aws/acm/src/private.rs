//! Certificates from a private CA: ACM makes the key and the signing request, and AWS Private
//! CA signs it, called as whoever asked for the certificate.

use crate::{export, Acm};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use mcle_cloud_aws::targets::{invoke, resource_id, response_json, As, Call};
use mcle_engine_kms::KeySpec;
use mcle_sdk::{CloudError, RequestContext, Store};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};
use serde_json::{json, Value};

/// How long ACM makes a private certificate last: 13 months.
const VALIDITY_SECONDS: i64 = 395 * 86_400;

fn refused(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn internal(e: impl std::fmt::Display) -> CloudError {
    CloudError::internal(e.to_string())
}

fn key_spec(algorithm: &str) -> Result<KeySpec, CloudError> {
    Ok(match algorithm {
        "RSA_2048" => KeySpec::Rsa(2048),
        "RSA_3072" => KeySpec::Rsa(3072),
        "RSA_4096" => KeySpec::Rsa(4096),
        "EC_prime256v1" => KeySpec::EcP256,
        "EC_secp384r1" => KeySpec::EcP384,
        other => {
            return Err(refused(
                "InvalidParameterException",
                format!("MCLE does not make {other} keys"),
            ))
        }
    })
}

/// The `FailureReason` of a certificate that Private CA did not give.
fn failure(e: &CloudError) -> &'static str {
    match Some(e.code.as_str()) {
        Some("ResourceNotFoundException") => "PCA_RESOURCE_NOT_FOUND",
        Some("InvalidStateException") => "PCA_INVALID_STATE",
        Some("InvalidArgsException" | "MalformedCSRException") => "PCA_INVALID_ARGS",
        Some(c) if c.starts_with("AccessDenied") => "PCA_ACCESS_DENIED",
        _ => "PCA_REQUEST_FAILED",
    }
}

struct Issued {
    certificate: String,
    chain: String,
    serial: String,
    issuer: String,
    signature: String,
    key: String,
}

impl Acm {
    pub(crate) fn private_keys(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "acm-private-keys")
    }

    async fn pca(
        &self,
        ctx: &RequestContext,
        authority: &str,
        op: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let who = As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: resource_id(authority),
            depth: 1,
        };
        let out = invoke(&self.host, who, authority, Call::new("acm-pca", op, body)).await?;
        Ok(response_json(&out))
    }

    async fn issue(
        &self,
        ctx: &RequestContext,
        authority: &str,
        body: &Value,
    ) -> Result<Result<Issued, &'static str>, CloudError> {
        let spec = key_spec(body["KeyAlgorithm"].as_str().unwrap_or("RSA_2048"))?;
        let names: Vec<String> = body["SubjectAlternativeNames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str().map(str::to_string))
            .collect();
        let domain = body["DomainName"].as_str().unwrap_or_default();

        let arn = json!({ "CertificateAuthorityArn": authority });
        let described = match self
            .pca(ctx, authority, "DescribeCertificateAuthority", arn.clone())
            .await
        {
            Ok(d) => d["CertificateAuthority"].clone(),
            Err(e) => return Ok(Err(failure(&e))),
        };
        if described["Status"] != "ACTIVE" {
            return Ok(Err("PCA_INVALID_STATE"));
        }
        let now = self.host.clock.now().unix_timestamp();
        let not_after = now + VALIDITY_SECONDS;
        if described["NotAfter"]
            .as_f64()
            .is_some_and(|ends| ends < not_after as f64)
        {
            return Ok(Err("PCA_INVALID_DURATION"));
        }

        let (der, _) = self
            .kms
            .key_pair(spec)
            .map_err(|e| internal(format!("{e:?}")))?;
        let key = KeyPair::try_from(der.as_slice()).map_err(internal)?;
        let mut params = CertificateParams::new(names)
            .map_err(|_| refused("InvalidParameterException", "Invalid domain name"))?;
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, domain);
        params.distinguished_name = name;
        let csr = params
            .serialize_request(&key)
            .and_then(|r| r.pem())
            .map_err(internal)?;

        let config = &described["CertificateAuthorityConfiguration"];
        let request = json!({
            "CertificateAuthorityArn": authority,
            "Csr": STANDARD.encode(csr),
            "SigningAlgorithm": config["SigningAlgorithm"],
            "Validity": {"Type": "ABSOLUTE", "Value": not_after},
        });
        let issued = match self.pca(ctx, authority, "IssueCertificate", request).await {
            Ok(out) => out,
            Err(e) => return Ok(Err(failure(&e))),
        };
        let certificate = issued["CertificateArn"].as_str().unwrap_or_default();
        let mut wanted = arn;
        wanted["CertificateArn"] = json!(certificate);
        let got = match self.pca(ctx, authority, "GetCertificate", wanted).await {
            Ok(out) => out,
            Err(e) => return Ok(Err(failure(&e))),
        };
        let serial = certificate.rsplit('/').next().unwrap_or_default();
        let serial: Vec<&str> = serial
            .as_bytes()
            .chunks(2)
            .filter_map(|c| std::str::from_utf8(c).ok())
            .collect();
        let subject = &config["Subject"];
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        Ok(Ok(Issued {
            certificate: text(&got["Certificate"]),
            chain: text(&got["CertificateChain"]),
            serial: serial.join(":"),
            issuer: text(
                subject
                    .get("Organization")
                    .unwrap_or(&subject["CommonName"]),
            ),
            signature: text(&config["SigningAlgorithm"]),
            key: key.serialize_pem(),
        }))
    }

    /// Makes a `RequestCertificate` that names an authority into a private certificate, or a
    /// failed one, and gives its private key.
    pub(crate) async fn private(
        &self,
        ctx: &RequestContext,
        body: &mut Value,
    ) -> Result<Option<String>, CloudError> {
        let authority = body["CertificateAuthorityArn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let parts: Vec<&str> = authority.split(':').collect();
        let region = match &ctx.scope {
            mcle_sdk::Scope::Aws { region, .. } => region.as_str(),
            _ => "",
        };
        if parts.len() != 6
            || parts[2] != "acm-pca"
            || parts[3] != region
            || !parts[5].starts_with("certificate-authority/")
        {
            return Err(refused(
                "InvalidArnException",
                format!("Invalid certificate authority ARN: {authority}"),
            ));
        }
        let issued = self.issue(ctx, &authority, body).await?;
        let Some(record) = body.as_object_mut() else {
            return Ok(None);
        };
        record.insert("Type".into(), json!("PRIVATE"));
        record.insert("DomainValidationOptions".into(), json!([]));
        if issued.is_err() {
            for member in ["Serial", "IssuedAt", "NotBefore", "NotAfter"] {
                record.remove(member);
            }
        }
        match issued {
            Err(reason) => {
                record.insert("Status".into(), json!("FAILED"));
                record.insert("FailureReason".into(), json!(reason));
                Ok(None)
            }
            Ok(issued) => {
                let now = self.host.clock.now().unix_timestamp();
                record.insert("NotAfter".into(), json!((now + VALIDITY_SECONDS) as f64));
                record.insert("Serial".into(), json!(issued.serial));
                record.insert("Issuer".into(), json!(issued.issuer));
                record.insert("SignatureAlgorithm".into(), json!(issued.signature));
                record.insert("Certificate".into(), json!(issued.certificate));
                record.insert("CertificateChain".into(), json!(issued.chain));
                Ok(Some(issued.key))
            }
        }
    }

    /// `ExportCertificate`, given the certificate's record.
    pub(crate) fn export(
        &self,
        ctx: &RequestContext,
        input: &Value,
        record: &Value,
    ) -> Result<Value, CloudError> {
        let passphrase = input["Passphrase"]
            .as_str()
            .and_then(|p| STANDARD.decode(p).ok())
            .filter(|p| (4..=128).contains(&p.len()))
            .ok_or_else(|| refused("ValidationException", "Passphrase has 4 to 128 bytes"))?;
        let arn = input["CertificateArn"].as_str().unwrap_or_default();
        let stored = self.private_keys().get(&ctx.sandbox, arn);
        let (true, Some(stored)) = (record["Type"] == "PRIVATE", stored) else {
            return Err(refused(
                "ValidationException",
                format!("Certificate ARN: {arn} is not a private certificate."),
            ));
        };
        let pkcs8 = stored
            .as_str()
            .and_then(|pem| KeyPair::from_pem(pem).ok())
            .ok_or_else(|| internal("the private key cannot be read"))?
            .serialize_der();
        let random = || self.host.ids.uuid().into_bytes();
        let key = export::encrypt(&pkcs8, &passphrase, random(), random())
            .ok_or_else(|| internal("the private key cannot be encrypted"))?;
        Ok(json!({
            "Certificate": record["Certificate"],
            "CertificateChain": record["CertificateChain"],
            "PrivateKey": key,
        }))
    }
}
