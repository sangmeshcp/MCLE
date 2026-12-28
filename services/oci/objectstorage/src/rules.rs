//! Retention rules, replication policies, copies and their work requests.

use crate::objects::{Bucket, Objects};
use mcle_engine_object::{Conditions, NewObject, Versioning};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, Host, OpInput, RequestContext, SandboxId, Store};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

/// Keys: `rule/{bucket}/{id}`, `repl/{source}`, `dest/{destination}` and `wr/{id}`, where a
/// bucket is [`Bucket::key`].
pub fn store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), "oci-objectstorage")
}

fn error(status: u16, code: &str, message: impl Into<String>) -> CloudError {
    let kind = match status {
        404 => ErrorKind::NotFound,
        409 => ErrorKind::Conflict,
        403 => ErrorKind::AccessDenied,
        _ => ErrorKind::InvalidArgument,
    };
    CloudError::new(kind, message)
        .with_code(code)
        .with_status(status)
}

fn invalid(message: impl Into<String>) -> CloudError {
    error(400, "InvalidParameter", message)
}

fn parse_time(v: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(v.as_str()?, &Rfc3339).ok()
}

/// A rule's duration; `None` retains for good.
fn length(rule: &Value) -> Option<Duration> {
    let amount = rule["duration"]["timeAmount"].as_i64()?;
    let days = match rule["duration"]["timeUnit"].as_str() {
        Some("YEARS") => amount.saturating_mul(365),
        _ => amount,
    };
    Some(Duration::days(days.min(365 * 1000)))
}

fn check_duration(v: &Value) -> Result<(), CloudError> {
    let ok = v.is_null()
        || (v["timeAmount"].as_i64().is_some_and(|n| n > 0)
            && matches!(v["timeUnit"].as_str(), Some("DAYS" | "YEARS")));
    ok.then_some(())
        .ok_or_else(|| invalid("duration needs a positive timeAmount and a unit of DAYS or YEARS"))
}

impl Objects {
    fn state(&self) -> Store<Value> {
        store(&self.host)
    }

    pub fn rules(&self, sb: &SandboxId, b: &Bucket) -> Vec<Value> {
        self.state()
            .list(sb, &format!("rule/{}/", b.key()))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    pub fn replication(&self, sb: &SandboxId, b: &Bucket) -> Option<Value> {
        self.state().get(sb, &format!("repl/{}", b.key()))
    }

    pub fn replication_source(&self, sb: &SandboxId, b: &Bucket) -> Option<Value> {
        self.state().get(sb, &format!("dest/{}", b.key()))
    }

    /// Whether a retention rule keeps the object last modified at `modified`.
    pub fn retains(&self, sb: &SandboxId, b: &Bucket, modified: OffsetDateTime) -> bool {
        let now = self.host.clock.now();
        self.rules(sb, b)
            .iter()
            .any(|r| length(r).is_none_or(|d| now < modified + d))
    }

    /// Refuses a write to `name`: the bucket replicates another, or a rule retains the object.
    pub fn writable(&self, ctx: &RequestContext, b: &Bucket, name: &str) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        if self.replication_source(sb, b).is_some() {
            return Err(error(
                403,
                "NotAllowed",
                format!(
                    "The bucket '{}' is a replication destination and is read-only",
                    b.name
                ),
            ));
        }
        match self.engine.get(sb, &b.key(), name, None) {
            Ok(v) if self.retains(sb, b, v.modified) => Err(error(
                403,
                "RetentionRuleViolation",
                format!("The object '{name}' is protected by a retention rule"),
            )),
            _ => Ok(()),
        }
    }

    /// Brings `name` in the replication destination in line with the source.
    pub fn replicate(&self, ctx: &RequestContext, b: &Bucket, dest: &Bucket, name: &str) {
        let sb = &ctx.sandbox;
        match self.engine.get(sb, &b.key(), name, None) {
            Ok(v) => {
                let obj = NewObject {
                    data: v.data,
                    etag: v.etag,
                    meta: v.meta,
                    parts: v.parts,
                    id: None,
                };
                let any = Conditions::default();
                if self
                    .engine
                    .put(sb, &dest.key(), name, obj, dest.versioning, &any)
                    .is_err()
                {
                    return;
                }
            }
            Err(_) => {
                if self
                    .engine
                    .delete(sb, &dest.key(), name, None, dest.versioning)
                    .is_err()
                {
                    return;
                }
            }
        }
        if let Some(mut p) = self.replication(sb, b) {
            p["timeLastSync"] = json!(mcle_cloud_oci::ts(self.host.clock.now()));
            let _ = self.state().put(sb, &format!("repl/{}", b.key()), &p);
        }
    }

