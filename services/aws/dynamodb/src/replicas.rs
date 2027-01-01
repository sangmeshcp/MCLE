//! Global tables, version 2019.11.21: a table per region, each with its own record, whose items
//! the kvdoc engine keeps in step.

use crate::{invalid, DynamoDb, Table};
use mcle_sdk::{CloudError, CrudRecord, CrudTarget, RequestContext};
use serde_json::{json, Value};

pub(crate) const VERSION: &str = "2019.11.21";
const VIEW: &str = "NEW_AND_OLD_IMAGES";

/// Settings a change on one replica makes on all of them.
pub(crate) const SHARED: &[&str] = &[
    "AttributeDefinitions",
    "BillingMode",
    "BillingModeSummary",
    "ProvisionedThroughput",
    "OnDemandThroughput",
    "WarmThroughput",
    "GlobalSecondaryIndexes",
    "TimeToLiveDescription",
];

/// The regions of a table's replica group, its own among them; empty for a plain table.
pub(crate) fn regions(body: &Value) -> Vec<String> {
    body["_Replicas"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r.as_str().map(str::to_string))
        .collect()
}

/// `id` is `<account>/<region>/<name>`.
fn region_of(id: &str) -> &str {
    id.split('/').nth(1).unwrap_or_default()
}

fn id_in(id: &str, region: &str) -> String {
    let mut parts = id.splitn(3, '/');
    let account = parts.next().unwrap_or_default();
    let name = parts.nth(1).unwrap_or_default();
    format!("{account}/{region}/{name}")
}

fn valid_region(r: &str) -> bool {
    r.split('-').count() >= 3
        && r.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && r.ends_with(|c: char| c.is_ascii_digit())
}

/// The settings a replica request may give for its region alone.
fn overrides(body: &mut Value, request: &Value) {
    if let Some(class) = request["TableClassOverride"].as_str() {
        body["TableClassSummary"] = json!({"TableClass": class});
        body["TableClass"] = json!(class);
    }
    for k in [
        "KMSMasterKeyId",
        "ProvisionedThroughputOverride",
        "OnDemandThroughputOverride",
        "DeletionProtectionEnabled",
    ] {
        if let Some(v) = request.get(k) {
            body[k] = v.clone();
        }
    }
}

impl DynamoDb {
    fn record_at(&self, ctx: &RequestContext, id: &str) -> Option<CrudRecord> {
        self.generic.engine().get(&ctx.sandbox, "table", id)
    }

    /// The other replicas of `body`'s table, as `DescribeTable` lists them.
    pub(crate) fn replica_descriptions(
        &self,
        ctx: &RequestContext,
        id: &str,
        body: &Value,
    ) -> Vec<Value> {
        regions(body)
            .iter()
            .filter(|r| *r != region_of(id))
            .filter_map(|r| Some((r, self.record_at(ctx, &id_in(id, r))?.body)))
            .map(|(region, b)| {
                let mut d = json!({"RegionName": region, "ReplicaStatus": "ACTIVE"});
                if let Some(c) = b.get("TableClass") {
                    d["ReplicaTableClassSummary"] = json!({"TableClass": c});
                }
                for k in [
                    "KMSMasterKeyId",
                    "ProvisionedThroughputOverride",
                    "OnDemandThroughputOverride",
                ] {
                    if let Some(v) = b.get(k) {
                        d[k] = v.clone();
                    }
                }
                d
            })
            .collect()
    }

    /// Copies the settings replicas share from the table just changed to the others, and
    /// recomputes their index keys and expiry.
    pub(crate) fn share_settings(
        &self,
        ctx: &RequestContext,
        rec: &CrudRecord,
    ) -> Result<(), CloudError> {
        if Self::old_global(&rec.body) {
            return Ok(());
        }
        for region in regions(&rec.body) {
            let id = id_in(&rec.id, &region);
            let Some(other) = self.record_at(ctx, &id).filter(|_| id != rec.id) else {
                continue;
            };
            let mut b = other.body.clone();
            for k in SHARED {
                match rec.body.get(*k) {
                    Some(v) => b[*k] = v.clone(),
                    None => {
                        if let Some(o) = b.as_object_mut() {
                            o.remove(*k);
                        }
                    }
                }
            }
            let other = self.save(ctx, other, b)?;
            self.reindex(ctx, &Table::from_record(other))?;
        }
        Ok(())
    }

