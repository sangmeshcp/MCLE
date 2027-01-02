//! Replicas: a secret of the same name in another region, whose values are the primary's.

use crate::{invalid_parameter, invalid_request, SecretsManager};
use mcle_engine_secrets::Secret;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

/// The members a replica takes from its primary.
const SHARED: [&str; 9] = [
    "Description",
    "Tags",
    "ResourcePolicy",
    "RotationEnabled",
    "RotationLambdaARN",
    "RotationRules",
    "LastRotatedDate",
    "NextRotationDate",
    "LastChangedDate",
];

fn in_region(arn: &str, region: &str) -> String {
    let mut p: Vec<&str> = arn.split(':').collect();
    if let Some(r) = p.get_mut(3) {
        *r = region;
    }
    p.join(":")
}

fn region_of(ctx: &RequestContext) -> String {
    SecretsManager::scope(ctx).1
}

fn replica_id(primary: &str, region: &str) -> (String, String) {
    let mut p = primary.splitn(3, '/');
    let account = p.next().unwrap_or_default();
    let name = p.nth(1).unwrap_or_default();
    (
        format!("{account}/{region}/{name}"),
        format!("{account}/{region}"),
    )
}

impl SecretsManager {
    pub(crate) fn is_replica(&self, ctx: &RequestContext, rec: &CrudRecord) -> bool {
        rec.body["PrimaryRegion"]
            .as_str()
            .is_some_and(|r| r != region_of(ctx))
    }

    /// The id the secrets engine keeps a secret's versions under.
    pub(crate) fn versions_key(&self, ctx: &RequestContext, rec: &CrudRecord) -> String {
        match rec.body["PrimaryRegion"].as_str() {
            Some(primary) if primary != region_of(ctx) => replica_id(&rec.id, primary).0,
            _ => rec.id.clone(),
        }
    }

    /// A live secret that may be changed here.
    pub(crate) fn primary(
        &self,
        ctx: &RequestContext,
        secret_id: &str,
    ) -> Result<CrudRecord, CloudError> {
        let rec = self.live(ctx, secret_id)?;
        if self.is_replica(ctx, &rec) {
            return Err(invalid_request(
                "Operation not permitted on a replica secret. Call must be made in primary secret's region.",
            ));
        }
        Ok(rec)
    }

    /// Writes a secret's record and carries the shared members to its replicas.
    pub(crate) fn replace(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<(), CloudError> {
        let id = rec.id.clone();
        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
        self.sync(ctx, &id)
    }

    pub(crate) fn sync(&self, ctx: &RequestContext, id: &str) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let Some(primary) = engine.get(&ctx.sandbox, "secret", id) else {
            return Ok(());
        };
        for status in primary.body["ReplicationStatus"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if status["Status"] != "InSync" {
                continue;
            }
            let region = status["Region"].as_str().unwrap_or_default();
            let (replica, _) = replica_id(id, region);
            let Some(rec) = engine.get(&ctx.sandbox, "secret", &replica) else {
                continue;
            };
            let mut body = rec.body.clone();
            for k in SHARED {
                match primary.body.get(k) {
                    Some(v) => body[k] = v.clone(),
                    None => {
                        if let Some(o) = body.as_object_mut() {
                            o.remove(k);
                        }
                    }
                }
            }
            body["ReplicationStatus"] = primary.body["ReplicationStatus"].clone();
            engine.replace(&ctx.sandbox, rec, body)?;
        }
        Ok(())
    }

