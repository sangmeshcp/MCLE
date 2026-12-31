#![forbid(unsafe_code)]
//! Certificate Manager. Resources are records; nothing is issued or served. A Google-managed
//! certificate becomes active once the records of its DNS authorizations are published.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

mod x509;

use mcle_cloud_gcp::aip::{self, exists, invalid, precondition, Kind, Records, Rules};
use mcle_cloud_gcp::ts;
use mcle_engine_dns::{DnsEngine, Lookup};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const fn kind(
    collection: &'static str,
    id_query: &'static str,
    message: &'static str,
    output_only: &'static [&'static str],
    immutable: &'static [&'static str],
) -> Kind {
    Kind {
        collection,
        id_query,
        lro: Some(message),
        output_only,
        immutable,
        timestamps: true,
    }
}

static KINDS: [Kind; 6] = [
    kind(
        "certificates",
        "certificateId",
        "Certificate",
        &["expireTime", "sanDnsnames", "pemCertificate", "usedBy"],
        &["managed", "managedIdentity", "scope"],
    ),
    kind(
        "certificateMaps",
        "certificateMapId",
        "CertificateMap",
        &["gclbTargets"],
        &[],
    ),
    kind(
        "certificateMapEntries",
        "certificateMapEntryId",
        "CertificateMapEntry",
        &["state"],
        &["hostname", "matcher"],
    ),
    kind(
        "dnsAuthorizations",
        "dnsAuthorizationId",
        "DnsAuthorization",
        &["dnsResourceRecord"],
        &["domain", "type"],
    ),
    kind("trustConfigs", "trustConfigId", "TrustConfig", &[], &[]),
    kind(
        "certificateIssuanceConfigs",
        "certificateIssuanceConfigId",
        "CertificateIssuanceConfig",
        &[],
        &[
            "certificateAuthorityConfig",
            "keyAlgorithm",
            "lifetime",
            "rotationWindowPercentage",
        ],
    ),
];

/// A reference to another resource, with or without the service's full-name prefix.
fn referenced(v: &Value) -> &str {
    let name = v.as_str().unwrap_or_default();
    name.strip_prefix("//certificatemanager.googleapis.com/")
        .unwrap_or(name)
}

fn references(list: &Value) -> impl Iterator<Item = &str> {
    list.as_array().into_iter().flatten().map(referenced)
}

/// `projects/p/locations/l` of a resource name.
fn location(name: &str) -> String {
    name.split('/').take(4).collect::<Vec<_>>().join("/")
}

fn valid_domain(domain: &str) -> bool {
    let name = domain.strip_prefix("*.").unwrap_or(domain);
    name.len() <= 253
        && name.contains('.')
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

struct CertificateManager {
    records: Records,
    dns: DnsEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CertificateManager {
        records: Records::new(
            host,
            "gcp-certificatemanager",
            "gcp-certificatemanager-operations",
            "google.cloud.certificatemanager.v1",
        ),
        dns: DnsEngine::new(host),
        host: host.clone(),
    })
}

