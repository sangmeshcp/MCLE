#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_cloud_oci::ocid::{self, defaults, Kind};
use mcle_cloud_oci::secrets::{self as vs, VaultSecrets, SECRET};
use mcle_cloud_oci::ts;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// Key Management records this service checks secrets against.
static VAULT: Kind = Kind::new("Vault", "Vaults", "vaultId", "vault", "ACTIVE");
static KEY: Kind = Kind::new("Key", "Keys", "keyId", "key", "ENABLED");

/// Vault secrets; their versions are on the secrets engine (`mcle_cloud_oci::secrets`).
pub struct Vault {
    s: VaultSecrets,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Vault {
        s: VaultSecrets::new(host),
        host: host.clone(),
    })
}

fn fill(_kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    defaults(
        b,
        json!({"description": null, "isAutoGenerationEnabled": false, "rotationConfig": null, "secretRules": [], "metadata": null, "lastRotationTime": null, "nextRotationTime": null, "rotationStatus": "NOT_ENABLED", "timeOfDeletion": null, "timeOfCurrentVersionExpiry": null, "replicationConfig": null, "isReplica": false, "sourceRegionInformation": null, "secretGenerationContext": null}),
    );
    Ok(())
}

impl Vault {
    /// Records the CURRENT version's number on the secret.
    fn sync_current(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let n = self.s.current_number(ctx, id);
        self.s
            .ocids
            .update(ctx, &SECRET, id, &json!({"currentVersionNumber": n}))
    }

    fn create_secret(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let s = Value::Object(b.clone());
        let o = &self.s.ocids;
        o.get(ctx, &VAULT, s["vaultId"].as_str().unwrap_or_default())?;
        o.get(ctx, &KEY, s["keyId"].as_str().unwrap_or_default())?;
        o.refuse_duplicate(ctx, &SECRET, &s, "secretName", "vaultId")?;
        let mut content = b.remove("secretContent").unwrap_or(Value::Null);
        let generate = b.remove("enableAutoGeneration") == Some(json!(true));
        if generate {
            if !content.is_null() {
                return Err(ocid::invalid(
                    "secretContent cannot be given with automatic generation.",
                ));
            }
            content = self.generate(&s["secretGenerationContext"])?;
            b.insert("isAutoGenerationEnabled".into(), json!(true));
        }
        if content.is_null() {
            return Err(ocid::invalid("secretContent is required."));
        }
        content["stage"] = json!(vs::CURRENT);
        fill(&SECRET, &mut b)?;
        let secret = o.create(ctx, &SECRET, b)?;
        let id = secret["id"].as_str().unwrap_or_default().to_string();
        if let Err(e) = self.s.add(ctx, &id, &content) {
            let _ = o.delete(ctx, &SECRET, &id);
            return Err(e);
        }
        self.sync_current(ctx, &id).map(ocid::one)
    }

