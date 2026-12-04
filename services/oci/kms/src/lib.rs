#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const VAULT: usize = 0;
const KEY: usize = 1;
const VERSION: usize = 2;

static KINDS: [Kind; 3] = [
    Kind::new("Vault", "Vaults", "vaultId", "vault", "ACTIVE"),
    Kind::new("Key", "Keys", "keyId", "key", "ENABLED"),
    Kind::new(
        "KeyVersion",
        "KeyVersions",
        "keyVersionId",
        "keyversion",
        "ENABLED",
    ),
];

/// Days a scheduled deletion waits when the request names no time.
const DELETION_DAYS: i64 = 30;

/// Key Management: vaults and the master encryption keys in them.
pub struct Kms {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Kms {
        ocids: Ocids::new(host),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "Vault" => defaults(
            b,
            json!({"vaultType": "DEFAULT", "isPrimary": true, "isVaultReplicable": false, "replicaDetails": null, "externalKeyManagerMetadataSummary": null, "restoredFromVaultId": null, "timeOfDeletion": null}),
        ),
        "Key" => defaults(
            b,
            json!({"protectionMode": "HSM", "isPrimary": true, "isAutoRotationEnabled": false, "autoKeyRotationDetails": null, "replicaDetails": null, "externalKeyReferenceDetails": null, "restoredFromKeyId": null, "timeOfDeletion": null}),
        ),
        _ => {}
    }
    Ok(())
}

impl Kms {
    /// The vault whose management or crypto endpoint the request was sent to. Keys live on
    /// their vault's own endpoint, so the host is what names the vault.
    fn vault_of(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let host = input
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("host"))
            .map(|(_, v)| v.split(':').next().unwrap_or_default().to_string())
            .unwrap_or_default();
        let slug = host.split('-').next().unwrap_or_default();
        self.ocids
            .all(ctx, &KINDS[VAULT], None)
            .into_iter()
            .find(|v| v["x-mcle-slug"] == slug)
            .ok_or_else(|| ocid::not_found("Vault", &host))
    }

    fn create_vault(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let id = self.ocids.new_ocid(ctx, KINDS[VAULT].ocid);
        let hex = id.rsplit('.').next().unwrap_or_default();
        let slug = format!("a{}", &hex[..12]);
        let region = Ocids::region(ctx);
        let host = |kind: &str| format!("https://{slug}-{kind}.kms.{region}.oraclecloud.com");
        defaults(
            &mut b,
            json!({
                "id": id,
                "managementEndpoint": host("management"),
                "cryptoEndpoint": host("crypto"),
                "x-mcle-slug": slug,
            }),
        );
        fill(&KINDS[VAULT], &mut b)?;
        self.ocids.create(ctx, &KINDS[VAULT], b).map(show)
    }

    fn create_key(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let vault = self.vault_of(ctx, input)?;
        if vault["lifecycleState"] != "ACTIVE" {
            return Err(ocid::conflict("The vault is not active"));
        }
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let id = self.ocids.new_ocid(ctx, KINDS[KEY].ocid);
        b.insert("id".into(), json!(id));
        b.insert("vaultId".into(), vault["id"].clone());
        fill(&KINDS[KEY], &mut b)?;
        let version = self.new_version(ctx, &Value::Object(b.clone()))?;
        b.insert("currentKeyVersion".into(), version["id"].clone());
        self.ocids.create(ctx, &KINDS[KEY], b).map(ocid::one)
    }

    fn new_version(&self, ctx: &RequestContext, key: &Value) -> Result<Value, CloudError> {
        let mut v = Map::new();
        v.insert("keyId".into(), key["id"].clone());
        v.insert("vaultId".into(), key["vaultId"].clone());
        v.insert("compartmentId".into(), key["compartmentId"].clone());
        v.insert("origin".into(), json!("INTERNAL"));
        v.insert("isPrimary".into(), json!(true));
        v.insert("publicKey".into(), Value::Null);
        self.ocids.create(ctx, &KINDS[VERSION], v)
    }

    /// Sets the state of a vault or key, with the deletion time a schedule asks for.
    fn set_state(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        k: usize,
        state: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param(KINDS[k].param).unwrap_or_default();
        let mut patch = json!({"lifecycleState": state, "timeOfDeletion": null});
        if state == "PENDING_DELETION" {
            let when = input.body["timeOfDeletion"].as_str().map_or_else(
                || {
                    let t = self.ocids.now();
                    let days = time::Duration::days(DELETION_DAYS);
                    time::OffsetDateTime::parse(&t, &time::format_description::well_known::Rfc3339)
                        .map(|d| mcle_cloud_oci::ts(d + days))
                        .unwrap_or(t)
                },
                str::to_string,
            );
            patch["timeOfDeletion"] = json!(when);
        }
        let cur = self.ocids.get(ctx, &KINDS[k], id)?;
        let rec = self
            .ocids
            .record(ctx, &KINDS[k], id)
            .ok_or_else(|| ocid::not_found(KINDS[k].noun, id))?;
        let mut body = cur;
        for (f, v) in patch.as_object().into_iter().flatten() {
            body[f] = v.clone();
        }
        self.ocids.put(ctx, rec, body).map(show)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        match op {
            "CreateVault" => self.create_vault(ctx, input),
            "CreateKey" => self.create_key(ctx, input),
            "ListKeys" => {
                let vault = self.vault_of(ctx, input)?;
                let keys = self.ocids.list(ctx, &KINDS[KEY], input);
                Ok(OpOutput::json(Value::Array(
                    keys.into_iter()
                        .filter(|k| k["vaultId"] == vault["id"])
                        .collect(),
                )))
            }
            "CreateKeyVersion" => {
                let id = input.param("keyId").unwrap_or_default();
                let key = self.ocids.get(ctx, &KINDS[KEY], id)?;
                let version = self.new_version(ctx, &key)?;
                self.ocids.update(
                    ctx,
                    &KINDS[KEY],
                    id,
                    &json!({"currentKeyVersion": version["id"]}),
                )?;
                Ok(ocid::one(version))
            }
            "ScheduleVaultDeletion" => self.set_state(ctx, input, VAULT, "PENDING_DELETION"),
            "CancelVaultDeletion" => self.set_state(ctx, input, VAULT, "ACTIVE"),
            "ScheduleKeyDeletion" => self.set_state(ctx, input, KEY, "PENDING_DELETION"),
            "CancelKeyDeletion" | "EnableKey" => self.set_state(ctx, input, KEY, "ENABLED"),
            "DisableKey" => self.set_state(ctx, input, KEY, "DISABLED"),
            "GetVault" | "UpdateVault" | "ListVaults" => self
                .ocids
                .serve(ctx, &KINDS, op, input, &fill)
                .unwrap_or_else(|| Err(CloudError::not_implemented("kms", op)))
                .map(hide_slug),
            _ => self
                .ocids
                .serve(ctx, &KINDS, op, input, &fill)
                .unwrap_or_else(|| Err(CloudError::not_implemented("kms", op))),
        }
    }
}

/// A vault without the endpoint slug MCLE keeps on its record.
fn show(v: Value) -> OpOutput {
    hide_slug(ocid::one(v))
}

fn hide_slug(mut out: OpOutput) -> OpOutput {
    let strip = |v: &mut Value| {
        if let Some(m) = v.as_object_mut() {
            m.remove("x-mcle-slug");
        }
    };
    if let mcle_sdk::Body::Json(body) = &mut out.body {
        match body {
            Value::Array(items) => items.iter_mut().for_each(strip),
            v => strip(v),
        }
    }
    out
}

#[async_trait::async_trait]
impl ServiceFacade for Kms {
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