impl CertificateManager {
    fn self_managed(&self, body: &mut Value) -> Result<(), CloudError> {
        let pem = body["selfManaged"]["pemCertificate"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let key = body["selfManaged"]["pemPrivateKey"]
            .as_str()
            .unwrap_or_default();
        if !key.contains("PRIVATE KEY-----") {
            return Err(invalid(
                "selfManaged.pemPrivateKey must be a PEM private key.",
            ));
        }
        let parsed = x509::parse(&pem).ok_or_else(|| {
            invalid("selfManaged.pemCertificate must be a PEM X.509 certificate.")
        })?;
        if parsed.not_after <= self.host.clock.now() {
            return Err(invalid("The certificate has expired."));
        }
        body["pemCertificate"] = json!(pem);
        body["sanDnsnames"] = json!(parsed.dns_names);
        body["expireTime"] = json!(ts(parsed.not_after));
        body["selfManaged"] = json!({});
        Ok(())
    }

    fn check_managed(
        &self,
        ctx: &RequestContext,
        name: &str,
        managed: &Value,
    ) -> Result<(), CloudError> {
        let domains: Vec<&str> = managed["domains"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if domains.is_empty() || domains.len() > 100 || !domains.iter().all(|d| valid_domain(d)) {
            return Err(invalid("managed.domains must list 1 to 100 domain names."));
        }
        let mut authorized = Vec::new();
        for reference in references(&managed["dnsAuthorizations"]) {
            let found = self
                .records
                .require(&ctx.sandbox, reference)
                .map_err(|_| precondition(format!("DnsAuthorization {reference} not found.")))?;
            if location(reference) != location(name) {
                return Err(invalid(
                    "A DNS authorization must be in the certificate's project and location.",
                ));
            }
            authorized.push(found["domain"].as_str().unwrap_or_default().to_string());
        }
        for domain in &domains {
            let base = domain.strip_prefix("*.").unwrap_or(domain);
            let covered = authorized.iter().any(|a| a == base);
            if !covered && (!authorized.is_empty() || domain.starts_with("*.")) {
                return Err(invalid(format!(
                    "No DNS authorization covers the domain {domain}."
                )));
            }
        }
        let config = referenced(&managed["issuanceConfig"]);
        if !config.is_empty() && self.records.get(&ctx.sandbox, config).is_none() {
            return Err(precondition(format!(
                "CertificateIssuanceConfig {config} not found."
            )));
        }
        Ok(())
    }

    /// Whether the CNAME of `authorization` is served by a zone of the sandbox.
    fn published(&self, ctx: &RequestContext, authorization: &Value) -> bool {
        let record = &authorization["dnsResourceRecord"];
        let name = record["name"].as_str().unwrap_or_default();
        let wanted = record["data"].as_str().unwrap_or_default();
        match self.dns.resolve(&ctx.sandbox, name, "CNAME") {
            Lookup::Answer(records, _) => records
                .iter()
                .any(|r| r.values.iter().any(|v| v.eq_ignore_ascii_case(wanted))),
            _ => false,
        }
    }

    fn certificates_using(&self, ctx: &RequestContext, field: &str, name: &str) -> bool {
        let collection = format!("{}/certificates", location(name));
        self.records
            .list(&ctx.sandbox, &collection)
            .iter()
            .any(|(_, c)| {
                let used = &c["managed"][field];
                referenced(used) == name || references(used).any(|r| r == name)
            })
    }

    fn check_entry(&self, ctx: &RequestContext, body: &Value) -> Result<(), CloudError> {
        let certificates: Vec<&str> = references(&body["certificates"]).collect();
        if certificates.is_empty() || certificates.len() > 4 {
            return Err(invalid("certificates must list 1 to 4 certificates."));
        }
        for c in certificates {
            if self.records.get(&ctx.sandbox, c).is_none() {
                return Err(precondition(format!("Certificate {c} not found.")));
            }
        }
        Ok(())
    }

    fn check_trust(body: &Value) -> Result<(), CloudError> {
        let stores = body["trustStores"].as_array().into_iter().flatten();
        let pems = stores
            .flat_map(|s| ["trustAnchors", "intermediateCas"].map(|k| &s[k]))
            .chain([&body["allowlistedCertificates"]])
            .filter_map(Value::as_array)
            .flatten();
        for entry in pems {
            if entry["pemCertificate"]
                .as_str()
                .and_then(x509::parse)
                .is_none()
            {
                return Err(invalid("pemCertificate must be a PEM X.509 certificate."));
            }
        }
        Ok(())
    }
}

impl Rules for CertificateManager {
    fn create(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        aip::check_id(name.rsplit('/').next().unwrap_or_default())?;
        let sb = &ctx.sandbox;
        match kind.collection {
            "certificates" => match (body.get("selfManaged"), body.get("managed")) {
                (Some(_), None) if body.get("managedIdentity").is_none() => {
                    self.self_managed(body)?
                }
                (None, Some(managed)) if body.get("managedIdentity").is_none() => {
                    self.check_managed(ctx, name, managed)?
                }
                _ => {
                    return Err(invalid(
                        "Exactly one of selfManaged and managed is required; MCLE does not \
                         support managed identity certificates.",
                    ))
                }
            },
            "certificateMapEntries" => {
                let host = body["hostname"].as_str().unwrap_or_default().to_string();
                let primary = body["matcher"] == "PRIMARY";
                if host.is_empty() != primary {
                    return Err(invalid("Exactly one of hostname and matcher is required."));
                }
                if !primary && !valid_domain(&host) {
                    return Err(invalid(format!("Invalid hostname {host}.")));
                }
                self.check_entry(ctx, body)?;
                let map = name.rsplitn(3, '/').nth(2).unwrap_or_default();
                let siblings = self
                    .records
                    .list(sb, &format!("{map}/certificateMapEntries"));
                if siblings.iter().any(|(_, e)| {
                    e["hostname"] == body["hostname"] && e["matcher"] == body["matcher"]
                }) {
                    return Err(exists(name));
                }
                body["state"] = json!("ACTIVE");
            }
            "dnsAuthorizations" => {
                let domain = body["domain"].as_str().unwrap_or_default().to_string();
                if !valid_domain(&domain) || domain.starts_with('*') {
                    return Err(invalid("domain must be a domain name without a wildcard."));
                }
                let per_project = match body["type"].as_str() {
                    None | Some("TYPE_UNSPECIFIED" | "FIXED_RECORD") => false,
                    Some("PER_PROJECT_RECORD") => true,
                    Some(other) => return Err(invalid(format!("Invalid type {other}."))),
                };
                let collection = format!("{}/dnsAuthorizations", location(name));
                if self
                    .records
                    .list(sb, &collection)
                    .iter()
                    .any(|(_, a)| a["domain"] == body["domain"] && a["type"] == body["type"])
                {
                    return Err(exists(name));
                }
                if body["type"].is_null() {
                    body["type"] = json!("FIXED_RECORD");
                }
                let label = match per_project {
                    true => format!("_acme-challenge_{}", self.host.ids.hex(8)),
                    false => "_acme-challenge".into(),
                };
                body["dnsResourceRecord"] = json!({
                    "name": format!("{label}.{domain}."),
                    "type": "CNAME",
                    "data": format!("{}.1.authorize.certificatemanager.goog.", self.host.ids.uuid()),
                });
            }
            "trustConfigs" => {
                Self::check_trust(body)?;
                body["etag"] = json!(self.host.ids.hex(16));
            }
            "certificateIssuanceConfigs" => {
                let pool = &body["certificateAuthorityConfig"]["certificateAuthorityServiceConfig"]
                    ["caPool"];
                if pool.as_str().is_none_or(str::is_empty) {
                    return Err(invalid(
                        "certificateAuthorityConfig.certificateAuthorityServiceConfig.caPool \
                         is required.",
                    ));
                }
                if !matches!(
                    body["keyAlgorithm"].as_str(),
                    Some("RSA_2048" | "ECDSA_P256")
                ) {
                    return Err(invalid("keyAlgorithm must be RSA_2048 or ECDSA_P256."));
                }
                let window = body["rotationWindowPercentage"].as_i64();
                if !window.is_some_and(|w| (1..=99).contains(&w)) {
                    return Err(invalid("rotationWindowPercentage must be 1 to 99."));
                }
                let lifetime = body["lifetime"]
                    .as_str()
                    .and_then(|l| l.strip_suffix('s'))
                    .and_then(|l| l.parse::<u64>().ok());
                if !lifetime.is_some_and(|l| (21 * 86400..=30 * 86400).contains(&l)) {
                    return Err(invalid("lifetime must be between 21 and 30 days."));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn update(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        _name: &str,
        old: &Value,
        new: &mut Value,
    ) -> Result<(), CloudError> {
        match kind.collection {
            "certificates" if old["selfManaged"] != new["selfManaged"] => {
                if old.get("selfManaged").is_none() {
                    return Err(invalid("A managed certificate cannot become self-managed."));
                }
                self.self_managed(new)?;
            }
            "certificateMapEntries" => self.check_entry(ctx, new)?,
            "trustConfigs" => {
                Self::check_trust(new)?;
                new["etag"] = json!(self.host.ids.hex(16));
            }
            _ => {}
        }
        Ok(())
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let in_use = match kind.collection {
            "certificates" => {
                let entries = format!("{}/certificateMaps/-/certificateMapEntries", location(name));
                self.records
                    .list(sb, &entries)
                    .iter()
                    .any(|(_, e)| references(&e["certificates"]).any(|c| c == name))
            }
            "certificateMaps" => !self
                .records
                .list(sb, &format!("{name}/certificateMapEntries"))
                .is_empty(),
            "dnsAuthorizations" => self.certificates_using(ctx, "dnsAuthorizations", name),
            "certificateIssuanceConfigs" => self.certificates_using(ctx, "issuanceConfig", name),
            "trustConfigs" => {
                aip::check_etag(&self.records.require(sb, name)?, input.query("etag"))?;
                false
            }
            _ => false,
        };
        match in_use {
            true => Err(precondition(format!(
                "Resource '{name}' is in use and cannot be deleted."
            ))),
            false => Ok(()),
        }
    }

    fn view(&self, ctx: &RequestContext, kind: &Kind, body: &mut Value) {
        if kind.collection != "certificates" || body.get("managed").is_none() {
            return;
        }
        let authorizations: Vec<Value> = references(&body["managed"]["dnsAuthorizations"])
            .filter_map(|r| self.records.get(&ctx.sandbox, r))
            .collect();
        let active =
            !authorizations.is_empty() && authorizations.iter().all(|a| self.published(ctx, a));
        body["managed"]["state"] = json!(if active { "ACTIVE" } else { "PROVISIONING" });
        let info: Vec<Value> = body["managed"]["domains"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| {
                json!({"domain": d, "state": if active { "AUTHORIZED" } else { "AUTHORIZING" }})
            })
            .collect();
        body["managed"]["authorizationAttemptInfo"] = json!(info);
        if active {
            body["sanDnsnames"] = body["managed"]["domains"].clone();
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CertificateManager {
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
        if meta.name.starts_with("projects.locations.operations.") {
            return self.records.operations_op(ctx, meta.name, &input);
        }
        let collection = meta.name.rsplit('.').nth(1).unwrap_or_default();
        match KINDS.iter().find(|k| k.collection == collection) {
            Some(kind) => self.records.serve(ctx, meta.name, &input, kind, self),
            None => Err(CloudError::not_implemented("certificatemanager", meta.name)),
        }
    }
}