    /// New content for a secret with automatic generation.
    fn generate(&self, context: &Value) -> Result<Value, CloudError> {
        let template = context["generationTemplate"].as_str().unwrap_or_default();
        let value = match context["generationType"].as_str() {
            Some("PASSPHRASE") => {
                let n = context["passphraseLength"].as_u64().unwrap_or(32);
                if !(8..=128).contains(&n) {
                    return Err(ocid::invalid("passphraseLength must be between 8 and 128."));
                }
                // One of each character class, as password rules ask.
                format!("aZ1#{}", self.host.ids.hex(n as usize - 4))
            }
            Some("BYTES") => self
                .host
                .ids
                .hex(if template.contains("1024") { 256 } else { 128 }),
            _ => {
                return Err(ocid::invalid(
                    "MCLE generates only PASSPHRASE and BYTES secrets.",
                ))
            }
        };
        let value = match context["secretTemplate"].as_str() {
            Some(t) if !t.is_empty() => t.replace("%GENERATED_SECRET%", &value),
            _ => value,
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(value);
        Ok(json!({"contentType": "BASE64", "content": encoded}))
    }

    /// A rotation that completes at once. Only generated secrets can rotate here: rotating
    /// through a target system needs that system.
    fn rotate(&self, ctx: &RequestContext, id: &str) -> Result<OpOutput, CloudError> {
        let secret = self.s.active(ctx, id)?;
        if secret["isAutoGenerationEnabled"] != true {
            return Err(ocid::invalid(
                "MCLE rotates only secrets with automatic generation.",
            ));
        }
        let mut content = self.generate(&secret["secretGenerationContext"])?;
        content["stage"] = json!(vs::CURRENT);
        self.s.add(ctx, id, &content)?;
        let now = ts(self.s.now());
        self.s
            .ocids
            .update(ctx, &SECRET, id, &json!({"lastRotationTime": now}))?;
        self.sync_current(ctx, id)?;
        Ok(OpOutput::empty(200))
    }

    fn update_secret(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let id = input.param("secretId").unwrap_or_default();
        self.s.active(ctx, id)?;
        let mut patch = input.body.clone();
        let (content, promote) = match patch.as_object_mut() {
            Some(m) => (
                m.remove("secretContent").filter(|c| !c.is_null()),
                m.remove("currentVersionNumber").and_then(|n| n.as_u64()),
            ),
            None => (None, None),
        };
        if let Some(n) = promote {
            self.s.promote(ctx, id, n)?;
        }
        if let Some(c) = content {
            self.s.add(ctx, id, &c)?;
        }
        self.s.ocids.update(ctx, &SECRET, id, &patch)?;
        self.sync_current(ctx, id).map(ocid::one)
    }

    fn schedule_deletion(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        cancel: bool,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("secretId").unwrap_or_default();
        let s = self.s.secret(ctx, id)?;
        let (from, to, when) = if cancel {
            ("PENDING_DELETION", "ACTIVE", Value::Null)
        } else {
            let t = vs::deletion_time(&input.body, self.s.now())?;
            let when = match &input.body["timeOfDeletion"] {
                Value::String(s) => json!(s),
                _ => json!(ts(t)),
            };
            ("ACTIVE", "PENDING_DELETION", when)
        };
        if s["lifecycleState"] != from {
            return Err(ocid::conflict(format!(
                "The secret {id} is in lifecycle state {} and must be {from}.",
                s["lifecycleState"].as_str().unwrap_or_default()
            )));
        }
        self.s.ocids.modify(ctx, &SECRET, id, |b| {
            b["lifecycleState"] = json!(to);
            b["timeOfDeletion"] = when;
            Ok(())
        })?;
        Ok(OpOutput::empty(200))
    }

    fn list_secrets(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let bad = |m: &str| CloudError::invalid(m).with_code("InvalidParameter");
        let compartment = input
            .query("compartmentId")
            .filter(|c| !c.is_empty())
            .ok_or_else(|| bad("compartmentId is required").with_code("MissingParameter"))?;
        let number = |name: &str| match input.query(name) {
            None => Ok(None),
            Some(v) => v
                .parse::<usize>()
                .map(Some)
                .map_err(|_| bad(&format!("Invalid {name}: {v}"))),
        };
        let (limit, skip) = (number("limit")?, number("page")?.unwrap_or(0));
        if limit == Some(0) {
            return Err(bad("limit must be at least 1"));
        }
        // Lets due deletions take effect first.
        self.s.all(ctx);
        let mut all = self.s.ocids.all(ctx, &SECRET, Some(compartment));
        all.retain(|s| {
            [
                ("name", "secretName"),
                ("vaultId", "vaultId"),
                ("lifecycleState", "lifecycleState"),
            ]
            .iter()
            .all(|(q, field)| input.query(q).is_none_or(|want| s[*field] == want))
        });
        let by_name = input.query("sortBy") == Some("NAME");
        let key = |s: &Value| {
            let field = if by_name { "secretName" } else { "timeCreated" };
            s[field].as_str().unwrap_or_default().to_string()
        };
        all.sort_by_key(&key);
        // OCI lists by time newest first and by name from A.
        let descending = input.query("sortOrder").map_or(!by_name, |o| o == "DESC");
        if descending {
            all.reverse();
        }
        let total = all.len();
        let items: Vec<Value> = all
            .into_iter()
            .skip(skip)
            .take(limit.unwrap_or(usize::MAX))
            .collect();
        let end = skip.saturating_add(items.len());
        let out = OpOutput::json(Value::Array(items));
        Ok(if limit.is_some() && end < total {
            out.with_header("opc-next-page", end.to_string())
        } else {
            out
        })
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let secret = input.param("secretId").unwrap_or_default();
        let number = input.param("secretVersionNumber").unwrap_or_default();
        match op {
            "CreateSecret" => self.create_secret(ctx, input),
            "RotateSecret" => self.rotate(ctx, secret),
            "CancelSecretRotation" => {
                self.s.active(ctx, secret)?;
                Err(ocid::conflict("The secret has no rotation in progress."))
            }
            "ChangeSecretCompartment" => {
                self.s.secret(ctx, secret)?;
                let target = input.body["compartmentId"].as_str().unwrap_or_default();
                self.s
                    .ocids
                    .change_compartment(ctx, &SECRET, secret, target)?;
                Ok(OpOutput::empty(200))
            }
            "UpdateSecret" => self.update_secret(ctx, input),
            "GetSecret" => self.s.secret(ctx, secret).map(ocid::one),
            "ScheduleSecretDeletion" => self.schedule_deletion(ctx, input, false),
            "CancelSecretDeletion" => self.schedule_deletion(ctx, input, true),
            "ListSecretVersions" => {
                self.s.secret(ctx, secret)?;
                let v = self.s.versions(ctx, secret);
                let out = vs::live(&v)
                    .rev()
                    .map(|v| vs::version_summary(secret, v))
                    .collect();
                Ok(OpOutput::json(Value::Array(out)))
            }
            "GetSecretVersion" => {
                self.s.secret(ctx, secret)?;
                let v = self.s.versions(ctx, secret);
                vs::select(&v, Some(number), None, None)
                    .map(|v| ocid::one(vs::version_summary(secret, v)))
                    .ok_or_else(|| ocid::not_found("SecretVersion", number))
            }
            "ScheduleSecretVersionDeletion" | "CancelSecretVersionDeletion" => {
                self.s.active(ctx, secret)?;
                let at = if op.starts_with("Schedule") {
                    Some(vs::deletion_time(&input.body, self.s.now())?)
                } else {
                    None
                };
                self.s.schedule_version_deletion(ctx, secret, number, at)?;
                Ok(OpOutput::empty(200))
            }
            "ListSecrets" => self.list_secrets(ctx, input),
            _ => Err(CloudError::not_implemented("vault", op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Vault {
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
        self.handle(ctx, meta.name, &input)
    }
}
