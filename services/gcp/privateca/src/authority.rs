//! Certificate authorities: their keys, certificates and states.

use crate::{certificates, prefix, profile, Cas};
use mcle_cloud_gcp::aip::{invalid, precondition};
use mcle_cloud_gcp::ts;
use mcle_engine_kms::KeySpec;
use mcle_engine_pki::x509::{self, Certificate};
use mcle_engine_pki::Signer;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use rcgen::{CertificateParams, SerialNumber, SignatureAlgorithm};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const GRACE: Duration = Duration::days(30);

/// The key and signature of a `keySpec.algorithm`.
fn algorithm(name: &str) -> Result<(KeySpec, &'static SignatureAlgorithm), CloudError> {
    Ok(match name {
        "RSA_PKCS1_2048_SHA256" => (KeySpec::Rsa(2048), &rcgen::PKCS_RSA_SHA256),
        "RSA_PKCS1_3072_SHA256" => (KeySpec::Rsa(3072), &rcgen::PKCS_RSA_SHA256),
        "RSA_PKCS1_4096_SHA256" => (KeySpec::Rsa(4096), &rcgen::PKCS_RSA_SHA256),
        "EC_P256_SHA256" => (KeySpec::EcP256, &rcgen::PKCS_ECDSA_P256_SHA256),
        "EC_P384_SHA384" => (KeySpec::EcP384, &rcgen::PKCS_ECDSA_P384_SHA384),
        other => {
            return Err(invalid(format!(
                "MCLE does not make {other} keys: use RSA_PKCS1_2048_SHA256, \
                 RSA_PKCS1_3072_SHA256, RSA_PKCS1_4096_SHA256, EC_P256_SHA256 or EC_P384_SHA384."
            )))
        }
    })
}

/// A positive serial number of 20 octets.
pub(crate) fn serial(ids: &dyn mcle_sdk::IdGen) -> Vec<u8> {
    let mut out = ids.uuid().into_bytes().to_vec();
    out.extend(&ids.uuid().into_bytes()[..4]);
    out[0] = (out[0] & 0x3f) | 0x40;
    out
}

pub(crate) fn parse(pem: &str) -> Option<Certificate> {
    x509::certificate(x509::blocks(pem, &["CERTIFICATE"])?.first()?)
}

fn pems(list: &Value) -> Vec<String> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

pub(crate) fn time(v: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(v.as_str()?, &Rfc3339).ok()
}

/// What signs for an authority.
pub(crate) struct Key {
    pub certificate: Certificate,
    pub pem: String,
    pub algorithm: &'static SignatureAlgorithm,
}

impl Key {
    pub fn signer(&self) -> Signer<'_> {
        Signer {
            subject: &self.certificate.subject,
            key_pem: &self.pem,
            algorithm: self.algorithm,
            key_id: self.certificate.subject_key_id.as_deref(),
        }
    }
}

impl Cas {
    fn key_pem(&self, sb: &SandboxId, name: &str) -> Result<String, CloudError> {
        self.keys
            .get(sb, name)
            .and_then(|k| k["pem"].as_str().map(str::to_string))
            .ok_or_else(|| CloudError::internal("the authority has no key"))
    }

    pub(crate) fn key(
        &self,
        sb: &SandboxId,
        name: &str,
        authority: &Value,
    ) -> Result<Key, CloudError> {
        let certificate = authority["pemCaCertificates"][0]
            .as_str()
            .and_then(parse)
            .ok_or_else(|| CloudError::internal("the authority has no certificate"))?;
        let spec = authority["keySpec"]["algorithm"]
            .as_str()
            .unwrap_or_default();
        Ok(Key {
            certificate,
            pem: self.key_pem(sb, name)?,
            algorithm: algorithm(spec)?.1,
        })
    }

    /// Fills `body` with an authority's certificate chain, and what describes each link.
    fn set_chain(body: &mut Value, chain: Vec<String>) {
        let descriptions: Vec<Value> = chain
            .iter()
            .filter_map(|pem| certificates::describe(pem, &Value::Null))
            .collect();
        body["caCertificateDescriptions"] = json!(descriptions);
        body["pemCaCertificates"] = json!(chain);
    }

