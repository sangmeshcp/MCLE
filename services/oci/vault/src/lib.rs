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

const SECRET: usize = 0;
const VERSION: usize = 1;

static KINDS: [Kind; 2] = [
    Kind::new("Secret", "Secrets", "secretId", "vaultsecret", "ACTIVE"),
    Kind::new(
        "SecretVersion",
        "SecretVersions",
        "secretVersionNumber",
        "secretversion",
        "CURRENT",
    ),
];

/// Key Management records this service checks secrets against.
static VAULT: Kind = Kind::new("Vault", "Vaults", "vaultId", "vault", "ACTIVE");
static KEY: Kind = Kind::new("Key", "Keys", "keyId", "key", "ENABLED");

/// Vault secrets with their versions, and the secret bundles that hold their contents.
pub struct Vault {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Vault {
        ocids: Ocids::new(host),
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
    /// Stores `content` as the secret's next version and makes it current.
    fn add_version(
        &self,
        ctx: &RequestContext,
        secret: &Value,
        content: &Value,
        number: i64,
    ) -> Result<(), CloudError> {
        let id = secret["id"].as_str().unwrap_or_default();
        for mut v in self.ocids.all(ctx, &KINDS[VERSION], None) {
            if v["secretId"] == id && v["stages"] != json!(["PREVIOUS"]) {
                let rec = self
                    .ocids
                    .record(ctx, &KINDS[VERSION], v["id"].as_str().unwrap_or_default())
                    .ok_or_else(|| ocid::not_found("SecretVersion", id))?;
                v["stages"] = json!(["PREVIOUS"]);
                self.ocids.put(ctx, rec, v)?;
            }
        }
        let mut v = Map::new();
        v.insert("id".into(), json!(format!("{id}/{number}")));
        v.insert("secretId".into(), json!(id));
        v.insert("versionNumber".into(), json!(number));
        v.insert("compartmentId".into(), secret["compartmentId"].clone());
        v.insert("name".into(), content["name"].clone());
        v.insert("stages".into(), json!(["CURRENT", "LATEST"]));
        v.insert("contentType".into(), json!("BASE64"));
        v.insert("x-mcle-content".into(), content["content"].clone());
        self.ocids.create(ctx, &KINDS[VERSION], v).map(|_| ())
    }

    fn create_secret(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let s = Value::Object(b.clone());
        self.ocids
            .get(ctx, &VAULT, s["vaultId"].as_str().unwrap_or_default())?;
        self.ocids
            .get(ctx, &KEY, s["keyId"].as_str().unwrap_or_default())?;
        self.ocids
            .refuse_duplicate(ctx, &KINDS[SECRET], &s, "secretName", "vaultId")?;
        let content = b.remove("secretContent").unwrap_or(Value::Null);
        b.insert("currentVersionNumber".into(), json!(1));
        fill(&KINDS[SECRET], &mut b)?;
        let secret = self.ocids.create(ctx, &KINDS[SECRET], b)?;
        self.add_version(ctx, &secret, &content, 1)?;
        Ok(ocid::one(secret))
    }

    fn update_secret(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let id = input.param("secretId").unwrap_or_default();
        let mut patch = input.body.clone();
        let content = patch
            .as_object_mut()
            .and_then(|m| m.remove("secretContent"));
        let mut secret = self.ocids.update(ctx, &KINDS[SECRET], id, &patch)?;
        if let Some(c) = content.filter(|c| !c.is_null()) {
            let next = secret["currentVersionNumber"].as_i64().unwrap_or(0) + 1;
            self.add_version(ctx, &secret, &c, next)?;
            secret = self.ocids.update(
                ctx,
                &KINDS[SECRET],
                id,
                &json!({"currentVersionNumber": next}),
            )?;
        }
        Ok(ocid::one(secret))
    }

    fn set_state(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        state: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("secretId").unwrap_or_default();
        let when = if state == "PENDING_DELETION" {
            input.body["timeOfDeletion"].clone()
        } else {
            Value::Null
        };
        let rec = self
            .ocids
            .record(ctx, &KINDS[SECRET], id)
            .ok_or_else(|| ocid::not_found("Secret", id))?;
        let mut body = rec.body.clone();
        body["lifecycleState"] = json!(state);
        body["timeOfDeletion"] = when;
        self.ocids.put(ctx, rec, body)?;
        Ok(OpOutput::empty(200))
    }

    fn versions(&self, ctx: &RequestContext, secret: &str) -> Vec<Value> {
        self.ocids
            .all(ctx, &KINDS[VERSION], None)
            .into_iter()
            .filter(|v| v["secretId"] == secret)
            .map(|mut v| {
                if let Some(m) = v.as_object_mut() {
                    m.remove("x-mcle-content");
                    m.remove("id");
                }
                v
            })
            .collect()
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let secret = input.param("secretId").unwrap_or_default();
        match op {
            "CreateSecret" => self.create_secret(ctx, input),
            "UpdateSecret" => self.update_secret(ctx, input),
            "ScheduleSecretDeletion" => self.set_state(ctx, input, "PENDING_DELETION"),
            "CancelSecretDeletion" => self.set_state(ctx, input, "ACTIVE"),
            "ListSecretVersions" => {
                self.ocids.get(ctx, &KINDS[SECRET], secret)?;
                Ok(OpOutput::json(Value::Array(self.versions(ctx, secret))))
            }
            "GetSecretVersion" => {
                let n = input.param("secretVersionNumber").unwrap_or_default();
                self.versions(ctx, secret)
                    .into_iter()
                    .find(|v| v["versionNumber"].as_i64() == n.parse().ok())
                    .map(ocid::one)
                    .ok_or_else(|| ocid::not_found("SecretVersion", n))
            }
            _ => self
                .ocids
                .serve(ctx, &KINDS, op, input, &fill)
                .unwrap_or_else(|| Err(CloudError::not_implemented("vault", op))),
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
