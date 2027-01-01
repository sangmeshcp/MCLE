//! ListLogGroups, KMS key association, data protection policies and destinations.

use crate::{error, parent, str_of, Logs, LOG_GROUP};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{Body, CloudError, OpOutput, RequestContext};
use serde_json::{json, Value};

const DESTINATION: &str = "logs_destination";
const PROTECTION: &str = "data_protection_policy";

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "InvalidParameterException", msg)
}

fn missing(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::NotFound, "ResourceNotFoundException", msg)
}

fn account_region(ctx: &RequestContext) -> (String, String) {
    let p = parent(ctx);
    let (a, r) = p.split_once('/').unwrap_or(("000000000000", "us-east-1"));
    (a.into(), r.into())
}

/// Alternatives separated by `|`, each a substring or, after `^`, a prefix.
fn name_matches(pattern: &str, name: &str) -> bool {
    pattern.split('|').any(|p| match p.strip_prefix('^') {
        Some(prefix) => name.starts_with(prefix),
        None => name.contains(p),
    })
}

fn public(rec: &CrudRecord) -> Value {
    let mut v = rec.body.clone();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    v
}

impl Logs {
    /// Applies DescribeLogGroups' filters and paging to every group of the region.
    pub(crate) fn select_groups(mut out: OpOutput, b: &Value) -> Result<OpOutput, CloudError> {
        for k in [
            "accountIdentifiers",
            "includeLinkedAccounts",
            "logGroupIdentifiers",
        ] {
            if !(b[k].is_null() || b[k] == false) {
                return Err(invalid(format!("MCLE does not support the {k} filter.")));
            }
        }
        let prefix = str_of(b, "logGroupNamePrefix");
        let pattern = str_of(b, "logGroupNamePattern");
        if !prefix.is_empty() && !pattern.is_empty() {
            return Err(invalid(
                "logGroupNamePrefix and logGroupNamePattern are mutually exclusive.",
            ));
        }
        let class = str_of(b, "logGroupClass");
        let limit = b["limit"].as_i64().unwrap_or(50);
        if !(1..=50).contains(&limit) {
            return Err(invalid("limit must be between 1 and 50."));
        }
        let at = match str_of(b, "nextToken") {
            "" => 0,
            t => t
                .parse::<usize>()
                .map_err(|_| invalid("The specified nextToken is invalid."))?,
        };
        if let Body::Json(v) = &mut out.body {
            let mut all = v["logGroups"].as_array().cloned().unwrap_or_default();
            all.retain(|g| {
                let name = str_of(g, "logGroupName");
                name.starts_with(prefix)
                    && name.contains(pattern)
                    && (class.is_empty() || g["logGroupClass"] == class)
            });
            all.sort_by(|a, b| str_of(a, "logGroupName").cmp(str_of(b, "logGroupName")));
            let size = limit as usize;
            let total = all.len();
            v["logGroups"] = json!(all.into_iter().skip(at).take(size).collect::<Vec<_>>());
            if at + size < total {
                v["nextToken"] = json!((at + size).to_string());
            }
        }
        Ok(out)
    }