    pub(crate) fn new_authority(
        &self,
        ctx: &RequestContext,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let pool = self.records.require(sb, &prefix(name, 6))?;
        let self_signed = match body["type"].as_str() {
            Some("SELF_SIGNED") => true,
            Some("SUBORDINATE") => false,
            _ => return Err(invalid("type must be SELF_SIGNED or SUBORDINATE.")),
        };
        for field in ["gcsBucket", "userDefinedAccessUrls"] {
            if !body[field].is_null() && body[field] != "" {
                return Err(invalid(format!("MCLE does not support {field}.")));
            }
        }
        if !body["keySpec"]["cloudKmsKeyVersion"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
        {
            return Err(invalid(
                "MCLE does not sign with Cloud KMS keys; set keySpec.algorithm.",
            ));
        }
        let (spec, signature) =
            algorithm(body["keySpec"]["algorithm"].as_str().unwrap_or_default())?;
        let lifetime = profile::seconds(&body["lifetime"], "lifetime")?
            .filter(|l| *l > 0)
            .ok_or_else(|| invalid("lifetime is required."))?;
        let config = &body["config"];
        if !config["publicKey"].is_null() || !config["subjectKeyId"].is_null() {
            return Err(invalid(
                "An authority's key is made for it: publicKey and subjectKeyId are not accepted.",
            ));
        }
        profile::check_x509(&config["x509Config"])?;
        if config["x509Config"]["caOptions"]["isCa"] != true {
            return Err(invalid(
                "config.x509Config.caOptions.isCa must be true for a certificate authority.",
            ));
        }
        let subject = profile::subject(&config["subjectConfig"]["subject"])?;
        let names = profile::alternative_names(&config["subjectConfig"]["subjectAltName"])?;
        if subject.is_empty() {
            return Err(invalid("config.subjectConfig.subject is required."));
        }
        let pem = mcle_engine_pki::new_key(&self.kms, spec).map_err(certificates::failed)?;
        body["tier"] = pool["tier"].clone();
        body["accessUrls"] = json!({});
        if self_signed {
            let now = self.host.clock.now();
            let mut p = CertificateParams::default();
            p.not_before = now;
            p.not_after = now + Duration::seconds(lifetime);
            p.serial_number = Some(SerialNumber::from(serial(&*self.host.ids)));
            profile::apply(&body["config"]["x509Config"], &mut p)?;
            let public = mcle_engine_pki::public_key(&pem).map_err(certificates::failed)?;
            let signer = Signer {
                subject: &subject,
                key_pem: &pem,
                algorithm: signature,
                key_id: None,
            };
            let own = mcle_engine_pki::issue(p, &subject, &names, &public, &signer)
                .map_err(certificates::failed)?;
            body["expireTime"] = json!(ts(now + Duration::seconds(lifetime)));
            Self::set_chain(body, vec![own]);
            body["state"] = json!("STAGED");
        } else {
            body["state"] = json!("AWAITING_USER_ACTIVATION");
        }
        self.keys.put(sb, name, &json!({ "pem": pem }))
    }

    fn authority(&self, sb: &SandboxId, name: &str) -> Result<Value, CloudError> {
        self.records.require(sb, name)
    }

    fn save(
        &self,
        sb: &SandboxId,
        name: &str,
        verb: &str,
        mut authority: Value,
    ) -> Result<OpOutput, CloudError> {
        authority["updateTime"] = json!(ts(self.host.clock.now()));
        self.records.put(sb, name, &authority)?;
        self.done(sb, name, verb, "CertificateAuthority", authority)
    }

    pub(crate) fn transition(
        &self,
        ctx: &RequestContext,
        name: &str,
        verb: &str,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let _guard = self.records.lock();
        let mut authority = self.authority(sb, name)?;
        let state = authority["state"].as_str().unwrap_or_default().to_string();
        let next = match (verb, state.as_str()) {
            ("enable", "STAGED" | "DISABLED") => "ENABLED",
            ("disable", "STAGED" | "ENABLED") => "DISABLED",
            ("undelete", "DELETED") => "DISABLED",
            _ => {
                return Err(precondition(format!(
                    "Cannot {verb} a certificate authority in state {state}."
                )))
            }
        };
        authority["state"] = json!(next);
        if verb == "undelete" {
            if let Some(o) = authority.as_object_mut() {
                o.remove("deleteTime");
                // It expires when its certificate does, not at the end of the grace period.
                let own = o
                    .get("pemCaCertificates")
                    .and_then(|c| c[0].as_str())
                    .and_then(parse);
                match own {
                    Some(c) => o.insert("expireTime".into(), json!(ts(c.not_after))),
                    None => o.remove("expireTime"),
                };
            }
        }
        self.save(sb, name, verb, authority)
    }

    fn remove_authority(&self, sb: &SandboxId, name: &str) {
        for (list, _) in self
            .records
            .list(sb, &format!("{name}/certificateRevocationLists"))
        {
            self.records.remove(sb, &list);
        }
        self.records.remove(sb, name);
        self.keys.delete(sb, name);
    }

    /// Removes the deleted authorities whose grace period has passed.
    pub(crate) fn purge_deleted(&self, ctx: &RequestContext) {
        let sb = &ctx.sandbox;
        let _guard = self.records.lock();
        let now = self.host.clock.now();
        let all = "projects/-/locations/-/caPools/-/certificateAuthorities";
        for (name, a) in self.records.list(sb, all) {
            if a["state"] == "DELETED" && time(&a["expireTime"]).is_some_and(|t| t <= now) {
                self.remove_authority(sb, &name);
            }
        }
    }

    /// The certificates `name` signed that are neither revoked nor expired.
    fn has_active_certificates(&self, sb: &SandboxId, name: &str) -> bool {
        let now = self.host.clock.now();
        self.records
            .list(sb, &format!("{}/certificates", prefix(name, 6)))
            .iter()
            .any(|(_, c)| {
                c["issuerCertificateAuthority"] == name
                    && c["revocationDetails"].is_null()
                    && time(&c["certificateDescription"]["subjectDescription"]["notAfterTime"])
                        .is_some_and(|t| t > now)
            })
    }

    pub(crate) fn delete_authority(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let flag = |n| mcle_cloud_gcp::query(input, n) == Some("true");
        let _guard = self.records.lock();
        let mut authority = self.authority(sb, name)?;
        match authority["state"].as_str() {
            Some("ENABLED") => {
                return Err(precondition(
                    "An enabled certificate authority cannot be deleted; disable it first.",
                ))
            }
            Some("DELETED") => {
                return Err(precondition(
                    "The certificate authority is already deleted.",
                ))
            }
            _ => {}
        }
        if !flag("ignoreActiveCertificates") && self.has_active_certificates(sb, name) {
            return Err(precondition(
                "The certificate authority has certificates that are neither revoked nor \
                 expired; set ignoreActiveCertificates to delete it.",
            ));
        }
        let now = self.host.clock.now();
        authority["state"] = json!("DELETED");
        authority["deleteTime"] = json!(ts(now));
        authority["expireTime"] = json!(ts(now + GRACE));
        if flag("skipGracePeriod") {
            self.remove_authority(sb, name);
            return self.done(sb, name, "delete", "CertificateAuthority", authority);
        }
        self.save(sb, name, "delete", authority)
    }

    pub(crate) fn fetch_request(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let authority = self.authority(sb, name)?;
        if authority["state"] != "AWAITING_USER_ACTIVATION" {
            return Err(precondition(
                "Only an authority awaiting activation has a signing request.",
            ));
        }
        let config = &authority["config"]["subjectConfig"];
        let spec = authority["keySpec"]["algorithm"]
            .as_str()
            .unwrap_or_default();
        let mut params = CertificateParams::default();
        profile::apply(&authority["config"]["x509Config"], &mut params)?;
        let csr = mcle_engine_pki::signing_request(
            params,
            &profile::subject(&config["subject"])?,
            &profile::alternative_names(&config["subjectAltName"])?,
            &self.key_pem(sb, name)?,
            algorithm(spec)?.1,
        )
        .map_err(certificates::failed)?;
        Ok(OpOutput::json(json!({ "pemCsr": csr })))
    }

    pub(crate) fn activate(
        &self,
        ctx: &RequestContext,
        name: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let _guard = self.records.lock();
        let mut authority = self.authority(sb, name)?;
        if authority["state"] != "AWAITING_USER_ACTIVATION" {
            return Err(precondition(
                "The certificate authority is not awaiting activation.",
            ));
        }
        let pem = body["pemCaCertificate"].as_str().unwrap_or_default().trim();
        let own =
            parse(pem).ok_or_else(|| invalid("pemCaCertificate must be a PEM certificate."))?;
        let public =
            mcle_engine_pki::public_key(&self.key_pem(sb, name)?).map_err(certificates::failed)?;
        if own.key.spki != public.spki {
            return Err(invalid(
                "pemCaCertificate does not certify this authority's key.",
            ));
        }
        if own.authority.is_none() {
            return Err(invalid("pemCaCertificate is not a CA certificate."));
        }
        if own.not_after <= self.host.clock.now() {
            return Err(invalid("pemCaCertificate has expired."));
        }
        let config = &body["subordinateConfig"];
        let issuer = config["certificateAuthority"].as_str().unwrap_or_default();
        let given = pems(&config["pemIssuerChain"]["pemCertificates"]);
        let above = match (issuer.is_empty(), given.is_empty()) {
            (false, true) => pems(&self.authority(sb, issuer)?["pemCaCertificates"]),
            (true, false) => given,
            _ => {
                return Err(invalid(
                    "Set one of subordinateConfig.certificateAuthority and pemIssuerChain.",
                ))
            }
        };
        let mut signed = own;
        for link in &above {
            let next = parse(link).ok_or_else(|| invalid("The issuer chain is not PEM."))?;
            if next.authority.is_none() || !signed.signed_by(&next.key) {
                return Err(invalid(
                    "The issuer chain does not verify pemCaCertificate, in order.",
                ));
            }
            signed = next;
        }
        if above.is_empty() {
            return Err(invalid("The issuer chain is empty."));
        }
        let own = parse(pem).ok_or_else(|| CloudError::internal("unreadable certificate"))?;
        authority["expireTime"] = json!(ts(own.not_after));
        authority["subordinateConfig"] = config.clone();
        let mut chain = vec![format!("{pem}\n")];
        chain.extend(above);
        Self::set_chain(&mut authority, chain);
        authority["state"] = json!("STAGED");
        self.save(sb, name, "activate", authority)
    }

    pub(crate) fn fetch_ca_certs(
        &self,
        ctx: &RequestContext,
        pool: &str,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        self.records.require(sb, pool)?;
        let chains: Vec<Value> = self
            .records
            .list(sb, &format!("{pool}/certificateAuthorities"))
            .into_iter()
            .filter(|(_, a)| matches!(a["state"].as_str(), Some("ENABLED" | "DISABLED" | "STAGED")))
            .map(|(_, a)| json!({ "certificates": a["pemCaCertificates"] }))
            .collect();
        Ok(OpOutput::json(json!({ "caCerts": chains })))
    }
}