    /// Removes `region` from the group `group` lists, rewriting every member's list.
    pub(crate) fn set_regions(
        &self,
        ctx: &RequestContext,
        id: &str,
        group: &[String],
    ) -> Result<(), CloudError> {
        for region in group {
            let Some(rec) = self.record_at(ctx, &id_in(id, region)) else {
                continue;
            };
            let mut b = rec.body.clone();
            if group.len() > 1 || Self::old_global(&b) {
                b["_Replicas"] = json!(group);
                b["GlobalTableVersion"] = json!(Self::group_version(&b));
            } else if let Some(o) = b.as_object_mut() {
                o.remove("_Replicas");
                o.remove("GlobalTableVersion");
            }
            self.save(ctx, rec, b)?;
        }
        Ok(())
    }

    /// Takes the table `id` out of its group, before it is deleted or once it is.
    pub(crate) fn leave_group(
        &self,
        ctx: &RequestContext,
        id: &str,
        group: &[String],
    ) -> Result<(), CloudError> {
        self.items
            .unlink(&ctx.sandbox, id)
            .map_err(|e| invalid(e.message))?;
        let rest: Vec<String> = group
            .iter()
            .filter(|r| *r != region_of(id))
            .cloned()
            .collect();
        self.set_regions(ctx, id, &rest)
    }

    /// Adds a replica of `t` in the region `request` names.
    fn create_replica(
        &self,
        ctx: &RequestContext,
        t: &Table,
        request: &Value,
    ) -> Result<(), CloudError> {
        let region = request["RegionName"].as_str().unwrap_or_default();
        let here = region_of(&t.record.id).to_string();
        if !valid_region(region) {
            return Err(invalid(format!("Region {region} is not supported")));
        }
        let id = id_in(&t.record.id, region);
        if region == here || regions(&t.record.body).iter().any(|r| r == region) {
            return Err(invalid(format!(
                "Failed to create a new replica of table: '{}' because one or more replicas already existed as tables. Region: {region}",
                t.name
            )));
        }
        if self.record_at(ctx, &id).is_some() {
            return Err(invalid(format!(
                "A table named '{}' already exists in region {region}",
                t.name
            )));
        }

        // Replication reads the streams, so every replica has one with both images.
        let source = self
            .record_at(ctx, &t.record.id)
            .unwrap_or_else(|| t.record.clone());
        let mut body = source.body.clone();
        match t.stream.as_deref() {
            Some(VIEW) => {}
            Some(_) => {
                return Err(invalid(
                    "Global tables require the stream view type NEW_AND_OLD_IMAGES",
                ))
            }
            None => {
                self.start_stream(ctx, &t.container, &t.arn, &mut body)?;
                body["StreamSpecification"] =
                    json!({"StreamEnabled": true, "StreamViewType": VIEW});
            }
        }
        let source = self.save(ctx, source, body)?;

        let mut body = source.body.clone();
        let here_part = format!(":{here}:");
        let arn = t.arn.replacen(&here_part, &format!(":{region}:"), 1);
        body["TableArn"] = json!(arn);
        body["TableId"] = json!(self.host.ids.uuid());
        if let Some(o) = body.as_object_mut() {
            for k in [
                "_Pitr",
                "_Replicas",
                "Tags",
                "ResourcePolicy",
                "DeletionProtectionEnabled",
                "KMSMasterKeyId",
                "ProvisionedThroughputOverride",
                "OnDemandThroughputOverride",
            ] {
                o.remove(k);
            }
        }
        body["DeletionProtectionEnabled"] = json!(false);
        body["Tags"] = json!([]);
        overrides(&mut body, request);
        self.start_stream(ctx, &id, &arn, &mut body)?;
        let target = CrudTarget {
            id: id.clone(),
            name: source.name.clone(),
            parent: source.parent.replace(&here, region),
        };
        self.generic
            .engine()
            .create(&ctx.sandbox, "table", &target, body)?
            .ok_or_else(|| invalid(format!("Table already exists: {}", t.name)))?;
        self.items
            .link(&ctx.sandbox, &t.container, &id)
            .map_err(|e| invalid(e.message))?;
        let mut group = regions(&source.body);
        if group.is_empty() {
            group.push(here);
        }
        group.push(region.to_string());
        self.set_regions(ctx, &t.record.id, &group)
    }