    pub(crate) fn list_groups(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        for k in [
            "includeLinkedAccounts",
            "accountIdentifiers",
            "dataSources",
            "fieldIndexNames",
            "logGroupTags",
        ] {
            if !(b[k].is_null() || b[k] == false) {
                return Err(invalid(format!("MCLE does not support the {k} filter.")));
            }
        }
        let pattern = str_of(b, "logGroupNamePattern");
        let bare = pattern.replace(['|', '^'], "");
        if !bare
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_/#.".contains(c))
        {
            return Err(invalid(
                "MCLE supports log group name patterns made of names, ^ and |.",
            ));
        }
        let class = str_of(b, "logGroupClass");
        let limit = b["limit"].as_i64().unwrap_or(50);
        if !(1..=1000).contains(&limit) {
            return Err(invalid("limit must be between 1 and 1000."));
        }
        let (account, region) = account_region(ctx);
        let mut recs = self.engine.list(&ctx.sandbox, LOG_GROUP, &parent(ctx));
        recs.sort_by(|a, b| a.name.cmp(&b.name));
        let all: Vec<Value> = recs
            .into_iter()
            .filter(|r| pattern.is_empty() || name_matches(pattern, &r.name))
            .filter_map(|r| {
                let of = r.body["logGroupClass"].as_str().unwrap_or("STANDARD");
                (class.is_empty() || class == of).then(|| {
                    json!({
                        "logGroupName": r.name, "logGroupClass": of,
                        "logGroupArn": format!("arn:aws:logs:{region}:{account}:log-group:{}", r.name),
                    })
                })
            })
            .collect();
        let at = match str_of(b, "nextToken") {
            "" => 0,
            t => t
                .parse::<usize>()
                .map_err(|_| invalid("The specified nextToken is invalid."))?,
        };
        let size = limit as usize;
        let mut out = json!({"logGroups": all.iter().skip(at).take(size).collect::<Vec<_>>()});
        if at + size < all.len() {
            out["nextToken"] = json!((at + size).to_string());
        }
        Ok(out)
    }

