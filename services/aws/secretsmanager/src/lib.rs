#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod replicas;
mod rotation;

use mcle_cloud_aws::template;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_secrets::{
    NewVersion, Rotation, Secret, SecretsEngine, SecretsError, Selector, Version, VersionState,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::{Duration, OffsetDateTime};

/// Secret metadata is generic CRUD; versions, staging labels and deletion are the secrets
/// engine's, keyed by the CRUD record id.
pub struct SecretsManager {
    generic: GenericCrudFacade,
    versions: SecretsEngine,
    host: Host,
    /// For the task a rotation runs on.
    me: std::sync::OnceLock<std::sync::Weak<SecretsManager>>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let f = Arc::new(SecretsManager {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        versions: SecretsEngine::new(host),
        host: host.clone(),
        me: Default::default(),
    });
    // Set once, here.
    let _ = f.me.set(Arc::downgrade(&f));
    f
}

const CURRENT: &str = "AWSCURRENT";
const PREVIOUS: &str = "AWSPREVIOUS";
const ROTATION: Rotation = Rotation {
    current: CURRENT,
    previous: PREVIOUS,
};
const DEFAULT_RECOVERY_DAYS: i64 = 30;

fn not_found(msg: &str) -> CloudError {
    CloudError::not_found(msg).with_code("ResourceNotFoundException")
}

fn invalid_request(msg: &str) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("InvalidRequestException")
}

fn invalid_parameter(msg: &str) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("InvalidParameterException")
}

fn marked_for_deletion() -> CloudError {
    invalid_request(
        "You can't perform this operation on the secret because it was marked for deletion.",
    )
}

fn engine_error(e: SecretsError) -> CloudError {
    match e {
        SecretsError::VersionExists(_) => CloudError::new(
            ErrorKind::AlreadyExists,
            "You can't modify an existing version, you can only create a new version.",
        )
        .with_code("ResourceExistsException"),
        SecretsError::NoSuchVersion => {
            invalid_parameter("The version ID doesn't exist for the specified secret.")
        }
        SecretsError::LabelNotOnVersion { label, version } => invalid_parameter(&format!(
            "The staging label {label} is not attached to version {version}."
        )),
        SecretsError::LabelOnOtherVersion { label, holder } => invalid_parameter(&format!(
            "The parameter RemoveFromVersionId can't be empty. Staging label {label} is currently attached to version {holder}, so you must explicitly reference that version in RemoveFromVersionId."
        )),
        SecretsError::Deleted => marked_for_deletion(),
        SecretsError::Destroyed | SecretsError::NotDeleted => invalid_request("Invalid request."),
        SecretsError::Store(m) => CloudError::internal(m),
    }
}

fn epoch(t: OffsetDateTime) -> Value {
    json!(t.unix_timestamp_nanos() as f64 / 1e9)
}

fn version_json(v: &Version) -> Value {
    json!({"VersionId": v.id, "VersionStages": v.labels, "CreatedDate": epoch(v.created)})
}

fn stages_map(s: &Secret) -> Map<String, Value> {
    s.versions
        .iter()
        .filter(|v| !v.labels.is_empty())
        .map(|v| (v.id.clone(), json!(v.labels)))
        .collect()
}

fn payload(input: &OpInput) -> Option<Value> {
    let mut p = Map::new();
    for k in ["SecretString", "SecretBinary"] {
        if let Some(v) = input.body.get(k) {
            p.insert(k.into(), v.clone());
        }
    }
    (!p.is_empty()).then_some(Value::Object(p))
}

fn ident(rec: &CrudRecord) -> Value {
    json!({"ARN": rec.body["ARN"], "Name": rec.name})
}