    /// Refuses `ReplicaUpdates` of which any entry cannot be applied, so none is.
    pub(crate) fn check_replicas(
        &self,
        ctx: &RequestContext,
        name: &str,
        updates: &[Value],
    ) -> Result<(), CloudError> {
        let t = self.table(ctx, name)?;
        let here = region_of(&t.record.id).to_string();
        let mut group = regions(&t.record.body);
        let mut removed = Vec::new();
        for u in updates {
            let region = |r: &Value| r["RegionName"].as_str().unwrap_or_default().to_string();
            if let Some(c) = u.get("Create") {
                let region = region(c);
                if !valid_region(&region) {
                    return Err(invalid(format!("Region {region} is not supported")));
                }
                if region == here || group.contains(&region) {
                    return Err(invalid(format!(
                        "Failed to create a new replica of table: '{}' because one or more replicas already existed as tables. Region: {region}",
                        t.name
                    )));
                }
                if !removed.contains(&region)
                    && self.record_at(ctx, &id_in(&t.record.id, &region)).is_some()
                {
                    return Err(invalid(format!(
                        "A table named '{}' already exists in region {region}",
                        t.name
                    )));
                }
                if t.stream.as_deref().is_some_and(|v| v != VIEW) {
                    return Err(invalid(
                        "Global tables require the stream view type NEW_AND_OLD_IMAGES",
                    ));
                }
                group.push(region);
                continue;
            }
            let Some(change) = u.get("Delete").or_else(|| u.get("Update")) else {
                return Err(invalid("ReplicaUpdates must name Create, Update or Delete"));
            };
            let region = region(change);
            if !group.contains(&region) {
                return Err(invalid(format!(
                    "Replica specified in the Replica Update or Replica Delete action of the request was not found. Region: {region}"
                )));
            }
            if u.get("Delete").is_some() {
                if region == here {
                    return Err(invalid(
                        "Cannot delete the replica in the region the request is made in",
                    ));
                }
                if self
                    .record_at(ctx, &id_in(&t.record.id, &region))
                    .is_some_and(|r| r.body["DeletionProtectionEnabled"] == true)
                {
                    return Err(invalid("The replica is protected against deletion"));
                }
                group.retain(|r| *r != region);
                removed.push(region);
            }
        }
        Ok(())
    }

    /// Applies `ReplicaUpdates`. The caller holds the tables lock.
    pub(crate) fn update_replicas(
        &self,
        ctx: &RequestContext,
        name: &str,
        updates: &[Value],
    ) -> Result<(), CloudError> {
        for u in updates {
            let t = self.table(ctx, name)?;
            let group = regions(&t.record.body);
            let member = |request: &Value| {
                let region = request["RegionName"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if group.contains(&region) {
                    Ok(region)
                } else {
                    Err(invalid(format!(
                        "Replica specified in the Replica Update or Replica Delete action of the request was not found. Region: {region}"
                    )))
                }
            };
            if let Some(c) = u.get("Create") {
                self.create_replica(ctx, &t, c)?;
            } else if let Some(d) = u.get("Delete") {
                let region = member(d)?;
                if region == region_of(&t.record.id) {
                    return Err(invalid(
                        "Cannot delete the replica in the region the request is made in",
                    ));
                }
                let id = id_in(&t.record.id, &region);
                if self
                    .record_at(ctx, &id)
                    .is_some_and(|r| r.body["DeletionProtectionEnabled"] == true)
                {
                    return Err(invalid("The replica is protected against deletion"));
                }
                self.leave_group(ctx, &id, &group)?;
                self.items.drop_container(&ctx.sandbox, &id);
                self.generic.engine().delete(&ctx.sandbox, "table", &id);
            } else if let Some(up) = u.get("Update") {
                let id = id_in(&t.record.id, &member(up)?);
                if let Some(rec) = self.record_at(ctx, &id) {
                    let mut b = rec.body.clone();
                    overrides(&mut b, up);
                    self.save(ctx, rec, b)?;
                }
            } else {
                return Err(invalid("ReplicaUpdates must name Create, Update or Delete"));
            }
        }
        Ok(())
    }
}