    /// Forgets the rules and replication of a deleted bucket.
    pub fn forget(&self, ctx: &RequestContext, b: &Bucket) {
        let sb = &ctx.sandbox;
        let state = self.state();
        for (key, _) in state.list(sb, &format!("rule/{}/", b.key())) {
            state.delete(sb, &key);
        }
        if let Some(p) = state.delete(sb, &format!("repl/{}", b.key())) {
            let dest = format!(
                "dest/oci/{}/{}",
                b.namespace,
                p["destinationBucketName"].as_str().unwrap_or_default()
            );
            state.delete(sb, &dest);
        }
    }

    pub fn retention_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let id = input.param("retentionRuleId").unwrap_or_default();
        let key = |id: &str| format!("rule/{}/{id}", b.key());
        let found = || {
            self.state().get(sb, &key(id)).ok_or_else(|| {
                error(
                    404,
                    "RetentionRuleNotFound",
                    format!("The retention rule '{id}' does not exist"),
                )
            })
        };
        let now = self.host.clock.now();
        let locked = |r: &Value| parse_time(&r["timeRuleLocked"]).is_some_and(|t| t <= now);
        let lock_time = |v: &Value, duration: &Value| -> Result<(), CloudError> {
            if v.is_null() {
                return Ok(());
            }
            let at = parse_time(v).ok_or_else(|| invalid("timeRuleLocked is not a date-time"))?;
            if duration.is_null() {
                return Err(invalid("An indefinite retention rule cannot be locked"));
            }
            if at < now + Duration::days(14) {
                return Err(invalid("timeRuleLocked must be at least 14 days from now"));
            }
            Ok(())
        };
        let save = |r: Value| -> Result<Value, CloudError> {
            let id = r["id"].as_str().unwrap_or_default().to_string();
            self.state().put(sb, &key(&id), &r)?;
            Ok(r)
        };
        match op {
            "ListRetentionRules" => Ok(json!({"items": self.rules(sb, b)})),
            "GetRetentionRule" => found(),
            "CreateRetentionRule" => {
                if b.versioning == Versioning::Enabled {
                    return Err(error(
                        409,
                        "Conflict",
                        "Retention rules cannot be added to a bucket with versioning enabled",
                    ));
                }
                if self.replication_source(sb, b).is_some() {
                    return Err(error(
                        409,
                        "Conflict",
                        "Retention rules cannot be added to a replication destination bucket",
                    ));
                }
                let body = &input.body;
                check_duration(&body["duration"])?;
                lock_time(&body["timeRuleLocked"], &body["duration"])?;
                if self.rules(sb, b).len() >= 100 {
                    return Err(invalid("A bucket holds at most 100 retention rules"));
                }
                let id = self.host.ids.uuid().to_string();
                let stamp = mcle_cloud_oci::ts(now);
                save(json!({
                    "id": id,
                    "displayName": body["displayName"].as_str().map_or_else(|| id.clone(), str::to_string),
                    "duration": body["duration"],
                    "etag": self.host.ids.uuid().to_string(),
                    "timeRuleLocked": body["timeRuleLocked"],
                    "timeCreated": stamp,
                    "timeModified": stamp,
                }))
            }
            "UpdateRetentionRule" => {
                let mut rule = found()?;
                let body = &input.body;
                if let Some(d) = body.get("duration") {
                    check_duration(d)?;
                    let shorter = match (length(&rule), length(&json!({"duration": d}))) {
                        (Some(old), Some(new)) => new < old,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    if locked(&rule) && shorter {
                        return Err(error(
                            403,
                            "NotAllowed",
                            "The duration of a locked retention rule can only be increased",
                        ));
                    }
                    rule["duration"] = d.clone();
                }
                if let Some(t) = body.get("timeRuleLocked") {
                    if locked(&rule) && *t != rule["timeRuleLocked"] {
                        return Err(error(403, "NotAllowed", "The rule is locked"));
                    }
                    if *t != rule["timeRuleLocked"] {
                        lock_time(t, &rule["duration"])?;
                        rule["timeRuleLocked"] = t.clone();
                    }
                }
                if let Some(n) = body["displayName"].as_str() {
                    rule["displayName"] = json!(n);
                }
                rule["etag"] = json!(self.host.ids.uuid().to_string());
                rule["timeModified"] = json!(mcle_cloud_oci::ts(now));
                save(rule)
            }
            _ => {
                if locked(&found()?) {
                    return Err(error(
                        403,
                        "NotAllowed",
                        "A locked retention rule can only be deleted with its bucket",
                    ));
                }
                self.state().delete(sb, &key(id));
                Ok(Value::Null)
            }
        }
    }

