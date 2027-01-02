//! Issuing and revoking certificates, and the revocation lists that follow.

use crate::authority::{self, time};
use crate::{check_id, prefix, profile, Cas};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use mcle_cloud_gcp::aip::{exists, invalid, precondition};
use mcle_cloud_gcp::ts;
use mcle_engine_pki::x509::{self, AltName, Attribute, PublicKey};
use mcle_engine_pki::{PkiError, Revoked};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use rcgen::{CertificateParams, CrlDistributionPoint, CustomExtension, IsCa, SerialNumber};
use ring::digest;
use serde_json::{json, Value};
use time::Duration;

/// A DER element; `body` is shorter than 64 KiB.
fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match body.len() {
        n @ 0..=127 => out.push(n as u8),
        n @ 128..=255 => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(body);
    out
}

/// The authority information access extension naming the issuer's certificate.
fn ca_issuers(url: &str) -> CustomExtension {
    // id-ad-caIssuers, then a uniformResourceIdentifier.
    let mut access = der(0x06, &[0x2b, 6, 1, 5, 5, 7, 0x30, 2]);
    access.extend(der(0x86, url.as_bytes()));
    let content = der(0x30, &der(0x30, &access));
    CustomExtension::from_oid_content(&[1, 3, 6, 1, 5, 5, 7, 1, 1], content)
}

/// `RevocationReason` names and their RFC 5280 codes.
const REASONS: [(&str, u8); 9] = [
    ("REVOCATION_REASON_UNSPECIFIED", 0),
    ("KEY_COMPROMISE", 1),
    ("CERTIFICATE_AUTHORITY_COMPROMISE", 2),
    ("AFFILIATION_CHANGED", 3),
    ("SUPERSEDED", 4),
    ("CESSATION_OF_OPERATION", 5),
    ("CERTIFICATE_HOLD", 6),
    ("PRIVILEGE_WITHDRAWN", 9),
    ("ATTRIBUTE_AUTHORITY_COMPROMISE", 10),
];

const CRL_VALIDITY: Duration = Duration::days(7);

pub(crate) fn failed(e: PkiError) -> CloudError {
    match e {
        PkiError::Name(m) | PkiError::AltName(m) => invalid(m),
        PkiError::Internal(m) => CloudError::internal(m),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .filter_map(|i| u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok())
        .collect()
}

fn public_pem(key: &PublicKey) -> String {
    let body = STANDARD.encode(&key.spki);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        lines.join("\n")
    )
}

/// The `CertificateDescription` of a PEM certificate. `values` are the X.509 values it was
/// made with, when MCLE made it from them.
pub(crate) fn describe(pem: &str, values: &Value) -> Option<Value> {
    let der = x509::blocks(pem, &["CERTIFICATE"])?;
    let der = der.first()?;
    let c = x509::certificate(der)?;
    let lifetime = (c.not_after - c.not_before).whole_seconds();
    let mut out = json!({
        "subjectDescription": {
            "subject": profile::describe_subject(&c.subject),
            "hexSerialNumber": hex(&c.serial),
            "lifetime": format!("{lifetime}s"),
            "notBeforeTime": ts(c.not_before),
            "notAfterTime": ts(c.not_after),
        },
        "publicKey": {"format": "PEM", "key": STANDARD.encode(public_pem(&c.key))},
        "certFingerprint": {
            "sha256Hash": hex(digest::digest(&digest::SHA256, der).as_ref()),
        },
    });
    if let Some(id) = &c.subject_key_id {
        out["subjectKeyId"] = json!({"keyId": hex(id)});
    }
    if let Some(id) = &c.authority_key_id {
        out["authorityKeyId"] = json!({"keyId": hex(id)});
    }
    if !values.is_null() {
        out["x509Description"] = values.clone();
    }
    Some(out)
}

/// What is asked to be certified.
struct Wanted {
    subject: Vec<Attribute>,
    names: Vec<AltName>,
    key: PublicKey,
    x509: Value,
    from_config: bool,
}