    fn group_record(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, LOG_GROUP, &format!("{}/{name}", parent(ctx)))
            .ok_or_else(|| missing("The specified log group does not exist."))
    }

    pub(crate) fn kms_key(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = b["logGroupName"].as_str();
        let resource = b["resourceIdentifier"].as_str();
        let group = match (name, resource) {
            (Some(n), None) => n.to_string(),
            (None, Some(r)) => match r.split_once(":log-group:") {
                Some((_, rest)) => rest.trim_end_matches(":*").to_string(),
                None => {
                    return Err(invalid(
                        "MCLE associates keys with log groups only, not with query results.",
                    ))
                }
            },
            _ => {
                return Err(invalid(
                    "Specify one of logGroupName and resourceIdentifier.",
                ))
            }
        };
        let rec = self.group_record(ctx, &group)?;
        let mut body = rec.body.clone();
        if op == "AssociateKmsKey" {
            let key = str_of(b, "kmsKeyId");
            if !(key.starts_with("arn:") && key.contains(":kms:")) {
                return Err(invalid("kmsKeyId must be the ARN of a KMS key."));
            }
            body["kmsKeyId"] = json!(key);
        } else if let Some(o) = body.as_object_mut() {
            o.remove("kmsKeyId");
        }
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    fn upsert_record(
        &self,
        ctx: &RequestContext,
        ty: &str,
        name: &str,
        body: Value,
    ) -> Result<(), CloudError> {
        let id = format!("{}/{name}", parent(ctx));
        match self.engine.get(&ctx.sandbox, ty, &id) {
            Some(rec) => {
                self.engine.replace(&ctx.sandbox, rec, body)?;
            }
            None => {
                let target = CrudTarget {
                    id,
                    name: name.to_string(),
                    parent: parent(ctx),
                };
                self.engine.create(&ctx.sandbox, ty, &target, body)?;
            }
        }
        Ok(())
    }

    pub(crate) fn data_protection(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let identifier = str_of(b, "logGroupIdentifier");
        let group = identifier
            .split_once(":log-group:")
            .map_or(identifier, |(_, rest)| rest.trim_end_matches(":*"));
        self.group_record(ctx, group)?;
        let id = format!("{}/{group}", parent(ctx));
        let existing = self.engine.get(&ctx.sandbox, PROTECTION, &id);
        match op {
            "PutDataProtectionPolicy" => {
                let document = str_of(b, "policyDocument");
                if !serde_json::from_str::<Value>(document).is_ok_and(|d| d["Statement"].is_array())
                {
                    return Err(invalid("policyDocument is not a valid policy."));
                }
                let now = self.host.clock.now().unix_timestamp() * 1000;
                let body = json!({
                    "logGroupIdentifier": identifier, "policyDocument": document,
                    "lastUpdatedTime": now,
                });
                self.upsert_record(ctx, PROTECTION, group, body.clone())?;
                Ok(body)
            }
            "GetDataProtectionPolicy" => {
                Ok(existing.map_or_else(|| json!({"logGroupIdentifier": identifier}), |r| r.body))
            }
            _ => {
                if existing.is_none() {
                    return Err(missing("The log group has no data protection policy."));
                }
                self.engine.delete(&ctx.sandbox, PROTECTION, &id);
                Ok(json!({}))
            }
        }
    }

    pub(crate) fn destinations(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "destinationName");
        let id = format!("{}/{name}", parent(ctx));
        let existing = self.engine.get(&ctx.sandbox, DESTINATION, &id);
        match op {
            "PutDestination" => {
                let (target, role) = (str_of(b, "targetArn"), str_of(b, "roleArn"));
                if name.is_empty() || name.contains([':', '*']) {
                    return Err(invalid("Invalid destinationName."));
                }
                if !target.starts_with("arn:") || !role.contains(":role/") {
                    return Err(invalid("targetArn and roleArn must be ARNs."));
                }
                let (account, region) = account_region(ctx);
                let mut body = match &existing {
                    Some(r) => r.body.clone(),
                    None => json!({
                        "destinationName": name,
                        "arn": format!("arn:aws:logs:{region}:{account}:destination:{name}"),
                        "creationTime": self.host.clock.now().unix_timestamp() * 1000,
                        "_tags": b.get("tags").cloned().unwrap_or_else(|| json!({})),
                    }),
                };
                body["targetArn"] = json!(target);
                body["roleArn"] = json!(role);
                self.upsert_record(ctx, DESTINATION, name, body)?;
                let rec = self
                    .engine
                    .get(&ctx.sandbox, DESTINATION, &id)
                    .ok_or_else(|| CloudError::internal("destination not stored"))?;
                Ok(json!({ "destination": public(&rec) }))
            }
            "PutDestinationPolicy" => {
                let rec = existing.ok_or_else(|| invalid("The destination does not exist."))?;
                let policy = str_of(b, "accessPolicy");
                if serde_json::from_str::<Value>(policy).is_err() {
                    return Err(invalid("accessPolicy is not a valid policy."));
                }
                let mut body = rec.body.clone();
                body["accessPolicy"] = json!(policy);
                self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({}))
            }
            "DeleteDestination" => {
                if existing.is_none() {
                    return Err(missing("The specified destination does not exist."));
                }
                self.engine.delete(&ctx.sandbox, DESTINATION, &id);
                Ok(json!({}))
            }
            _ => {
                let prefix = str_of(b, "DestinationNamePrefix");
                let mut recs = self.engine.list(&ctx.sandbox, DESTINATION, &parent(ctx));
                recs.sort_by(|a, b| a.name.cmp(&b.name));
                let all: Vec<Value> = recs
                    .iter()
                    .filter(|r| r.name.starts_with(prefix))
                    .map(public)
                    .collect();
                let at = match str_of(b, "nextToken") {
                    "" => 0,
                    t => t
                        .parse::<usize>()
                        .map_err(|_| invalid("The specified nextToken is invalid."))?,
                };
                let size = b["limit"].as_i64().unwrap_or(50).clamp(1, 50) as usize;
                let mut out =
                    json!({"destinations": all.iter().skip(at).take(size).collect::<Vec<_>>()});
                if at + size < all.len() {
                    out["nextToken"] = json!((at + size).to_string());
                }
                Ok(out)
            }
        }
    }

    pub(crate) fn drop_group_policies(&self, ctx: &RequestContext, group: &str) {
        let id = format!("{}/{group}", parent(ctx));
        self.engine.delete(&ctx.sandbox, PROTECTION, &id);
    }
}
