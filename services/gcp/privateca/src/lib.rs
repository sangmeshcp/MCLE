#![forbid(unsafe_code)]
//! Certificate Authority Service: CA pools, authorities that hold real keys, and the
//! certificates they sign and revoke.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

mod authority;
mod certificates;
mod profile;
mod publish;

use mcle_cloud_gcp::aip::{self, invalid, precondition, Kind, Records, Rules};
use mcle_cloud_gcp::iam;
use mcle_engine_kms::KmsEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const PACKAGE: &str = "google.cloud.security.privateca.v1";

static POOL: Kind = Kind {
    collection: "caPools",
    id_query: "caPoolId",
    lro: Some("CaPool"),
    output_only: &[],
    immutable: &["tier"],
    timestamps: false,
};

static AUTHORITY: Kind = Kind {
    collection: "certificateAuthorities",
    id_query: "certificateAuthorityId",
    lro: Some("CertificateAuthority"),
    output_only: &[
        "state",
        "tier",
        "pemCaCertificates",
        "caCertificateDescriptions",
        "accessUrls",
        "createTime",
        "updateTime",
        "deleteTime",
        "expireTime",
        "satisfiesPzs",
        "satisfiesPzi",
    ],
    immutable: &[
        "type",
        "config",
        "lifetime",
        "keySpec",
        "subordinateConfig",
        "gcsBucket",
        "userDefinedAccessUrls",
    ],
    timestamps: true,
};

static CERTIFICATE: Kind = Kind {
    collection: "certificates",
    id_query: "certificateId",
    lro: None,
    output_only: &[
        "issuerCertificateAuthority",
        "pemCertificate",
        "certificateDescription",
        "pemCertificateChain",
        "revocationDetails",
        "createTime",
        "updateTime",
    ],
    immutable: &[
        "pemCsr",
        "config",
        "lifetime",
        "certificateTemplate",
        "subjectMode",
        "requestedNotBeforeTime",
    ],
    timestamps: true,
};

static TEMPLATE: Kind = Kind {
    collection: "certificateTemplates",
    id_query: "certificateTemplateId",
    lro: Some("CertificateTemplate"),
    output_only: &["createTime", "updateTime"],
    immutable: &[],
    timestamps: true,
};

static LIST: Kind = Kind {
    collection: "certificateRevocationLists",
    id_query: "",
    lro: None,
    output_only: &[],
    immutable: &[],
    timestamps: true,
};

/// 1 to 63 letters, digits, hyphens and underscores.
fn check_id(name: &str) -> Result<(), CloudError> {
    let id = name.rsplit('/').next().unwrap_or_default();
    let ok = (1..=63).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then_some(())
        .ok_or_else(|| invalid(format!("Invalid resource id '{id}'.")))
}

/// The first `n` segments of a resource name.
fn prefix(name: &str, n: usize) -> String {
    name.split('/').take(n).collect::<Vec<_>>().join("/")
}

struct Cas {
    host: Host,
    records: Records,
    /// The private key of each authority, by its name.
    keys: Store<Value>,
    kms: KmsEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Cas {
        host: host.clone(),
        records: Records::new(host, "gcp-privateca", "gcp-privateca-operations", PACKAGE),
        keys: Store::new(host.state.clone(), "gcp-privateca-keys"),
        kms: KmsEngine::new(host),
    })
}

impl Cas {
    /// A finished operation whose response is `body`, a `message`.
    fn done(
        &self,
        sb: &SandboxId,
        name: &str,
        verb: &str,
        message: &str,
        mut body: Value,
    ) -> Result<OpOutput, CloudError> {
        body["@type"] = json!(format!("type.googleapis.com/{PACKAGE}.{message}"));
        self.records
            .operation(sb, name, verb, body)
            .map(OpOutput::json)
    }

    fn check_template(body: &Value) -> Result<(), CloudError> {
        profile::check_x509(&body["predefinedValues"])?;
        profile::seconds(&body["maximumLifetime"], "maximumLifetime")?;
        Self::check_identity(&body["identityConstraints"])
    }

    fn check_identity(constraints: &Value) -> Result<(), CloudError> {
        if !constraints["celExpression"]["expression"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
        {
            return Err(invalid("MCLE does not evaluate celExpression."));
        }
        Ok(())
    }

    fn check_pool(body: &mut Value) -> Result<(), CloudError> {
        if !matches!(body["tier"].as_str(), Some("ENTERPRISE" | "DEVOPS")) {
            return Err(invalid("tier must be ENTERPRISE or DEVOPS."));
        }
        if !body["encryptionSpec"].is_null() {
            return Err(invalid("MCLE does not support encryptionSpec."));
        }
        let publishing = &body["publishingOptions"];
        if publishing["publishCrl"] == true && body["tier"] == "DEVOPS" {
            return Err(invalid(
                "A DevOps tier CA pool does not revoke certificates, so it publishes no CRL.",
            ));
        }
        if !matches!(
            publishing["encodingFormat"].as_str(),
            None | Some("PEM" | "DER" | "ENCODING_FORMAT_UNSPECIFIED")
        ) {
            return Err(invalid(
                "publishingOptions.encodingFormat must be PEM or DER.",
            ));
        }
        let policy = &body["issuancePolicy"];
        profile::check_x509(&policy["baselineValues"])?;
        profile::seconds(&policy["maximumLifetime"], "maximumLifetime")?;
        if profile::seconds(&policy["backdateDuration"], "backdateDuration")?
            .is_some_and(|s| s > 48 * 3600)
        {
            return Err(invalid("backdateDuration cannot exceed 48 hours."));
        }
        Self::check_identity(&policy["identityConstraints"])
    }

    fn policy_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let name = iam::resource_name(input);
        self.records.require(&ctx.sandbox, &name)?;
        iam::serve_policy_op(&self.host, ctx, op, &name, input)
            .unwrap_or_else(|| Err(CloudError::not_implemented("privateca", op)))
    }

