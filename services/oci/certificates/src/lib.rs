#![forbid(unsafe_code)]
//! OCI Certificates: certificate authorities, certificates and CA bundles (management API) and
//! the bundles that serve their PEM (retrieval API). Certificates are real X.509.

#[path = "../gen/mod.rs"]
pub mod gen;

mod pki;
mod x509;

use mcle_cloud_oci::ocid::{self, Kind, Ocids};
use mcle_engine_kms::KmsEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

static AUTHORITY: Kind = Kind::new(
    "CertificateAuthority",
    "CertificateAuthorities",
    "certificateAuthorityId",
    "certificateauthority",
    "ACTIVE",
);
static CERTIFICATE: Kind = Kind::new(
    "Certificate",
    "Certificates",
    "certificateId",
    "certificate",
    "ACTIVE",
);
static BUNDLE: Kind = Kind::new("CaBundle", "CaBundles", "caBundleId", "cabundle", "ACTIVE")
    .with_tombstone("DELETED");

/// Serializes every change, so that new versions, moves and deletions of one record are not
/// lost. Keys are generated outside it.
static WRITES: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    WRITES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Certificates {
    ocids: Ocids,
    kms: KmsEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Certificates {
        ocids: Ocids::new(host),
        kms: KmsEngine::new(host),
        host: host.clone(),
    })
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn ts(t: OffsetDateTime) -> String {
    mcle_cloud_oci::ts(t)
}

fn time_of(v: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(v.as_str()?, &Rfc3339).ok()
}

fn number(v: &Value) -> u64 {
    v["versionNumber"].as_u64().unwrap_or(0)
}

fn versions(record: &Value) -> &[Value] {
    record["_versions"].as_array().map_or(&[], Vec::as_slice)
}

fn version(record: &Value, n: u64) -> Result<&Value, CloudError> {
    versions(record)
        .iter()
        .find(|v| number(v) == n)
        .ok_or_else(|| ocid::not_found("Version", &n.to_string()))
}

/// The stages of version `n`.
fn stages(record: &Value, n: u64) -> Vec<&'static str> {
    let current = record["_current"].as_u64().unwrap_or(1);
    let mut out = Vec::new();
    if n == current {
        out.push("CURRENT");
    } else if record["_previous"].as_u64() == Some(n) {
        out.push("PREVIOUS");
    } else if n > current {
        out.push("PENDING");
    }
    if versions(record).iter().map(number).max() == Some(n) {
        out.push("LATEST");
    }
    if out.is_empty() {
        out.push("DEPRECATED");
    }
    out
}

/// A version without its PEM, naming the record under `owner`.
fn summary(record: &Value, v: &Value, owner: &str) -> Value {
    let mut out: Map<String, Value> = v
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !k.starts_with('_'))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    out.insert(owner.into(), record["id"].clone());
    out.insert("stages".into(), json!(stages(record, number(v))));
    Value::Object(out)
}

fn owner(kind: &Kind) -> &'static str {
    if kind.noun == "Certificate" {
        "certificateId"
    } else {
        "certificateAuthorityId"
    }
}

/// Makes version `n` the current one.
fn promote(record: &mut Value, n: u64) {
    let current = record["_current"].as_u64();
    if current != Some(n) {
        record["_previous"] = json!(current);
        record["_current"] = json!(n);
    }
}

/// The number of days from now that a deletion may be scheduled at, and the default.
const DELETION_DAYS: (i64, i64) = (1, 365);
const DEFAULT_DELETION_DAYS: i64 = 30;

impl Certificates {
    fn now(&self) -> OffsetDateTime {
        let now = self.host.clock.now();
        now.replace_nanosecond(0).unwrap_or(now)
    }