fn random_password(b: &Value) -> Result<Value, CloudError> {
    let flag = |k: &str| b[k].as_bool().unwrap_or(false);
    let length = b["PasswordLength"].as_u64().unwrap_or(32);
    if !(1..=4096).contains(&length) {
        return Err(invalid_parameter(
            "PasswordLength must be between 1 and 4096.",
        ));
    }
    let excluded = b["ExcludeCharacters"].as_str().unwrap_or_default();
    let classes: [(&str, &str); 4] = [
        ("ExcludeLowercase", "abcdefghijklmnopqrstuvwxyz"),
        ("ExcludeUppercase", "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
        ("ExcludeNumbers", "0123456789"),
        ("ExcludePunctuation", "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~"),
    ];
    let mut sets: Vec<Vec<char>> = classes
        .iter()
        .filter(|(skip, _)| !flag(skip))
        .map(|(_, set)| set.chars().filter(|c| !excluded.contains(*c)).collect())
        .filter(|set: &Vec<char>| !set.is_empty())
        .collect();
    if flag("IncludeSpace") && !excluded.contains(' ') {
        sets.push(vec![' ']);
    }
    let all: Vec<char> = sets.concat();
    let each = b["RequireEachIncludedType"].as_bool().unwrap_or(true);
    if all.is_empty() || (each && (length as usize) < sets.len()) {
        return Err(invalid_parameter(
            "The password cannot be made from the characters and length asked for.",
        ));
    }
    let rng = SystemRandom::new();
    let below = |n: usize| -> Result<usize, CloudError> {
        // Rejection sampling keeps every character equally likely.
        let limit = u32::MAX - u32::MAX % n as u32;
        loop {
            let mut four = [0u8; 4];
            rng.fill(&mut four)
                .map_err(|_| CloudError::internal("no randomness"))?;
            let v = u32::from_be_bytes(four);
            if v < limit {
                return Ok((v % n as u32) as usize);
            }
        }
    };
    let mut out: Vec<char> = Vec::with_capacity(length as usize);
    if each {
        for set in &sets {
            out.push(set[below(set.len())?]);
        }
    }
    while out.len() < length as usize {
        out.push(all[below(all.len())?]);
    }
    for i in (1..out.len()).rev() {
        out.swap(i, below(i + 1)?);
    }
    Ok(json!({"RandomPassword": out.into_iter().collect::<String>()}))
}

impl SecretsManager {
    fn scope(ctx: &RequestContext) -> (String, String) {
        match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        }
    }

    fn record_id(ctx: &RequestContext, secret_id: &str) -> String {
        let (account, region) = Self::scope(ctx);
        let name = if secret_id.starts_with("arn:") {
            gen::CRUD_RESOURCES
                .iter()
                .find(|r| r.type_name == "secret")
                .and_then(|r| r.hint("arn_template"))
                .and_then(|t| template::matches(t, secret_id))
                .and_then(|m| m.get("name").cloned())
                .unwrap_or_default()
        } else {
            secret_id.to_string()
        };
        format!("{account}/{region}/{name}")
    }

    /// The secret's record, purging it first when its recovery window has passed.
    fn find(&self, ctx: &RequestContext, secret_id: &str) -> Option<CrudRecord> {
        let id = Self::record_id(ctx, secret_id);
        if self.versions.purge_due(&ctx.sandbox, &id) {
            self.purge(ctx, &id);
            return None;
        }
        let rec = self.generic.engine().get(&ctx.sandbox, "secret", &id)?;
        Some(self.migrate(ctx, rec))
    }

    /// Moves versions that snapshots from before the secrets engine kept on the record
    /// (`_versions`) into the engine.
    fn migrate(&self, ctx: &RequestContext, rec: CrudRecord) -> CrudRecord {
        let Some(old) = rec.body.get("_versions").and_then(Value::as_array) else {
            return rec;
        };
        let versions = old
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let mut payload = Map::new();
                for k in ["SecretString", "SecretBinary"] {
                    if let Some(x) = v.get(k) {
                        payload.insert(k.into(), x.clone());
                    }
                }
                let created = v["CreatedDate"]
                    .as_f64()
                    .and_then(|t| OffsetDateTime::from_unix_timestamp_nanos((t * 1e9) as i128).ok())
                    .unwrap_or(rec.created);
                Version {
                    id: v["VersionId"].as_str().unwrap_or_default().to_string(),
                    seq: i as u64 + 1,
                    labels: v["VersionStages"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|l| l.as_str().map(str::to_string))
                        .collect(),
                    state: VersionState::Enabled,
                    payload: Some(Value::Object(payload)),
                    created,
                    destroy_at: None,
                    destroyed: None,
                    meta: Value::Null,
                }
            })
            .collect();
        let secret = Secret {
            versions,
            ..Secret::default()
        };
        if self.versions.adopt(&ctx.sandbox, &rec.id, secret).is_err() {
            return rec;
        }
        let mut body = rec.body.clone();
        if let Some(o) = body.as_object_mut() {
            o.remove("_versions");
        }
        self.generic
            .engine()
            .replace(&ctx.sandbox, rec.clone(), body)
            .unwrap_or(rec)
    }

    fn purge(&self, ctx: &RequestContext, id: &str) {
        self.generic.engine().delete(&ctx.sandbox, "secret", id);
        self.versions.purge(&ctx.sandbox, id);
    }

    fn record(&self, ctx: &RequestContext, secret_id: &str) -> Result<CrudRecord, CloudError> {
        self.find(ctx, secret_id)
            .ok_or_else(|| not_found("Secrets Manager can't find the specified secret."))
    }

    /// The record of a secret that is not scheduled for deletion.
    fn live(&self, ctx: &RequestContext, secret_id: &str) -> Result<CrudRecord, CloudError> {
        let rec = self.record(ctx, secret_id)?;
        if self.versions.get(&ctx.sandbox, &rec.id).deleted.is_some() {
            return Err(marked_for_deletion());
        }
        Ok(rec)
    }

    fn put_version(
        &self,
        ctx: &RequestContext,
        rec: &CrudRecord,
        input: &OpInput,
        stages: Vec<String>,
    ) -> Result<Version, CloudError> {
        let payload = payload(input).ok_or_else(|| {
            invalid_parameter("You must provide either SecretString or SecretBinary.")
        })?;
        let new = NewVersion {
            id: Some(
                input
                    .body_str("ClientRequestToken")
                    .map(str::to_string)
                    .unwrap_or_else(|| self.host.ids.uuid().to_string()),
            ),
            payload,
            labels: stages,
            meta: Value::Null,
        };
        self.versions
            .add_version(&ctx.sandbox, &rec.id, new, Some(ROTATION))
            .map(|(v, _)| v)
            .map_err(engine_error)
    }

    fn versions_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let secret_id = input.body_str("SecretId").unwrap_or_default().to_string();
        let sb = &ctx.sandbox;
        Ok(match op {
            "GetRandomPassword" => random_password(&input.body)?,
            "BatchGetSecretValue" => {
                if !input.body["Filters"].is_null() {
                    return Err(invalid_parameter(
                        "MCLE does not support Filters; name the secrets in SecretIdList.",
                    ));
                }
                let ids: Vec<&str> = input.body["SecretIdList"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if ids.is_empty() || ids.len() > 20 {
                    return Err(invalid_parameter(
                        "SecretIdList must hold between 1 and 20 secrets.",
                    ));
                }
                let (mut values, mut errors) = (Vec::new(), Vec::new());
                for id in ids {
                    let mut one = input.clone();
                    one.body = json!({"SecretId": id});
                    match self.versions_op(ctx, "GetSecretValue", &one) {
                        Ok(v) => values.push(v),
                        Err(e) => errors.push(json!({
                            "SecretId": id, "ErrorCode": e.code, "Message": e.message,
                        })),
                    }
                }
                json!({"SecretValues": values, "Errors": errors})
            }
            "RotateSecret" => self.rotate_secret(ctx, input)?,
            "CancelRotateSecret" => self.cancel_rotation(ctx, input)?,
            "ValidateResourcePolicy" => self.validate_policy(ctx, input)?,
            "ReplicateSecretToRegions"
            | "RemoveRegionsFromReplication"
            | "StopReplicationToReplica" => self.replication_op(ctx, op, input)?,
            "PutSecretValue" => {
                let rec = self.primary(ctx, &secret_id)?;
                let stages = match input.body.get("VersionStages").and_then(Value::as_array) {
                    Some(s) => s
                        .iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect(),
                    None => vec![CURRENT.into()],
                };
                let v = self.put_version(ctx, &rec, input, stages)?;
                // The rotation's version now exists.
                if rec.body["_pending"] == v.id.as_str() {
                    let mut body = rec.body.clone();
                    if let Some(o) = body.as_object_mut() {
                        o.remove("_pending");
                    }
                    self.replace(ctx, rec.clone(), body)?;
                }
                let mut out = ident(&rec);
                out["VersionId"] = json!(v.id);
                out["VersionStages"] = json!(v.labels);
                out
            }
            "GetSecretValue" => {
                self.rotate_if_due(ctx, &secret_id);
                let rec = self.live(ctx, &secret_id)?;
                let s = self.versions.get(sb, &self.versions_key(ctx, &rec));
                let by_id = input.body_str("VersionId");
                let stage = input.body_str("VersionStage");
                let v = match (by_id, stage) {
                    (Some(id), _) => s
                        .find(Selector::Id(id))
                        .filter(|v| stage.is_none_or(|l| v.has(l))),
                    (None, l) => s.find(Selector::Label(l.unwrap_or(CURRENT))),
                }
                .ok_or_else(|| {
                    not_found(&format!(
                        "Secrets Manager can't find the specified secret value for {}",
                        match by_id {
                            Some(id) => format!("VersionId: {id}"),
                            None => format!("staging label: {}", stage.unwrap_or(CURRENT)),
                        }
                    ))
                })?;
                let mut out = ident(&rec);
                out["VersionId"] = json!(v.id);
                out["VersionStages"] = json!(v.labels);
                out["CreatedDate"] = epoch(v.created);
                if let Some(Value::Object(p)) = &v.payload {
                    for (k, x) in p {
                        out[k] = x.clone();
                    }
                }
                out
            }
            "ListSecretVersionIds" => {
                let rec = self.record(ctx, &secret_id)?;
                let deprecated = input.body["IncludeDeprecated"].as_bool().unwrap_or(false);
                let mut out = ident(&rec);
                let mut versions: Vec<Value> = self
                    .versions
                    .get(sb, &self.versions_key(ctx, &rec))
                    .versions
                    .iter()
                    .filter(|v| deprecated || !v.labels.is_empty())
                    .map(version_json)
                    .collect();
                if let Some(pending) = rec.body["_pending"].as_str() {
                    versions
                        .push(json!({"VersionId": pending, "VersionStages": [rotation::PENDING]}));
                }
                out["Versions"] = json!(versions);
                out
            }
            "UpdateSecretVersionStage" => {
                let rec = self.primary(ctx, &secret_id)?;
                let stage = input.body_str("VersionStage").unwrap_or_default();
                let from = input.body_str("RemoveFromVersionId");
                let to = input.body_str("MoveToVersionId");
                if from.is_none() && to.is_none() {
                    return Err(invalid_parameter(
                        "You must specify MoveToVersionId or RemoveFromVersionId.",
                    ));
                }
                // Taking AWSPENDING off a rotation that stored nothing abandons it.
                let abandons = stage == rotation::PENDING
                    && to.is_none()
                    && from.is_some_and(|f| rec.body["_pending"] == f);
                if abandons {
                    let mut body = rec.body.clone();
                    if let Some(o) = body.as_object_mut() {
                        o.remove("_pending");
                    }
                    self.replace(ctx, rec.clone(), body)?;
                } else {
                    self.versions
                        .move_label(sb, &rec.id, stage, from, to, Some(ROTATION))
                        .map_err(engine_error)?;
                }
                ident(&rec)
            }
            "DeleteSecret" => {
                let rec = self.record(ctx, &secret_id)?;
                if self.is_replica(ctx, &rec) {
                    return Err(invalid_request(
                        "You can't delete a replica secret; stop replication first.",
                    ));
                }
                if rec.body["ReplicationStatus"]
                    .as_array()
                    .is_some_and(|all| all.iter().any(|s| s["Status"] == "InSync"))
                {
                    return Err(invalid_parameter(
                        "You can't delete a primary secret that is replicated to other Regions. Remove the replicas first.",
                    ));
                }
                let force = input.body["ForceDeleteWithoutRecovery"]
                    .as_bool()
                    .unwrap_or(false);
                let window = input.body["RecoveryWindowInDays"].as_i64();
                if force && window.is_some() {
                    return Err(invalid_parameter(
                        "You can't use ForceDeleteWithoutRecovery in conjunction with RecoveryWindowInDays.",
                    ));
                }
                if window.is_some_and(|d| !(7..=30).contains(&d)) {
                    return Err(invalid_parameter(
                        "The RecoveryWindowInDays value must be between 7 and 30 days (inclusive).",
                    ));
                }
                let mut out = ident(&rec);
                if force {
                    self.purge(ctx, &rec.id);
                    out["DeletionDate"] = epoch(self.host.clock.now());
                    return Ok(out);
                }
                if self.versions.get(sb, &rec.id).deleted.is_some() {
                    return Err(marked_for_deletion());
                }
                let window = Duration::days(window.unwrap_or(DEFAULT_RECOVERY_DAYS));
                let d = self
                    .versions
                    .schedule_deletion(sb, &rec.id, window)
                    .map_err(engine_error)?;
                let mut body = rec.body.clone();
                body["DeletedDate"] = epoch(d.at);
                self.generic.engine().replace(sb, rec, body)?;
                out["DeletionDate"] = epoch(d.purge_at);
                out
            }
            "RestoreSecret" => {
                let rec = self.record(ctx, &secret_id)?;
                let _ = self.versions.restore(sb, &rec.id);
                let mut body = rec.body.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("DeletedDate");
                }
                let out = ident(&rec);
                self.generic.engine().replace(sb, rec, body)?;
                out
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }

    /// Checks a request before the generic CRUD handling: secrets scheduled for deletion take
    /// no changes, and their names cannot be reused until purged.
    fn precheck(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<(), CloudError> {
        match op {
            "CreateSecret" => {
                let name = input.body_str("Name").unwrap_or_default();
                if let Some(rec) = self.find(ctx, name) {
                    if self.versions.get(&ctx.sandbox, &rec.id).deleted.is_some() {
                        return Err(invalid_request(
                            "You can't create this secret because a secret with this name is already scheduled for deletion.",
                        ));
                    }
                }
            }
            "UpdateSecret"
            | "TagResource"
            | "UntagResource"
            | "PutResourcePolicy"
            | "DeleteResourcePolicy" => {
                let id = input.body_str("SecretId").unwrap_or_default();
                if op == "PutResourcePolicy" {
                    let policy = input.body_str("ResourcePolicy").unwrap_or_default();
                    let document = replicas::policy_document(policy)?;
                    let public = replicas::policy_problems(&document)
                        .iter()
                        .any(|(check, _)| *check == "BlockPublicAccess");
                    if public && input.body["BlockPublicPolicy"] == true {
                        return Err(CloudError::invalid(
                            "You can't attach a resource-based policy that grants broad access to the secret.",
                        )
                        .with_code("PublicPolicyException"));
                    }
                }
                if self.find(ctx, id).is_some() {
                    self.primary(ctx, id)?;
                }
            }
            "DescribeSecret" | "GetResourcePolicy" => {
                let id = input.body_str("SecretId").unwrap_or_default();
                self.rotate_if_due(ctx, id);
            }
            _ => {}
        }
        Ok(())
    }

    fn replicate_new(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        name: &str,
    ) -> Result<Value, CloudError> {
        let overwrite = input.body["ForceOverwriteReplicaSecret"]
            .as_bool()
            .unwrap_or(false);
        let rec = self.record(ctx, name)?;
        self.replicate(ctx, rec, &input.body["AddReplicaRegions"], overwrite)
    }

    /// Adds version details to generic responses and hides deleted secrets from listings.
    fn decorate(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        mut out: OpOutput,
    ) -> Result<OpOutput, CloudError> {
        let Body::Json(ref mut v) = out.body else {
            return Ok(out);
        };
        let sb = &ctx.sandbox;
        match op {
            "CreateSecret" | "UpdateSecret" if payload(input).is_some() => {
                let key = v["Name"].as_str().unwrap_or_default().to_string();
                let rec = self.record(ctx, &key)?;
                let version = self.put_version(ctx, &rec, input, vec![CURRENT.into()])?;
                v["VersionId"] = json!(version.id);
                self.sync(ctx, &rec.id)?;
                if op == "CreateSecret" && !input.body["AddReplicaRegions"].is_null() {
                    v["ReplicationStatus"] = self.replicate_new(ctx, input, &key)?;
                }
            }
            "CreateSecret" if !input.body["AddReplicaRegions"].is_null() => {
                let key = v["Name"].as_str().unwrap_or_default().to_string();
                v["ReplicationStatus"] = self.replicate_new(ctx, input, &key)?;
            }
            "UpdateSecret"
            | "TagResource"
            | "UntagResource"
            | "PutResourcePolicy"
            | "DeleteResourcePolicy" => {
                let id = input.body_str("SecretId").unwrap_or_default();
                self.sync(ctx, &Self::record_id(ctx, id))?;
            }
            "DescribeSecret" => {
                let rec = self.record(ctx, v["Name"].as_str().unwrap_or_default())?;
                let mut map = stages_map(&self.versions.get(sb, &self.versions_key(ctx, &rec)));
                if let Some(pending) = rec.body["_pending"].as_str() {
                    map.insert(pending.into(), json!([rotation::PENDING]));
                }
                if !map.is_empty() {
                    v["VersionIdsToStages"] = Value::Object(map);
                }
            }
            "GetResourcePolicy" => {
                let rec = self.record(ctx, input.body_str("SecretId").unwrap_or_default())?;
                v["ARN"] = rec.body["ARN"].clone();
                v["Name"] = rec.body["Name"].clone();
            }
            "ListSecrets" => {
                let planned = input.body["IncludePlannedDeletion"]
                    .as_bool()
                    .unwrap_or(false);
                let items = v["SecretList"].as_array().cloned().unwrap_or_default();
                let kept: Vec<Value> = items
                    .into_iter()
                    .filter_map(|mut item| {
                        let rec = self.find(ctx, item["Name"].as_str()?)?;
                        let s = self.versions.get(sb, &rec.id);
                        if s.deleted.is_some() {
                            if !planned {
                                return None;
                            }
                            item["DeletedDate"] = rec.body["DeletedDate"].clone();
                        }
                        let map = stages_map(&s);
                        if !map.is_empty() {
                            item["SecretVersionsToStages"] = Value::Object(map);
                        }
                        Some(item)
                    })
                    .collect();
                v["SecretList"] = json!(kept);
            }
            _ => {}
        }
        Ok(out)
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
pub(crate) static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for SecretsManager {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.crud.is_none() {
            return Ok(OpOutput::json(self.versions_op(ctx, meta.name, &input)?));
        }
        self.precheck(ctx, meta.name, &input)?;
        let keep = input.clone();
        let out = self.generic.serve_now(ctx, meta, input)?;
        self.decorate(ctx, meta.name, &keep, out)
    }
}