    /// Adds replicas of `rec` in the `wanted` regions and returns the secret's statuses.
    pub(crate) fn replicate(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        wanted: &Value,
        overwrite: bool,
    ) -> Result<Value, CloudError> {
        let wanted = wanted.as_array().cloned().unwrap_or_default();
        if wanted.is_empty() {
            return Err(invalid_parameter("AddReplicaRegions is required."));
        }
        let here = region_of(ctx);
        let mut statuses = rec.body["ReplicationStatus"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for r in &wanted {
            let region = r["Region"].as_str().unwrap_or_default();
            if region.is_empty() || region == here {
                return Err(invalid_parameter(
                    "A replica needs a region other than the secret's.",
                ));
            }
            if statuses
                .iter()
                .any(|s| s["Region"] == region && s["Status"] == "InSync")
            {
                return Err(invalid_parameter(
                    "The secret already has a replica in that region.",
                ));
            }
            statuses.retain(|s| s["Region"] != region);
            let mut status = json!({
                "Region": region,
                "KmsKeyId": r["KmsKeyId"].as_str().unwrap_or("alias/aws/secretsmanager"),
                "Status": "InSync",
            });
            let (id, parent) = replica_id(&rec.id, region);
            let engine = self.generic.engine();
            if let Some(old) = engine.get(&ctx.sandbox, "secret", &id) {
                if !overwrite {
                    status["Status"] = json!("Failed");
                    status["StatusMessage"] = json!(format!(
                        "Replication failed: a secret with the same name exists in {region}."
                    ));
                    statuses.push(status);
                    continue;
                }
                self.purge(ctx, &old.id);
            }
            let arn = rec.body["ARN"].as_str().unwrap_or_default();
            let mut body = rec.body.clone();
            if let Some(o) = body.as_object_mut() {
                o.remove("_pending");
            }
            body["ARN"] = json!(in_region(arn, region));
            body["PrimaryRegion"] = json!(here);
            body["KmsKeyId"] = status["KmsKeyId"].clone();
            let target = CrudTarget {
                id,
                name: rec.name.clone(),
                parent,
            };
            engine.create(&ctx.sandbox, "secret", &target, body)?;
            statuses.push(status);
        }
        let mut body = rec.body.clone();
        body["ReplicationStatus"] = json!(statuses);
        body["PrimaryRegion"] = json!(here);
        self.replace(ctx, rec, body)?;
        Ok(json!(statuses))
    }

    pub(crate) fn replication_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let secret_id = input.body_str("SecretId").unwrap_or_default();
        Ok(match op {
            "ReplicateSecretToRegions" => {
                let rec = self.primary(ctx, secret_id)?;
                let arn = rec.body["ARN"].clone();
                let overwrite = input.body["ForceOverwriteReplicaSecret"]
                    .as_bool()
                    .unwrap_or(false);
                let statuses =
                    self.replicate(ctx, rec, &input.body["AddReplicaRegions"], overwrite)?;
                json!({"ARN": arn, "ReplicationStatus": statuses})
            }
            "RemoveRegionsFromReplication" => {
                let rec = self.primary(ctx, secret_id)?;
                let regions = input.body["RemoveReplicaRegions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if regions.is_empty() {
                    return Err(invalid_parameter("RemoveReplicaRegions is required."));
                }
                let mut statuses = rec.body["ReplicationStatus"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for region in regions.iter().filter_map(Value::as_str) {
                    let mine = statuses
                        .iter()
                        .any(|s| s["Region"] == region && s["Status"] == "InSync");
                    statuses.retain(|s| s["Region"] != region);
                    let (id, _) = replica_id(&rec.id, region);
                    if mine && id != rec.id {
                        self.purge(ctx, &id);
                    }
                }
                let arn = rec.body["ARN"].clone();
                let mut body = rec.body.clone();
                body["ReplicationStatus"] = json!(statuses);
                self.replace(ctx, rec, body)?;
                json!({"ARN": arn, "ReplicationStatus": statuses})
            }
            // Made in the replica's region: it becomes a secret of its own.
            "StopReplicationToReplica" => {
                let rec = self.live(ctx, secret_id)?;
                if !self.is_replica(ctx, &rec) {
                    return Err(invalid_request("The secret is not a replica."));
                }
                let source = self.versions_key(ctx, &rec);
                let copy = Secret {
                    deleted: None,
                    ..self.versions.get(&ctx.sandbox, &source)
                };
                self.versions
                    .adopt(&ctx.sandbox, &rec.id, copy)
                    .map_err(crate::engine_error)?;
                let here = region_of(ctx);
                let arn = rec.body["ARN"].clone();
                let mut body = rec.body.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("PrimaryRegion");
                    o.remove("ReplicationStatus");
                }
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                let primary = self.generic.engine().get(&ctx.sandbox, "secret", &source);
                if let Some(primary) = primary {
                    let mut body = primary.body.clone();
                    if let Some(all) = body["ReplicationStatus"].as_array_mut() {
                        all.retain(|s| s["Region"] != here.as_str());
                    }
                    self.replace(ctx, primary, body)?;
                }
                json!({ "ARN": arn })
            }
            _ => return Err(CloudError::not_implemented("secretsmanager", op)),
        })
    }

    pub(crate) fn validate_policy(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        if let Some(id) = input.body_str("SecretId") {
            self.live(ctx, id)?;
        }
        let document = policy_document(input.body_str("ResourcePolicy").unwrap_or_default())?;
        let errors: Vec<Value> = policy_problems(&document)
            .into_iter()
            .map(|(check, message)| json!({"CheckName": check, "ErrorMessage": message}))
            .collect();
        Ok(json!({
            "PolicyValidationPassed": errors.is_empty(),
            "ValidationErrors": errors,
        }))
    }
}

pub(crate) fn policy_document(policy: &str) -> Result<Value, CloudError> {
    serde_json::from_str::<Value>(policy)
        .ok()
        .filter(|d| d["Statement"].is_array() || d["Statement"].is_object())
        .ok_or_else(|| {
            CloudError::invalid("This resource policy contains a syntax error.")
                .with_code("MalformedPolicyDocumentException")
        })
}

/// What is wrong with a resource policy: statements missing a part, or open to everyone.
pub(crate) fn policy_problems(document: &Value) -> Vec<(&'static str, &'static str)> {
    let statements = match &document["Statement"] {
        Value::Array(a) => a.clone(),
        s => vec![s.clone()],
    };
    let mut problems = Vec::new();
    for s in &statements {
        let has = |a: &str, b: &str| s.get(a).is_some() || s.get(b).is_some();
        if !matches!(s["Effect"].as_str(), Some("Allow" | "Deny"))
            || !has("Action", "NotAction")
            || !has("Principal", "NotPrincipal")
        {
            problems.push((
                "SyntaxCheck",
                "Each statement needs an Effect, an Action and a Principal.",
            ));
        }
        let everyone = s["Principal"] == "*" || s["Principal"]["AWS"] == "*";
        if s["Effect"] == "Allow" && everyone && s.get("Condition").is_none() {
            problems.push(("BlockPublicAccess", "The policy grants broad access."));
        }
    }
    problems
}