    /// A record as the API shows it: a deletion that has come due reads as `DELETED`.
    fn view(&self, kind: &Kind, record: &Value) -> Value {
        let mut out: Map<String, Value> = record
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| !k.starts_with('_'))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Some(current) = record["_current"]
            .as_u64()
            .and_then(|n| version(record, n).ok())
        {
            out.insert(
                "currentVersion".into(),
                summary(record, current, owner(kind)),
            );
        }
        if self.gone(record) {
            out.insert("lifecycleState".into(), json!("DELETED"));
        }
        Value::Object(out)
    }

    fn gone(&self, record: &Value) -> bool {
        record["lifecycleState"] == "PENDING_DELETION"
            && time_of(&record["timeOfDeletion"]).is_some_and(|t| t <= self.host.clock.now())
    }

    /// The record, unless its deletion has happened.
    fn live(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<CrudRecord, CloudError> {
        self.ocids
            .record(ctx, kind, id)
            .filter(|r| !self.gone(&r.body) && r.body["lifecycleState"] != "DELETED")
            .ok_or_else(|| ocid::not_found(kind.noun, id))
    }

    /// The record, which must be `ACTIVE` to be changed or used.
    fn active(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        let record = self.live(ctx, kind, id)?.body;
        if record["lifecycleState"] != "ACTIVE" {
            return Err(ocid::conflict(format!(
                "{} {id} is {}",
                kind.noun,
                text(&record, "lifecycleState")
            )));
        }
        Ok(record)
    }

    /// Applies `change` to a live record under the write lock.
    fn modify(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        change: impl FnOnce(&mut Value) -> Result<(), CloudError>,
    ) -> Result<Value, CloudError> {
        let _guard = lock();
        let record = self.live(ctx, kind, id)?;
        let mut body = record.body.clone();
        change(&mut body)?;
        self.ocids.put(ctx, record, body)
    }

    fn serial(&self) -> Vec<u8> {
        let mut bytes = self.host.ids.uuid().as_bytes().to_vec();
        // A serial number is positive.
        bytes[0] &= 0x7f;
        bytes[0] |= 0x40;
        bytes
    }

    /// `notBefore` and `notAfter` of a request, `years` or `days` long by default and inside the
    /// issuer's own validity.
    fn validity(
        &self,
        requested: &Value,
        default: Duration,
        issuer: Option<&Value>,
    ) -> Result<(OffsetDateTime, OffsetDateTime), CloudError> {
        let given = |k: &str| match &requested[k] {
            Value::Null => Ok(None),
            v => time_of(v)
                .map(Some)
                .ok_or_else(|| ocid::invalid(format!("{k} must be an RFC 3339 time"))),
        };
        let start = given("timeOfValidityNotBefore")?.unwrap_or_else(|| self.now());
        let limit = issuer.and_then(|i| time_of(&i["validity"]["timeOfValidityNotAfter"]));
        let end = match given("timeOfValidityNotAfter")? {
            Some(end) if limit.is_some_and(|l| end > l) => {
                return Err(ocid::invalid(
                    "The validity ends after the issuer's certificate does",
                ))
            }
            Some(end) => end,
            None => limit.map_or(start + default, |l| l.min(start + default)),
        };
        if end <= start {
            return Err(ocid::invalid("The validity ends before it begins"));
        }
        Ok((start, end))
    }

    /// The issuing authority's current version, and what signs with it.
    fn issuer(&self, ctx: &RequestContext, id: &str) -> Result<(Value, Value), CloudError> {
        let authority = self.active(ctx, &AUTHORITY, id)?;
        let current = version(&authority, authority["_current"].as_u64().unwrap_or(1))?.clone();
        if !current["revocationStatus"].is_null() {
            return Err(ocid::conflict(format!(
                "The current version of certificate authority {id} is revoked"
            )));
        }
        Ok((authority, current))
    }

    /// Builds a version of an authority or certificate from a `…Config` of a request.
    /// `record` holds the settings that do not change between versions.
    fn build(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        record: &Value,
        config: &Value,
    ) -> Result<Value, CloudError> {
        let config_type = text(record, "configType");
        if config_type == "IMPORTED" {
            return self.imported(config);
        }
        let authority = kind.noun == "CertificateAuthority";
        let issuer_id = text(record, "issuerCertificateAuthorityId");
        let issuer = (!issuer_id.is_empty())
            .then(|| self.issuer(ctx, issuer_id))
            .transpose()?;
        let default = if authority {
            Duration::days(3650)
        } else {
            Duration::days(90)
        };
        let (not_before, not_after) =
            self.validity(&config["validity"], default, issuer.as_ref().map(|i| &i.1))?;
        let alternative_names = &record["_alternativeNames"];
        let (key_algorithm, signature) = if authority {
            let signature = text(record, "signingAlgorithm");
            (pki::authority_key(signature)?, signature)
        } else {
            (
                text(record, "keyAlgorithm"),
                text(record, "signatureAlgorithm"),
            )
        };
        let serial = self.serial();
        let key = pki::new_key(&self.kms, key_algorithm)?;
        let profile = pki::Profile {
            subject: &record["subject"],
            alternative_names,
            leaf: (!authority).then(|| text(record, "certificateProfileType")),
            not_before,
            not_after,
            serial: &serial,
        };
        // A certificate is signed with the algorithm it names, an authority's certificate with
        // its issuer's.
        let signer = issuer.as_ref().map(|(a, v)| pki::Signer {
            subject: &a["subject"],
            key_pem: text(v, "_key"),
            signature: if authority {
                text(a, "signingAlgorithm")
            } else {
                signature
            },
        });
        let certificate = pki::issue(&profile, &key, signature, signer.as_ref())?;
        let chain = issuer
            .as_ref()
            .map(|(_, v)| format!("{}{}", text(v, "_certificate"), text(v, "_chain")))
            .unwrap_or_default();
        let serial: String = serial.iter().map(|b| format!("{b:02x}")).collect();
        let mut out = json!({
            "serialNumber": serial,
            "validity": {
                "timeOfValidityNotBefore": ts(not_before),
                "timeOfValidityNotAfter": ts(not_after),
            },
            "_certificate": certificate,
            "_chain": chain,
            "_key": key,
        });
        if let Some((_, v)) = &issuer {
            out["issuerCaVersionNumber"] = v["versionNumber"].clone();
        }
        if !authority {
            out["subjectAlternativeNames"] = alternative_names.clone();
        }
        Ok(out)
    }

    fn imported(&self, config: &Value) -> Result<Value, CloudError> {
        if !text(config, "privateKeyPemPassphrase").is_empty() {
            return Err(ocid::invalid(
                "MCLE does not support encrypted private keys",
            ));
        }
        let pem = text(config, "certificatePem");
        let parsed = x509::certificates(pem)
            .and_then(|c| x509::parse(c.first()?))
            .ok_or_else(|| ocid::invalid("certificatePem is not a PEM certificate"))?;
        let chain = text(config, "certChainPem");
        if x509::certificates(chain).is_none_or(|c| c.iter().any(|der| x509::parse(der).is_none()))
        {
            return Err(ocid::invalid("certChainPem is not a PEM certificate chain"));
        }
        if chain.trim().is_empty() {
            return Err(ocid::invalid("certChainPem is required"));
        }
        let key = pki::imported_key(text(config, "privateKeyPem"), &parsed)?;
        let names: Vec<Value> = parsed
            .dns
            .iter()
            .map(|v| json!({"type": "DNS", "value": v}))
            .chain(parsed.ips.iter().map(|v| json!({"type": "IP", "value": v})))
            .collect();
        let (key_algorithm, signature) = pki::algorithms(&parsed);
        Ok(json!({
            "serialNumber": parsed.serial,
            "validity": {
                "timeOfValidityNotBefore": ts(parsed.not_before),
                "timeOfValidityNotAfter": ts(parsed.not_after),
            },
            "subjectAlternativeNames": names,
            "_certificate": pem,
            "_chain": chain,
            "_key": key,
            "_subject": pki::subject_of(&parsed.subject),
            "_keyAlgorithm": key_algorithm,
            "_signatureAlgorithm": signature,
        }))
    }

    fn refuse_name(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        body: &Value,
    ) -> Result<(), CloudError> {
        let taken = self.ocids.all(ctx, kind, None).iter().any(|r| {
            !self.gone(r)
                && r["name"] == body["name"]
                && r["compartmentId"] == body["compartmentId"]
        });
        if taken {
            return Err(ocid::conflict(format!(
                "A {} named {} already exists",
                kind.noun, body["name"]
            )));
        }
        Ok(())
    }

    fn create(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let authority = kind.noun == "CertificateAuthority";
        for k in ["name", "compartmentId"] {
            if text(body, k).is_empty() {
                return Err(ocid::invalid(format!("{k} is required")));
            }
        }
        let config = &body[if authority {
            "certificateAuthorityConfig"
        } else {
            "certificateConfig"
        }];
        let config_type = text(config, "configType");
        let mut record = json!({
            "name": body["name"],
            "compartmentId": body["compartmentId"],
            "description": body["description"],
            "configType": config_type,
            "lifecycleState": "ACTIVE",
        });
        for k in ["freeformTags", "definedTags"] {
            if !body[k].is_null() {
                record[k] = body[k].clone();
            }
        }
        let rules = if authority {
            "certificateAuthorityRules"
        } else {
            "certificateRules"
        };
        record[rules] = if body[rules].is_null() {
            json!([])
        } else {
            body[rules].clone()
        };
        let needs_issuer = match (authority, config_type) {
            (true, "ROOT_CA_GENERATED_INTERNALLY") | (false, "IMPORTED") => false,
            (true, "SUBORDINATE_CA_ISSUED_BY_INTERNAL_CA") | (false, "ISSUED_BY_INTERNAL_CA") => {
                true
            }
            _ => {
                return Err(ocid::invalid(format!(
                    "MCLE does not support configType {config_type:?}"
                )))
            }
        };
        let issuer_id = text(config, "issuerCertificateAuthorityId");
        if needs_issuer {
            if issuer_id.is_empty() {
                return Err(ocid::invalid("issuerCertificateAuthorityId is required"));
            }
            record["issuerCertificateAuthorityId"] = json!(issuer_id);
        }
        if config_type != "IMPORTED" {
            record["subject"] = config["subject"].clone();
        }
        if authority {
            if text(body, "kmsKeyId").is_empty() {
                return Err(ocid::invalid("kmsKeyId is required"));
            }
            record["kmsKeyId"] = body["kmsKeyId"].clone();
            record["certificateRevocationListDetails"] =
                body["certificateRevocationListDetails"].clone();
            record["signingAlgorithm"] = json!(config["signingAlgorithm"]
                .as_str()
                .unwrap_or("SHA256_WITH_RSA"));
        } else if needs_issuer {
            let (issuer, _) = self.issuer(ctx, issuer_id)?;
            let signature = config["signatureAlgorithm"]
                .as_str()
                .unwrap_or(text(&issuer, "signingAlgorithm"));
            let authority_key = pki::authority_key(text(&issuer, "signingAlgorithm"))?;
            if !pki::signs(authority_key, signature) {
                return Err(ocid::invalid(format!(
                    "The issuer's key cannot sign with {signature}"
                )));
            }
            let key_algorithm = config["keyAlgorithm"].as_str().unwrap_or("RSA2048");
            pki::key_spec(key_algorithm)?;
            record["keyAlgorithm"] = json!(key_algorithm);
            record["signatureAlgorithm"] = json!(signature);
            record["certificateProfileType"] = json!(config["certificateProfileType"]
                .as_str()
                .unwrap_or("TLS_SERVER_OR_CLIENT"));
            record["_alternativeNames"] = if config["subjectAlternativeNames"].is_null() {
                json!([])
            } else {
                config["subjectAlternativeNames"].clone()
            };
        }
        self.refuse_name(ctx, kind, &record)?;
        let mut first = self.build(ctx, kind, &record, config)?;
        if config_type == "IMPORTED" {
            record["subject"] = first["_subject"].clone();
            record["keyAlgorithm"] = first["_keyAlgorithm"].clone();
            record["signatureAlgorithm"] = first["_signatureAlgorithm"].clone();
        }
        first["versionNumber"] = json!(1);
        first["versionName"] = config["versionName"].clone();
        first["timeCreated"] = json!(ts(self.now()));
        record["_versions"] = json!([first]);
        record["_current"] = json!(1);
        let _guard = lock();
        self.refuse_name(ctx, kind, &record)?;
        let record = record.as_object().cloned().unwrap_or_default();
        let created = self.ocids.create(ctx, kind, record)?;
        Ok(ocid::one(self.view(kind, &created)))
    }

    fn update(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let authority = kind.noun == "CertificateAuthority";
        let (config_key, rules) = if authority {
            ("certificateAuthorityConfig", "certificateAuthorityRules")
        } else {
            ("certificateConfig", "certificateRules")
        };
        let config = &body[config_key];
        let record = self.active(ctx, kind, id)?;
        // A new version is built before the lock: generating its key takes time.
        let next = if config.is_null() {
            None
        } else {
            let sent = text(config, "configType");
            if sent != text(&record, "configType") {
                return Err(ocid::invalid(format!(
                    "configType cannot change from {} to {sent}",
                    text(&record, "configType")
                )));
            }
            let stage = config["stage"].as_str().unwrap_or("CURRENT");
            if !["CURRENT", "PENDING"].contains(&stage) {
                return Err(ocid::invalid("stage must be CURRENT or PENDING"));
            }
            let mut built = self.build(ctx, kind, &record, config)?;
            built["versionName"] = config["versionName"].clone();
            built["timeCreated"] = json!(ts(self.now()));
            Some((built, stage == "CURRENT"))
        };
        let promoted = body["currentVersionNumber"].as_u64();
        let patched = self.modify(ctx, kind, id, |r| {
            if r["lifecycleState"] != "ACTIVE" {
                return Err(ocid::conflict("It is scheduled for deletion"));
            }
            for k in ["description", "freeformTags", "definedTags", rules] {
                if !body[k].is_null() {
                    r[k] = body[k].clone();
                }
            }
            if authority && !body["certificateRevocationListDetails"].is_null() {
                r["certificateRevocationListDetails"] =
                    body["certificateRevocationListDetails"].clone();
            }
            if let Some(n) = promoted {
                let v = version(r, n)?;
                if !v["revocationStatus"].is_null() || !v["timeOfDeletion"].is_null() {
                    return Err(ocid::conflict(format!(
                        "Version {n} is revoked or scheduled for deletion"
                    )));
                }
                promote(r, n);
            }
            if let Some((mut built, current)) = next {
                let n = versions(r).iter().map(number).max().unwrap_or(0) + 1;
                built["versionNumber"] = json!(n);
                if let Some(all) = r["_versions"].as_array_mut() {
                    all.push(built);
                }
                if current {
                    promote(r, n);
                }
            }
            Ok(())
        })?;
        Ok(ocid::one(self.view(kind, &patched)))
    }

    /// `timeOfDeletion` of a schedule request.
    fn deletion_time(&self, body: &Value) -> Result<String, CloudError> {
        let now = self.now();
        let at = match &body["timeOfDeletion"] {
            Value::Null => now + Duration::days(DEFAULT_DELETION_DAYS),
            v => time_of(v)
                .ok_or_else(|| ocid::invalid("timeOfDeletion must be an RFC 3339 time"))?,
        };
        let (min, max) = DELETION_DAYS;
        // A minute of grace for a client whose clock runs behind.
        if at < now + Duration::days(min) - Duration::minutes(1) || at > now + Duration::days(max) {
            return Err(ocid::invalid(format!(
                "timeOfDeletion must be {min} to {max} days from now"
            )));
        }
        Ok(ts(at))
    }

    fn schedule(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let at = self.deletion_time(body)?;
        let _guard = lock();
        if kind.noun == "CertificateAuthority" {
            for child in [&AUTHORITY, &CERTIFICATE] {
                let held = self.ocids.all(ctx, child, None).iter().any(|c| {
                    c["issuerCertificateAuthorityId"] == id && c["lifecycleState"] == "ACTIVE"
                });
                if held {
                    return Err(ocid::conflict(format!(
                        "Certificate authority {id} has issued {} that are not scheduled for \
                         deletion",
                        child.plural
                    )));
                }
            }
        }
        let record = self.live(ctx, kind, id)?;
        if record.body["lifecycleState"] != "ACTIVE" {
            return Err(ocid::conflict(format!("{id} is already being deleted")));
        }
        let mut changed = record.body.clone();
        changed["lifecycleState"] = json!("PENDING_DELETION");
        changed["timeOfDeletion"] = json!(at);
        self.ocids.put(ctx, record, changed)?;
        Ok(OpOutput::empty(200))
    }

    fn cancel(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<OpOutput, CloudError> {
        self.modify(ctx, kind, id, |r| {
            if r["lifecycleState"] != "PENDING_DELETION" {
                return Err(ocid::conflict(format!(
                    "{id} is not scheduled for deletion"
                )));
            }
            r["lifecycleState"] = json!("ACTIVE");
            r["timeOfDeletion"] = Value::Null;
            Ok(())
        })?;
        Ok(OpOutput::empty(200))
    }

    fn change_version(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        n: u64,
        change: impl FnOnce(bool, &mut Value) -> Result<(), CloudError>,
    ) -> Result<OpOutput, CloudError> {
        self.modify(ctx, kind, id, |r| {
            let current = r["_current"].as_u64() == Some(n);
            let v = r["_versions"]
                .as_array_mut()
                .and_then(|all| all.iter_mut().find(|v| number(v) == n))
                .ok_or_else(|| ocid::not_found("Version", &n.to_string()))?;
            change(current, v)
        })?;
        Ok(OpOutput::empty(200))
    }

    fn list(&self, ctx: &RequestContext, kind: &Kind, input: &OpInput) -> OpOutput {
        let items: Vec<Value> = self
            .ocids
            .all(ctx, kind, input.query("compartmentId"))
            .iter()
            .map(|r| self.view(kind, r))
            .filter(|v| {
                [
                    ("name", "name"),
                    ("lifecycleState", "lifecycleState"),
                    (
                        "issuerCertificateAuthorityId",
                        "issuerCertificateAuthorityId",
                    ),
                    (kind.param, "id"),
                ]
                .iter()
                .all(|(q, field)| input.query(q).is_none_or(|want| v[*field] == want))
            })
            .collect();
        OpOutput::json(json!({"items": items}))
    }

    /// The version a bundle request asks for: by number, name or stage, else the current one.
    fn chosen<'a>(record: &'a Value, input: &OpInput) -> Result<&'a Value, CloudError> {
        if let Some(n) = input.query("versionNumber") {
            return version(record, n.parse().unwrap_or(0));
        }
        let name = input
            .query("certificateVersionName")
            .or_else(|| input.query("certificateAuthorityVersionName"));
        if let Some(name) = name {
            return versions(record)
                .iter()
                .find(|v| v["versionName"] == name)
                .ok_or_else(|| ocid::not_found("Version", name));
        }
        let stage = input.query("stage").unwrap_or("CURRENT");
        versions(record)
            .iter()
            .rev()
            .find(|v| stages(record, number(v)).contains(&stage))
            .ok_or_else(|| ocid::not_found("Version", stage))
    }

    fn bundle(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let record = self.live(ctx, kind, id)?.body;
        if record["lifecycleState"] != "ACTIVE" {
            return Err(ocid::not_found(kind.noun, id));
        }
        let v = Self::chosen(&record, input)?;
        let mut out = summary(&record, v, owner(kind));
        out["certificatePem"] = v["_certificate"].clone();
        out["certChainPem"] = v["_chain"].clone();
        if kind.noun == "Certificate" {
            out["certificateName"] = record["name"].clone();
            let kind = input
                .query("certificateBundleType")
                .unwrap_or("CERTIFICATE_CONTENT_PUBLIC_ONLY");
            match kind {
                "CERTIFICATE_CONTENT_PUBLIC_ONLY" => {}
                "CERTIFICATE_CONTENT_WITH_PRIVATE_KEY" => {
                    out["privateKeyPem"] = v["_key"].clone();
                }
                other => {
                    return Err(ocid::invalid(format!(
                        "Unknown certificateBundleType {other}"
                    )))
                }
            }
            out["certificateBundleType"] = json!(kind);
        } else {
            out["certificateAuthorityName"] = record["name"].clone();
        }
        Ok(OpOutput::json(out))
    }

    fn authorities_and_certificates(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let kind = if op.contains("CertificateAuthorit") {
            &AUTHORITY
        } else {
            &CERTIFICATE
        };
        let id = input.param(kind.param).unwrap_or_default();
        let n = input
            .param(if kind.noun == "Certificate" {
                "certificateVersionNumber"
            } else {
                "certificateAuthorityVersionNumber"
            })
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0);
        let rest = op.replace(kind.plural, "#").replace(kind.noun, "#");
        Ok(match rest.as_str() {
            "Create#" => self.create(ctx, kind, &input.body)?,
            "Get#" => {
                let record = self.ocids.get(ctx, kind, id)?;
                ocid::one(self.view(kind, &record))
            }
            "List#" => self.list(ctx, kind, input),
            "Update#" => self.update(ctx, kind, id, &input.body)?,
            "Change#Compartment" => {
                let target = text(&input.body, "compartmentId");
                if target.is_empty() {
                    return Err(ocid::invalid("compartmentId is required"));
                }
                let _guard = lock();
                self.live(ctx, kind, id)?;
                self.ocids.change_compartment(ctx, kind, id, target)?;
                OpOutput::empty(200)
            }
            "Schedule#Deletion" => self.schedule(ctx, kind, id, &input.body)?,
            "Cancel#Deletion" => self.cancel(ctx, kind, id)?,
            "List#Versions" | "List#BundleVersions" => {
                let record = self.live(ctx, kind, id)?.body;
                let items: Vec<Value> = versions(&record)
                    .iter()
                    .map(|v| summary(&record, v, owner(kind)))
                    .collect();
                OpOutput::json(json!({"items": items}))
            }
            "Get#Version" => {
                let record = self.live(ctx, kind, id)?.body;
                OpOutput::json(summary(&record, version(&record, n)?, owner(kind)))
            }
            "Schedule#VersionDeletion" => {
                let at = self.deletion_time(&input.body)?;
                self.change_version(ctx, kind, id, n, |current, v| {
                    if current {
                        return Err(ocid::conflict("The current version cannot be deleted"));
                    }
                    v["timeOfDeletion"] = json!(at);
                    Ok(())
                })?
            }
            "Cancel#VersionDeletion" => self.change_version(ctx, kind, id, n, |_, v| {
                if v["timeOfDeletion"].is_null() {
                    return Err(ocid::conflict("The version is not scheduled for deletion"));
                }
                v["timeOfDeletion"] = Value::Null;
                Ok(())
            })?,
            "Revoke#Version" => {
                let now = ts(self.now());
                let reason = input.body["revocationReason"]
                    .as_str()
                    .unwrap_or("UNSPECIFIED")
                    .to_string();
                self.change_version(ctx, kind, id, n, |_, v| {
                    if !v["revocationStatus"].is_null() {
                        return Err(ocid::conflict("The version is already revoked"));
                    }
                    v["revocationStatus"] = json!({"timeRevoked": now, "revocationReason": reason});
                    Ok(())
                })?
            }
            "Get#Bundle" => self.bundle(ctx, kind, id, input)?,
            _ => return Err(CloudError::not_implemented("certificates", op)),
        })
    }

    fn ca_bundles(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param(BUNDLE.param).unwrap_or_default();
        let body = &input.body;
        let checked = |pem: &str| {
            let ok = x509::certificates(pem)
                .is_some_and(|c| !c.is_empty() && c.iter().all(|d| x509::parse(d).is_some()));
            ok.then_some(())
                .ok_or_else(|| ocid::invalid("caBundlePem must hold PEM certificates"))
        };
        let public = |mut v: Value| {
            if let Some(o) = v.as_object_mut() {
                o.remove("caBundlePem");
            }
            v
        };
        Ok(match op {
            "CreateCaBundle" => {
                for k in ["name", "compartmentId"] {
                    if text(body, k).is_empty() {
                        return Err(ocid::invalid(format!("{k} is required")));
                    }
                }
                checked(text(body, "caBundlePem"))?;
                let mut record = Map::new();
                for k in [
                    "name",
                    "compartmentId",
                    "description",
                    "caBundlePem",
                    "freeformTags",
                    "definedTags",
                ] {
                    if !body[k].is_null() {
                        record.insert(k.into(), body[k].clone());
                    }
                }
                let _guard = lock();
                self.refuse_name(ctx, &BUNDLE, body)?;
                ocid::one(public(self.ocids.create(ctx, &BUNDLE, record)?))
            }
            // The retrieval API reads the same path and needs the PEM.
            "GetCaBundle" => ocid::one(self.ocids.get(ctx, &BUNDLE, id)?),
            "ListCaBundles" => {
                let items: Vec<Value> = self
                    .ocids
                    .list(ctx, &BUNDLE, input)
                    .into_iter()
                    .filter(|v| input.query(BUNDLE.param).is_none_or(|w| v["id"] == w))
                    .map(public)
                    .collect();
                OpOutput::json(json!({"items": items}))
            }
            "UpdateCaBundle" => {
                if !body["caBundlePem"].is_null() {
                    checked(text(body, "caBundlePem"))?;
                }
                let patched = self.modify(ctx, &BUNDLE, id, |r| {
                    for k in ["description", "caBundlePem", "freeformTags", "definedTags"] {
                        if !body[k].is_null() {
                            r[k] = body[k].clone();
                        }
                    }
                    Ok(())
                })?;
                ocid::one(public(patched))
            }
            "DeleteCaBundle" => {
                let _guard = lock();
                self.ocids.delete(ctx, &BUNDLE, id)?;
                OpOutput::empty(204)
            }
            "ChangeCaBundleCompartment" => {
                let target = text(body, "compartmentId");
                if target.is_empty() {
                    return Err(ocid::invalid("compartmentId is required"));
                }
                let _guard = lock();
                self.live(ctx, &BUNDLE, id)?;
                self.ocids.change_compartment(ctx, &BUNDLE, id, target)?;
                OpOutput::empty(200)
            }
            _ => return Err(CloudError::not_implemented("certificates", op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Certificates {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.contains("CaBundle") {
            self.ca_bundles(ctx, meta.name, &input)
        } else {
            self.authorities_and_certificates(ctx, meta.name, &input)
        }
    }
}