fn wanted(body: &Value) -> Result<Wanted, CloudError> {
    let csr = body["pemCsr"].as_str().unwrap_or_default();
    let config = &body["config"];
    match (csr.is_empty(), config.is_null()) {
        (false, true) => {
            let request = x509::blocks(csr, &["CERTIFICATE REQUEST", "NEW CERTIFICATE REQUEST"])
                .and_then(|b| x509::request(b.first()?))
                .ok_or_else(|| {
                    invalid("pemCsr must be a PEM signing request that its own key signed.")
                })?;
            let x509 = profile::requested(&request)?;
            Ok(Wanted {
                subject: request.subject,
                names: request.alternative_names,
                key: request.key,
                x509,
                from_config: false,
            })
        }
        (true, false) => {
            profile::check_x509(&config["x509Config"])?;
            if !config["subjectKeyId"].is_null() {
                return Err(invalid("MCLE does not support config.subjectKeyId."));
            }
            let pem = config["publicKey"]["key"]
                .as_str()
                .and_then(|k| STANDARD.decode(k).ok())
                .and_then(|k| String::from_utf8(k).ok())
                .unwrap_or_default();
            let key = x509::blocks(&pem, &["PUBLIC KEY"])
                .and_then(|b| x509::subject_public_key(b.first()?))
                .ok_or_else(|| {
                    invalid("config.publicKey.key must be an RSA or EC public key in PEM.")
                })?;
            let x509 = match &config["x509Config"] {
                Value::Null => json!({}),
                v => v.clone(),
            };
            Ok(Wanted {
                subject: profile::subject(&config["subjectConfig"]["subject"])?,
                names: profile::alternative_names(&config["subjectConfig"]["subjectAltName"])?,
                key,
                x509,
                from_config: true,
            })
        }
        _ => Err(invalid("Exactly one of pemCsr and config is required.")),
    }
}

/// Applies a pool's or template's limits on what the request may say.
fn constrain(wanted: &mut Wanted, policy: &Value) -> Result<(), CloudError> {
    let identity = &policy["identityConstraints"];
    if !identity.is_null() {
        if identity["allowSubjectPassthrough"] != true {
            wanted.subject.clear();
        }
        if identity["allowSubjectAltNamesPassthrough"] != true {
            wanted.names.clear();
        }
    }
    profile::passthrough(&mut wanted.x509, &policy["passthroughExtensions"]);
    Ok(())
}

impl Cas {
    fn template(&self, sb: &SandboxId, pool: &str, body: &Value) -> Result<Value, CloudError> {
        let name = body["certificateTemplate"].as_str().unwrap_or_default();
        if name.is_empty() {
            return Ok(Value::Null);
        }
        if prefix(name, 4) != prefix(pool, 4) {
            return Err(invalid(
                "The certificate template must be in the CA pool's location.",
            ));
        }
        self.records.require(sb, name)
    }

    /// The enabled authority that signs: the one named, or the first in the pool.
    fn issuer(
        &self,
        sb: &SandboxId,
        pool: &str,
        named: Option<&str>,
    ) -> Result<(String, Value), CloudError> {
        let found = match named {
            Some(id) => {
                let name = format!("{pool}/certificateAuthorities/{id}");
                let authority = self.records.require(sb, &name)?;
                Some((name, authority)).filter(|(_, a)| a["state"] == "ENABLED")
            }
            None => self
                .records
                .list(sb, &format!("{pool}/certificateAuthorities"))
                .into_iter()
                .find(|(_, a)| {
                    a["state"] == "ENABLED"
                        && time(&a["expireTime"]).is_some_and(|t| t > self.host.clock.now())
                }),
        };
        found.ok_or_else(|| {
            precondition("The CA pool has no enabled certificate authority that can issue.")
        })
    }