    /// `certificates.get`, `list` and `patch`, which only an Enterprise pool keeps.
    fn tracked(&self, sb: &SandboxId, name: &str) -> Result<(), CloudError> {
        let pool = prefix(name, 6);
        if pool.contains("/-") {
            return Ok(());
        }
        match self.records.require(sb, &pool)?["tier"] == "DEVOPS" {
            true => Err(precondition(
                "Certificates of a DevOps tier CA pool are not tracked.",
            )),
            false => Ok(()),
        }
    }
}

impl Rules for Cas {
    fn create(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        check_id(name)?;
        profile::prune(body);
        match kind.collection {
            "caPools" => Self::check_pool(body),
            "certificateTemplates" => Self::check_template(body),
            "certificateAuthorities" => self.new_authority(ctx, name, body),
            _ => Ok(()),
        }
    }

    fn update(
        &self,
        _ctx: &RequestContext,
        kind: &Kind,
        _name: &str,
        _old: &Value,
        new: &mut Value,
    ) -> Result<(), CloudError> {
        profile::prune(new);
        match kind.collection {
            "caPools" => Self::check_pool(new),
            "certificateTemplates" => Self::check_template(new),
            _ => Ok(()),
        }
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        _input: &OpInput,
    ) -> Result<(), CloudError> {
        if kind.collection == "caPools" {
            let sb = &ctx.sandbox;
            if !self
                .records
                .list(sb, &format!("{name}/certificateAuthorities"))
                .is_empty()
            {
                return Err(precondition(
                    "The CA pool still has certificate authorities, including deleted ones that \
                     can be undeleted.",
                ));
            }
            for (certificate, _) in self.records.list(sb, &format!("{name}/certificates")) {
                self.records.remove(sb, &certificate);
            }
            iam::remove_names(&self.host, sb, name);
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Cas {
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
        let op = meta.name;
        if op.starts_with("projects.locations.operations.") {
            return self.records.operations_op(ctx, op, &input);
        }
        if op.ends_with("IamPolicy") || op.ends_with(".testIamPermissions") {
            return self.policy_op(ctx, op, &input);
        }
        self.purge_deleted(ctx);
        let mut segments = op.rsplit('.');
        let verb = segments.next().unwrap_or_default();
        let collection = segments.next().unwrap_or_default();
        let name = aip::name_of(op, &input);
        match (collection, verb) {
            ("caPools", "fetchCaCerts") => self.fetch_ca_certs(ctx, &name),
            ("certificateAuthorities", "create") => {
                if let Some(bucket) = input.body["gcsBucket"].as_str().filter(|b| !b.is_empty()) {
                    self.require_bucket(ctx, bucket).await?;
                }
                let id = mcle_cloud_gcp::query(&input, AUTHORITY.id_query).unwrap_or_default();
                let authority = format!("{name}/certificateAuthorities/{id}");
                let out = self.records.serve(ctx, op, &input, &AUTHORITY, self)?;
                if let Err(e) = self.publish(ctx, &authority).await {
                    let _guard = self.records.lock();
                    self.remove_authority(&ctx.sandbox, &authority);
                    return Err(e);
                }
                Ok(out)
            }
            ("certificateAuthorities", "activate") => {
                let before = self.records.get(&ctx.sandbox, &name);
                let out = self.activate(ctx, &name, &input.body)?;
                if let Err(e) = self.publish(ctx, &name).await {
                    if let Some(before) = before {
                        self.records.put(&ctx.sandbox, &name, &before)?;
                    }
                    return Err(e);
                }
                Ok(out)
            }
            ("certificateAuthorities", "enable" | "disable" | "undelete") => {
                self.transition(ctx, &name, verb)
            }
            ("certificateAuthorities", "fetch") => self.fetch_request(ctx, &name),
            ("certificateAuthorities", "delete") => self.delete_authority(ctx, &name, &input),
            ("certificates", "create") => self.issue(ctx, &name, &input),
            ("certificates", "revoke") => {
                let (out, issuer) = self.revoke(ctx, &name, &input.body)?;
                // The revocation stands whether or not the list can be written now; as in
                // the cloud, publication follows it, and the next one carries the entry.
                let _ = self.publish(ctx, &issuer).await;
                Ok(out)
            }
            ("certificates", "get" | "list" | "patch") => {
                self.tracked(&ctx.sandbox, &name)?;
                self.records.serve(ctx, op, &input, &CERTIFICATE, self)
            }
            ("certificateRevocationLists", _) => self.records.serve(ctx, op, &input, &LIST, self),
            ("caPools", "patch") => {
                let out = self.records.serve(ctx, op, &input, &POOL, self)?;
                self.republish_pool(ctx, &name).await?;
                Ok(out)
            }
            ("caPools", _) => self.records.serve(ctx, op, &input, &POOL, self),
            ("certificateAuthorities", _) => self.records.serve(ctx, op, &input, &AUTHORITY, self),
            ("certificateTemplates", _) => self.records.serve(ctx, op, &input, &TEMPLATE, self),
            _ => Err(CloudError::not_implemented("privateca", op)),
        }
    }
}