    /// `dest` is the destination bucket `CreateReplicationPolicy` names.
    pub fn create_replication(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        dest: &Bucket,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let conflict = |m: &str| error(409, "Conflict", m);
        let name = input.body["name"].as_str().unwrap_or_default();
        let region = input.body["destinationRegionName"]
            .as_str()
            .unwrap_or_default();
        if name.is_empty() || region.is_empty() {
            return Err(invalid("name and destinationRegionName are required"));
        }
        if dest.name == b.name {
            return Err(invalid("A bucket cannot replicate to itself"));
        }
        if self.replication(sb, b).is_some() {
            return Err(conflict("The bucket already has a replication policy"));
        }
        if self.replication_source(sb, b).is_some() || self.replication(sb, dest).is_some() {
            return Err(conflict("Chained replication is not supported"));
        }
        if self.replication_source(sb, dest).is_some() {
            return Err(conflict("The destination bucket already has a source"));
        }
        if !self.rules(sb, dest).is_empty() {
            return Err(conflict("The destination bucket has retention rules"));
        }
        let id = self.host.ids.uuid().to_string();
        let now = mcle_cloud_oci::ts(self.host.clock.now());
        let policy = json!({
            "id": id,
            "name": name,
            "destinationRegionName": region,
            "destinationBucketName": dest.name,
            "timeCreated": now,
            "timeLastSync": now,
            "status": "ACTIVE",
            "statusMessage": "",
        });
        let source = json!({
            "policyName": name,
            "sourceRegionName": mcle_cloud_oci::ocid::Ocids::region(ctx),
            "sourceBucketName": b.name,
        });
        self.state()
            .put(sb, &format!("repl/{}", b.key()), &policy)?;
        self.state()
            .put(sb, &format!("dest/{}", dest.key()), &source)?;
        Ok(policy)
    }