    pub(crate) fn issue(
        &self,
        ctx: &RequestContext,
        pool_name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let query = |n| mcle_cloud_gcp::query(input, n).filter(|v: &&str| !v.is_empty());
        let mut body = input.body.clone();
        profile::prune(&mut body);
        let body = &body;
        let _guard = self.records.lock();
        let pool = self.records.require(sb, pool_name)?;
        let devops = pool["tier"] == "DEVOPS";
        let validate = query("validateOnly") == Some("true");
        let id = query("certificateId").unwrap_or_default();
        if id.is_empty() && !devops {
            return Err(invalid(
                "certificateId is required for an Enterprise tier CA pool.",
            ));
        }
        let name = format!("{pool_name}/certificates/{id}");
        if !id.is_empty() {
            check_id(&name)?;
            if !devops && self.records.get(sb, &name).is_some() {
                return Err(exists(&name));
            }
        }
        if body["subjectMode"]
            .as_str()
            .is_some_and(|m| m != "DEFAULT" && m != "SUBJECT_REQUEST_MODE_UNSPECIFIED")
        {
            return Err(invalid("MCLE supports only the DEFAULT subject mode."));
        }
        let (issuer_name, issuer) =
            self.issuer(sb, pool_name, query("issuingCertificateAuthorityId"))?;
        let policy = &pool["issuancePolicy"];
        let template = self.template(sb, pool_name, body)?;

        let mut wanted = wanted(body)?;
        let mode = match wanted.from_config {
            true => "allowConfigBasedIssuance",
            false => "allowCsrBasedIssuance",
        };
        if !policy["allowedIssuanceModes"].is_null() && policy["allowedIssuanceModes"][mode] != true
        {
            return Err(precondition(
                "The CA pool's issuance policy does not allow this kind of request.",
            ));
        }
        profile::check_key_type(&policy["allowedKeyTypes"], &wanted.key)?;
        constrain(&mut wanted, &template)?;
        constrain(&mut wanted, policy)?;
        profile::merge(&mut wanted.x509, &template["predefinedValues"])?;
        profile::merge(&mut wanted.x509, &policy["baselineValues"])?;
        if wanted.subject.is_empty() && wanted.names.is_empty() {
            return Err(invalid(
                "The certificate would name nothing: a subject or a subject alternative name is \
                 required.",
            ));
        }

        let now = self.host.clock.now();
        let key = self.key(sb, &issuer_name, &issuer)?;
        let requested = profile::seconds(&body["lifetime"], "lifetime")?
            .filter(|l| *l > 0)
            .ok_or_else(|| invalid("lifetime is required."))?;
        let lifetime = [&policy["maximumLifetime"], &template["maximumLifetime"]]
            .into_iter()
            .map(|m| profile::seconds(m, "maximumLifetime"))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .filter(|m| *m > 0)
            .fold(requested, i64::min);
        let not_before = match time(&body["requestedNotBeforeTime"]) {
            Some(t) if policy["allowRequesterSpecifiedNotBeforeTime"] == true => t,
            Some(_) => {
                return Err(precondition(
                    "The CA pool does not allow a requested not-before time.",
                ))
            }
            None if !body["requestedNotBeforeTime"].is_null() => {
                return Err(invalid("Invalid requestedNotBeforeTime."))
            }
            None => {
                let back = profile::seconds(&policy["backdateDuration"], "backdateDuration")?;
                now - Duration::seconds(back.unwrap_or(0))
            }
        };
        // A certificate never outlives its issuer.
        let not_after = (not_before + Duration::seconds(lifetime)).min(key.certificate.not_after);
        if not_after <= not_before {
            return Err(precondition(
                "The certificate would expire before it is valid.",
            ));
        }

        let mut p = CertificateParams::default();
        p.not_before = not_before;
        p.not_after = not_after;
        p.serial_number = Some(SerialNumber::from(authority::serial(&*self.host.ids)));
        profile::apply(&wanted.x509, &mut p)?;
        p.use_authority_key_identifier_extension = true;
        if matches!(p.is_ca, IsCa::Ca(_)) && key.certificate.authority == Some(Some(0)) {
            return Err(precondition(
                "The issuing authority's path length does not allow a subordinate.",
            ));
        }
        let urls = &issuer["accessUrls"];
        let ca_url = urls["caCertificateAccessUrl"].as_str();
        let list_url = urls["crlAccessUrls"][0].as_str();
        if let Some(url) = ca_url {
            p.custom_extensions.push(ca_issuers(url));
        }
        if let Some(url) = list_url {
            p.crl_distribution_points = vec![CrlDistributionPoint {
                uris: vec![url.to_string()],
            }];
        }
        let pem = mcle_engine_pki::issue(
            p,
            &wanted.subject,
            &wanted.names,
            &wanted.key,
            &key.signer(),
        )
        .map_err(failed)?;

        let mut out = serde_json::Map::new();
        for member in [
            "pemCsr",
            "config",
            "lifetime",
            "labels",
            "certificateTemplate",
            "subjectMode",
            "requestedNotBeforeTime",
        ] {
            if let Some(v) = body.get(member) {
                out.insert(member.into(), v.clone());
            }
        }
        let mut out = Value::Object(out);
        if !id.is_empty() {
            out["name"] = json!(name);
        }
        let mut description = describe(&pem, &wanted.x509)
            .ok_or_else(|| CloudError::internal("unreadable certificate"))?;
        description["subjectDescription"]["subjectAltName"] =
            profile::describe_names(&wanted.names);
        if let Some(url) = ca_url {
            description["aiaIssuingCertificateUrls"] = json!([url]);
        }
        if let Some(url) = list_url {
            description["crlDistributionPoints"] = json!([url]);
        }
        out["certificateDescription"] = description;
        out["pemCertificate"] = json!(pem);
        out["pemCertificateChain"] = issuer["pemCaCertificates"].clone();
        out["issuerCertificateAuthority"] = json!(issuer_name);
        out["createTime"] = json!(ts(now));
        out["updateTime"] = json!(ts(now));
        if !devops && !validate {
            self.records.put(sb, &name, &out)?;
        }
        Ok(OpOutput::json(out))
    }

