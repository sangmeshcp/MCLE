//! Multi-Region keys. A primary and its replicas are separate records, one per Region, that
//! share one engine key, so material, versions and ciphertexts are the same in all of them.

use crate::{err, invalid_state, unsupported, validation, Kms, KEY};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, CrudTarget, OpInput, RequestContext, Store};
use serde_json::{json, Value};

/// Where the primary and the replicas of one key are.
pub(crate) struct Regions {
    pub primary: String,
    pub replicas: Vec<String>,
}

impl Regions {
    fn to_json(&self) -> Value {
        json!({"primary": self.primary, "replicas": self.replicas})
    }
}

pub(crate) fn is_multi_region(rec: &CrudRecord) -> bool {
    rec.body["MultiRegion"] == true && rec.name.starts_with("mrk-")
}

fn account_region(rec: &CrudRecord) -> (&str, &str) {
    let mut parts = rec.id.split('/');
    (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    )
}

/// The key ARN in another Region.
fn arn_in(arn: &str, region: &str) -> String {
    let mut parts: Vec<&str> = arn.splitn(6, ':').collect();
    if parts.len() == 6 {
        parts[3] = region;
    }
    parts.join(":")
}

impl Kms {
    fn regions_store(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "kms-multiregion")
    }

    pub(crate) fn engine_key(rec: &CrudRecord) -> String {
        if is_multi_region(rec) {
            format!("aws/{}/mrk/{}", account_region(rec).0, rec.name)
        } else {
            format!("aws/{}", rec.id)
        }
    }

    pub(crate) fn regions(&self, ctx: &RequestContext, rec: &CrudRecord) -> Regions {
        let (account, region) = account_region(rec);
        let stored = self
            .regions_store()
            .get(&ctx.sandbox, &format!("{account}/{}", rec.name));
        match stored {
            Some(v) => Regions {
                primary: v["primary"].as_str().unwrap_or(region).to_string(),
                replicas: v["replicas"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r.as_str().map(str::to_string))
                    .collect(),
            },
            None => Regions {
                primary: region.to_string(),
                replicas: Vec::new(),
            },
        }
    }

    fn save_regions(
        &self,
        ctx: &RequestContext,
        rec: &CrudRecord,
        regions: &Regions,
    ) -> Result<(), CloudError> {
        let key = format!("{}/{}", account_region(rec).0, rec.name);
        self.regions_store()
            .put(&ctx.sandbox, &key, &regions.to_json())
    }

    /// The same key's record in `region`.
    pub(crate) fn record_in(
        &self,
        ctx: &RequestContext,
        rec: &CrudRecord,
        region: &str,
    ) -> Option<CrudRecord> {
        let id = format!("{}/{region}/{}", account_region(rec).0, rec.name);
        self.generic.engine().get(&ctx.sandbox, KEY, &id)
    }

    pub(crate) fn is_replica(&self, ctx: &RequestContext, rec: &CrudRecord) -> bool {
        is_multi_region(rec) && self.regions(ctx, rec).primary != account_region(rec).1
    }

    /// Whether the record's deletion date has passed.
    pub(crate) fn deletion_due(&self, rec: &CrudRecord) -> bool {
        let now = self.host.clock.now().unix_timestamp() as f64;
        rec.body["KeyState"] == "PendingDeletion"
            && rec.body["DeletionDate"].as_f64().is_some_and(|t| t <= now)
    }

    /// Deletes a key whose deletion is due. Material stays while a replica uses it.
    pub(crate) fn reap(&self, ctx: &RequestContext, rec: &CrudRecord) -> Result<(), CloudError> {
        if self.is_replica(ctx, rec) {
            let mut regions = self.regions(ctx, rec);
            let own = account_region(rec).1;
            regions.replicas.retain(|r| r != own);
            self.save_regions(ctx, rec, &regions)?;
            self.generic.engine().delete(&ctx.sandbox, KEY, &rec.id);
            let primary = self.record_in(ctx, rec, &regions.primary);
            if let Some(primary) = primary.filter(|p| {
                regions.replicas.is_empty() && p.body["KeyState"] == "PendingReplicaDeletion"
            }) {
                // The waiting period starts when the last replica is gone.
                let days = primary.body["PendingDeletionWindowInDays"]
                    .as_i64()
                    .unwrap_or(30);
                let mut body = primary.body.clone();
                body["KeyState"] = json!("PendingDeletion");
                body["DeletionDate"] = json!(
                    rec.body["DeletionDate"].as_f64().unwrap_or_default() + (days * 86400) as f64
                );
                self.save(ctx, primary, body)?;
            }
        } else {
            self.keys.delete(&ctx.sandbox, &Self::engine_key(rec));
            self.generic.engine().delete(&ctx.sandbox, KEY, &rec.id);
            if is_multi_region(rec) {
                let key = format!("{}/{}", account_region(rec).0, rec.name);
                self.regions_store().delete(&ctx.sandbox, &key);
            }
        }
        Ok(())
    }

    /// `MultiRegionConfiguration` of a key's metadata.
    pub(crate) fn configuration(&self, ctx: &RequestContext, rec: &CrudRecord) -> Value {
        let regions = self.regions(ctx, rec);
        let arn = rec.body["Arn"].as_str().unwrap_or_default();
        let named = |region: &str| json!({"Arn": arn_in(arn, region), "Region": region});
        let kind = if regions.primary == account_region(rec).1 {
            "PRIMARY"
        } else {
            "REPLICA"
        };
        json!({
            "MultiRegionKeyType": kind,
            "PrimaryKey": named(&regions.primary),
            "ReplicaKeys": regions.replicas.iter().map(|r| named(r)).collect::<Vec<_>>(),
        })
    }

    /// Replaces a new key's record with one whose id marks it as multi-Region.
    pub(crate) fn make_primary(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
    ) -> Result<CrudRecord, CloudError> {
        let name = format!("mrk-{}", rec.name.replace('-', ""));
        let target = CrudTarget {
            id: rec.id.replace(&rec.name, &name),
            name: name.clone(),
            parent: rec.parent.clone(),
        };
        let mut body = rec.body.clone();
        body["Arn"] = json!(body["Arn"]
            .as_str()
            .unwrap_or_default()
            .replace(&rec.name, &name));
        body["KeyId"] = json!(name);
        body["MultiRegion"] = json!(true);
        self.generic.engine().delete(&ctx.sandbox, KEY, &rec.id);
        self.generic
            .engine()
            .create(&ctx.sandbox, KEY, &target, body)?
            .ok_or_else(|| CloudError::internal("key id collision"))
    }

    pub(crate) fn replicate(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let key_id = input.body_str("KeyId").unwrap_or_default();
        let source = self.find(ctx, key_id)?;
        let arn = Self::arn_of(&source);
        if !is_multi_region(&source) {
            return Err(unsupported(format!("{arn} is not a multi-Region key.")));
        }
        if self.is_replica(ctx, &source) {
            return Err(unsupported(format!("{arn} is not a primary key.")));
        }
        match source.body["KeyState"].as_str().unwrap_or_default() {
            "Enabled" => {}
            "Disabled" => {
                return Err(err(
                    ErrorKind::Conflict,
                    "DisabledException",
                    format!("{arn} is disabled."),
                ))
            }
            s => return Err(invalid_state(format!("{arn} is {s}."))),
        }
        let region = input.body_str("ReplicaRegion").unwrap_or_default();
        let parts: Vec<&str> = region.split('-').collect();
        let named = (3..=4).contains(&parts.len())
            && parts[..parts.len() - 1]
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
            && parts.last().is_some_and(|n| n.parse::<u8>().is_ok());
        if !named {
            return Err(validation("ReplicaRegion is not a Region name"));
        }
        let own = account_region(&source).1;
        let partition = |r: &str| (r.starts_with("cn-"), r.starts_with("us-gov-"));
        if partition(region) != partition(own) {
            return Err(unsupported("A replica is in the primary key's partition."));
        }
        if region == own || self.record_in(ctx, &source, region).is_some() {
            return Err(err(
                ErrorKind::AlreadyExists,
                "AlreadyExistsException",
                format!("{} already exists.", arn_in(&arn, region)),
            ));
        }
        let mut body = source.body.clone();
        if let Some(o) = body.as_object_mut() {
            for f in [
                "KeyRotationEnabled",
                "RotationPeriodInDays",
                "NextRotationDate",
            ] {
                o.remove(f);
            }
        }
        let now = crate::epoch(self.host.clock.now());
        body["Arn"] = json!(arn_in(&arn, region));
        body["CreationDate"] = now;
        body["Description"] = json!(input.body_str("Description").unwrap_or_default());
        body["Tags"] = match &input.body["Tags"] {
            Value::Null => json!([]),
            t => t.clone(),
        };
        // A replica has its own policy, the default one unless given.
        body["Policy"] = json!(input.body_str("Policy").unwrap_or(DEFAULT_POLICY));
        let target = CrudTarget {
            id: format!("{}/{region}/{}", account_region(&source).0, source.name),
            name: source.name.clone(),
            parent: source.parent.replace(own, region),
        };
        let replica = self
            .generic
            .engine()
            .create(&ctx.sandbox, KEY, &target, body)?
            .ok_or_else(|| invalid_state("The replica already exists."))?;
        let mut regions = self.regions(ctx, &source);
        regions.replicas.push(region.to_string());
        self.save_regions(ctx, &source, &regions)?;
        let mut metadata = replica.body.clone();
        metadata["MultiRegionConfiguration"] = self.configuration(ctx, &replica);
        if let Some(o) = metadata.as_object_mut() {
            o.remove("Policy");
            o.remove("Tags");
        }
        Ok(json!({
            "ReplicaKeyMetadata": metadata,
            "ReplicaPolicy": replica.body["Policy"],
            "ReplicaTags": replica.body["Tags"],
        }))
    }

    pub(crate) fn update_primary(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let source = self.find(ctx, input.body_str("KeyId").unwrap_or_default())?;
        let arn = Self::arn_of(&source);
        if !is_multi_region(&source) || self.is_replica(ctx, &source) {
            return Err(unsupported(format!(
                "{arn} is not a multi-Region primary key."
            )));
        }
        let region = input.body_str("PrimaryRegion").unwrap_or_default();
        let mut regions = self.regions(ctx, &source);
        if region == regions.primary {
            return Ok(json!({}));
        }
        let next = self
            .record_in(ctx, &source, region)
            .filter(|_| regions.replicas.iter().any(|r| r == region))
            .ok_or_else(|| unsupported(format!("{arn} has no replica in {region}.")))?;
        for rec in [&source, &next] {
            if rec.body["KeyState"] != "Enabled" {
                return Err(invalid_state("Both keys must be enabled."));
            }
        }
        // Rotation is set on the primary.
        let mut to = next.body.clone();
        let mut from = source.body.clone();
        for f in [
            "KeyRotationEnabled",
            "RotationPeriodInDays",
            "NextRotationDate",
        ] {
            if let Some(v) = from.as_object_mut().and_then(|o| o.remove(f)) {
                to[f] = v;
            }
        }
        regions.replicas.retain(|r| r != region);
        regions
            .replicas
            .push(std::mem::replace(&mut regions.primary, region.to_string()));
        self.save_regions(ctx, &source, &regions)?;
        self.save(ctx, next, to)?;
        self.save(ctx, source, from)?;
        Ok(json!({}))
    }
}

const DEFAULT_POLICY: &str = r#"{"Version":"2012-10-17","Id":"key-default-1","Statement":[{"Sid":"Enable IAM User Permissions","Effect":"Allow","Principal":{"AWS":"*"},"Action":"kms:*","Resource":"*"}]}"#;