    pub fn replication_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let id = input.param("replicationId").unwrap_or_default();
        let found = || {
            self.replication(sb, b)
                .filter(|p| p["id"] == id)
                .ok_or_else(|| {
                    error(
                        404,
                        "ReplicationPolicyNotFound",
                        format!("The replication policy '{id}' does not exist"),
                    )
                })
        };
        Ok(match op {
            "ListReplicationPolicies" => {
                json!(self.replication(sb, b).into_iter().collect::<Vec<_>>())
            }
            "ListReplicationSources" => json!(self
                .replication_source(sb, b)
                .into_iter()
                .collect::<Vec<_>>()),
            "GetReplicationPolicy" => found()?,
            "DeleteReplicationPolicy" => {
                let p = found()?;
                let state = self.state();
                state.delete(sb, &format!("repl/{}", b.key()));
                let dest = p["destinationBucketName"].as_str().unwrap_or_default();
                state.delete(sb, &format!("dest/oci/{}/{dest}", b.namespace));
                Value::Null
            }
            // MakeBucketWritable, on the destination: the source's policy stops syncing.
            _ => {
                let source = self
                    .replication_source(sb, b)
                    .ok_or_else(|| invalid("The bucket is not a replication destination"))?;
                let state = self.state();
                state.delete(sb, &format!("dest/{}", b.key()));
                let from = format!(
                    "repl/oci/{}/{}",
                    b.namespace,
                    source["sourceBucketName"].as_str().unwrap_or_default()
                );
                if let Some(mut p) = state.get(sb, &from) {
                    p["status"] = json!("CLIENT_ERROR");
                    p["statusMessage"] = json!("The destination bucket was made writable");
                    state.put(sb, &from, &p)?;
                }
                Value::Null
            }
        })
    }

    /// Copies `sourceObjectName` of `b` into `dest`.
    pub fn copy(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        dest: &Bucket,
        input: &OpInput,
    ) -> Result<(String, mcle_engine_object::Version), CloudError> {
        let sb = &ctx.sandbox;
        let body = &input.body;
        let s = |f: &str| body[f].as_str().map(str::to_string);
        let source = body["sourceObjectName"].as_str().unwrap_or_default();
        let target = body["destinationObjectName"].as_str().unwrap_or_default();
        if source.is_empty() || target.is_empty() {
            return Err(invalid(
                "sourceObjectName and destinationObjectName are required",
            ));
        }
        let tier = body["destinationObjectStorageTier"].as_str();
        if tier.is_some_and(|t| !crate::objects::TIERS.contains(&t)) {
            return Err(invalid("Unknown destinationObjectStorageTier"));
        }
        let v = self
            .engine
            .get(sb, &b.key(), source, body["sourceVersionId"].as_str())
            .map_err(|_| {
                error(
                    404,
                    "ObjectNotFound",
                    format!(
                        "The object '{source}' was not found in the bucket '{}'",
                        b.name
                    ),
                )
            })?;
        let failed = |_| {
            error(
                412,
                "IfMatchFailed",
                "The precondition given in the request is not met",
            )
        };
        Conditions {
            if_match: s("sourceObjectIfMatchETag"),
            ..Default::default()
        }
        .check(Some(&v), false)
        .map_err(failed)?;
        self.readable(&v)?;
        self.writable(ctx, dest, target)?;
        let conditions = Conditions {
            if_match: s("destinationObjectIfMatchETag"),
            if_none_match: s("destinationObjectIfNoneMatchETag"),
            ..Default::default()
        };
        let mut meta = v.meta;
        if let Some(m) = body["destinationObjectMetadata"].as_object() {
            meta["metadata"] = json!(m
                .iter()
                .map(|(k, v)| (
                    k.strip_prefix("opc-meta-").unwrap_or(k).to_string(),
                    v.clone()
                ))
                .collect::<serde_json::Map<_, _>>());
        }
        if let Some(m) = meta.as_object_mut() {
            m.remove("restoredUntil");
        }
        if let Some(t) = tier {
            meta["storageTier"] = json!(t);
        }
        if dest.tier == "Archive" {
            meta["storageTier"] = json!("Archive");
        }
        meta["timeCreated"] = json!(mcle_cloud_oci::ts(self.host.clock.now()));
        let obj = NewObject {
            data: v.data,
            etag: self.host.ids.uuid().to_string(),
            meta,
            parts: v.parts,
            id: None,
        };
        let written = self
            .engine
            .put(sb, &dest.key(), target, obj, dest.versioning, &conditions)
            .map_err(|_| failed(mcle_engine_object::Precondition::Failed))?;
        Ok((target.to_string(), written))
    }

    /// Records a completed copy and returns its work request id.
    pub fn copy_work_request(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        dest: &Bucket,
        source: &str,
        target: &str,
    ) -> Result<String, CloudError> {
        let id = format!(
            "ocid1.objectstorageworkrequest.oc1..{}",
            self.host.ids.hex(60)
        );
        let now = mcle_cloud_oci::ts(self.host.clock.now());
        let resource = |action: &str, b: &Bucket, name: &str| {
            json!({
                "actionType": action,
                "entityType": "object",
                "identifier": name,
                "entityUri": format!("/n/{}/b/{}/o/{name}", b.namespace, b.name),
                "metadata": {"BUCKET": b.name, "NAMESPACE": b.namespace, "OBJECT": name},
            })
        };
        let wr = json!({
            "id": id,
            "operationType": "COPY_OBJECT",
            "status": "COMPLETED",
            "compartmentId": b.compartment,
            "bucketName": b.name,
            "resources": [resource("READ", b, source), resource("WRITTEN", dest, target)],
            "percentComplete": 100.0,
            "timeAccepted": now,
            "timeStarted": now,
            "timeFinished": now,
        });
        self.state().put(&ctx.sandbox, &format!("wr/{id}"), &wr)?;
        Ok(id)
    }

    pub fn work_request_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        if op == "ListWorkRequests" {
            let compartment = input
                .query("compartmentId")
                .ok_or_else(|| invalid("compartmentId is required"))?;
            let bucket = input.query("bucketName");
            let items: Vec<Value> = self
                .state()
                .list(sb, "wr/")
                .into_iter()
                .map(|(_, v)| v)
                .filter(|w| w["compartmentId"] == compartment)
                .filter(|w| bucket.is_none_or(|b| w["bucketName"] == b))
                .collect();
            return Ok(json!(items));
        }
        let id = input.param("workRequestId").unwrap_or_default();
        let wr = self.state().get(sb, &format!("wr/{id}")).ok_or_else(|| {
            error(
                404,
                "WorkRequestNotFound",
                format!("The work request '{id}' does not exist"),
            )
        })?;
        Ok(match op {
            "GetWorkRequest" => wr,
            _ => json!([]),
        })
    }
}