    pub(crate) fn revoke(
        &self,
        ctx: &RequestContext,
        name: &str,
        body: &Value,
    ) -> Result<(OpOutput, String), CloudError> {
        let sb = &ctx.sandbox;
        self.tracked(sb, name)?;
        let reason = match &body["reason"] {
            Value::Null => "REVOCATION_REASON_UNSPECIFIED",
            v => v
                .as_str()
                .filter(|r| REASONS.iter().any(|(n, _)| n == r))
                .ok_or_else(|| invalid("Invalid revocation reason."))?,
        };
        let _guard = self.records.lock();
        let mut certificate = self.records.require(sb, name)?;
        if !certificate["revocationDetails"].is_null() {
            return Err(precondition("The certificate is already revoked."));
        }
        let now = ts(self.host.clock.now());
        certificate["revocationDetails"] =
            json!({"revocationState": reason, "revocationTime": now});
        certificate["updateTime"] = json!(now);
        self.records.put(sb, name, &certificate)?;
        let issuer = certificate["issuerCertificateAuthority"]
            .as_str()
            .unwrap_or_default();
        // An authority that was removed can publish no list.
        if self.records.get(sb, issuer).is_some() {
            self.publish_revocations(sb, issuer)?;
        }
        let issuer = issuer.to_string();
        Ok((OpOutput::json(certificate), issuer))
    }

    /// Signs the next revocation list of `authority`.
    pub(crate) fn publish_revocations(
        &self,
        sb: &SandboxId,
        authority: &str,
    ) -> Result<(), CloudError> {
        let body = self.records.require(sb, authority)?;
        let key = self.key(sb, authority, &body)?;
        let revoked: Vec<(String, Value)> = self
            .records
            .list(sb, &format!("{}/certificates", prefix(authority, 6)))
            .into_iter()
            .filter(|(_, c)| {
                c["issuerCertificateAuthority"] == authority && !c["revocationDetails"].is_null()
            })
            .collect();
        let serials: Vec<Vec<u8>> = revoked
            .iter()
            .map(|(_, c)| {
                let serial = &c["certificateDescription"]["subjectDescription"]["hexSerialNumber"];
                unhex(serial.as_str().unwrap_or_default())
            })
            .collect();
        let entries: Vec<Revoked> = revoked
            .iter()
            .zip(&serials)
            .filter_map(|((_, c), serial)| {
                let details = &c["revocationDetails"];
                Some(Revoked {
                    serial,
                    at: time(&details["revocationTime"])?,
                    reason: REASONS
                        .iter()
                        .find(|(n, _)| details["revocationState"] == *n)
                        .map_or(0, |(_, code)| *code),
                })
            })
            .collect();
        let collection = format!("{authority}/certificateRevocationLists");
        let mut list = self
            .records
            .list(sb, &collection)
            .into_iter()
            .next()
            .map(|(_, v)| v)
            .unwrap_or_else(|| {
                json!({
                    "name": format!("{collection}/{}", self.host.ids.uuid()),
                    "createTime": ts(self.host.clock.now()),
                    "sequenceNumber": "0",
                    "state": "ACTIVE",
                })
            });
        let number = list["sequenceNumber"]
            .as_str()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
            + 1;
        let now = self.host.clock.now();
        let pem = mcle_engine_pki::revocation_list(
            &key.signer(),
            &entries,
            now,
            now + CRL_VALIDITY,
            number,
        )
        .map_err(failed)?;
        list["sequenceNumber"] = json!(number.to_string());
        list["revisionId"] = json!(self.host.ids.hex(8));
        list["updateTime"] = json!(ts(now));
        list["pemCrl"] = json!(pem);
        list["revokedCertificates"] = revoked
            .iter()
            .map(|(name, c)| {
                json!({
                    "certificate": name,
                    "hexSerialNumber":
                        c["certificateDescription"]["subjectDescription"]["hexSerialNumber"],
                    "revocationReason": c["revocationDetails"]["revocationState"],
                })
            })
            .collect();
        let name = list["name"].as_str().unwrap_or_default().to_string();
        self.records.put(sb, &name, &list)
    }
}
