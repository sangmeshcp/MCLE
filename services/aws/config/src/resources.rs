//! Configuration items of custom resources, which only PutResourceConfig creates.

use crate::{error, invalid, location, page, text, Config, Record};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

/// Configuration items kept of one resource; the oldest go first.
const HISTORY: usize = 100;

fn custom(kind: &str) -> Result<(), CloudError> {
    let parts = kind.split("::").count();
    match kind.starts_with("AWS::") || parts < 2 || kind.len() > 196 || kind.contains(['\n', '/']) {
        false => Ok(()),
        true => Err(invalid(format!(
            "MCLE has configuration items only for custom resource types put with \
             PutResourceConfig, not {kind:?}"
        ))),
    }
}

fn items(r: &Record) -> Vec<Value> {
    r.view.as_array().cloned().unwrap_or_default()
}

fn deleted(item: &Value) -> bool {
    item["configurationItemStatus"] == "ResourceDeleted"
}

impl Config {
    fn push_item(
        &self,
        ctx: &RequestContext,
        kind: &str,
        id: &str,
        mut item: Value,
    ) -> Result<(), CloudError> {
        let name = format!("{kind}\n{id}");
        let mut history = self
            .get(ctx, "resource", &name)
            .map(|r| items(&r))
            .unwrap_or_default();
        let created = history
            .last()
            .filter(|l| !deleted(l))
            .map(|l| l["resourceCreationTime"].clone());
        if let Some(c) = created {
            item["resourceCreationTime"] = c;
        }
        let now = self.now();
        item["configurationStateId"] = json!(format!("{}", (now * 1000.0) as u64));
        history.push(item);
        let drop = history.len().saturating_sub(HISTORY);
        history.drain(..drop);
        let record = Record {
            view: Value::Array(history),
            ..Record::default()
        };
        self.put(ctx, "resource", &name, &record)
    }

    pub(crate) fn put_resource(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let kind = text(&b["ResourceType"]);
        custom(kind)?;
        let id = text(&b["ResourceId"]);
        if id.is_empty() || id.len() > 768 || id.contains('\n') {
            return Err(invalid("ResourceId is 1 to 768 characters"));
        }
        if text(&b["SchemaVersionId"]).is_empty() {
            return Err(invalid("SchemaVersionId is required"));
        }
        let configuration = text(&b["Configuration"]);
        if serde_json::from_str::<Value>(configuration).is_err() {
            return Err(invalid("Configuration must be JSON"));
        }
        let _guard = self.lock();
        let running = self
            .all(ctx, "recorder")
            .iter()
            .any(|(_, r)| r.extra["recording"] == true);
        if !running {
            return Err(error(
                "NoRunningConfigurationRecorderException",
                "There is no configuration recorder running.",
            ));
        }
        let (account, region) = location(ctx);
        let now = self.now();
        let mut item = json!({
            "version": "1.3", "accountId": account, "awsRegion": region,
            "configurationItemCaptureTime": now, "resourceCreationTime": now,
            "configurationItemStatus": "OK", "resourceType": kind, "resourceId": id,
            "configuration": configuration,
            "tags": match &b["Tags"] { Value::Null => json!({}), t => t.clone() },
        });
        if let Some(n) = b["ResourceName"].as_str() {
            item["resourceName"] = json!(n);
        }
        self.push_item(ctx, kind, id, item)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_resource(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let kind = text(&b["ResourceType"]);
        custom(kind)?;
        let id = text(&b["ResourceId"]);
        let _guard = self.lock();
        let last = self
            .get(ctx, "resource", &format!("{kind}\n{id}"))
            .and_then(|r| items(&r).pop())
            .filter(|l| !deleted(l));
        if let Some(mut item) = last {
            item["configurationItemStatus"] = json!("ResourceDeleted");
            item["configurationItemCaptureTime"] = json!(self.now());
            item["configuration"] = Value::Null;
            self.push_item(ctx, kind, id, item)?;
        }
        Ok(json!({}))
    }

    pub(crate) fn resource_history(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let kind = text(&b["resourceType"]);
        custom(kind)?;
        let id = text(&b["resourceId"]);
        let history = self
            .get(ctx, "resource", &format!("{kind}\n{id}"))
            .map(|r| items(&r))
            .ok_or_else(|| {
                error(
                    "ResourceNotDiscoveredException",
                    format!("Resource {id} of resourceType:{kind} was not found"),
                )
            })?;
        let (later, earlier) = (b["laterTime"].as_f64(), b["earlierTime"].as_f64());
        if matches!((later, earlier), (Some(l), Some(e)) if e > l) {
            return Err(error(
                "InvalidTimeRangeException",
                "earlierTime is after laterTime",
            ));
        }
        let mut found: Vec<Value> = history
            .into_iter()
            .filter(|i| {
                let at = i["configurationItemCaptureTime"].as_f64().unwrap_or(0.0);
                later.is_none_or(|l| at <= l) && earlier.is_none_or(|e| at >= e)
            })
            .collect();
        // Newest first unless asked otherwise.
        if b["chronologicalOrder"] != "Forward" {
            found.reverse();
        }
        let numbered = found
            .into_iter()
            .enumerate()
            .map(|(n, i)| (format!("{n:04}"), i))
            .collect();
        let (list, next) = page(numbered, &b["limit"], &b["nextToken"], 100)?;
        let mut out = json!({ "configurationItems": list });
        if let Some(n) = next {
            out["nextToken"] = json!(n);
        }
        Ok(out)
    }

    pub(crate) fn list_discovered(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let kind = text(&b["resourceType"]);
        custom(kind)?;
        let ids = b["resourceIds"].as_array();
        let with_deleted = b["includeDeletedResources"] == true;
        let found = self
            .all(ctx, "resource")
            .into_iter()
            .filter_map(|(key, r)| {
                let item = items(&r).pop()?;
                let wanted = item["resourceType"] == kind
                    && (with_deleted || !deleted(&item))
                    && ids.is_none_or(|l| l.is_empty() || l.contains(&item["resourceId"]))
                    && (b["resourceName"].is_null() || item["resourceName"] == b["resourceName"]);
                if !wanted {
                    return None;
                }
                let mut out = json!({"resourceType": kind, "resourceId": item["resourceId"]});
                if !item["resourceName"].is_null() {
                    out["resourceName"] = item["resourceName"].clone();
                }
                if deleted(&item) {
                    out["resourceDeletionTime"] = item["configurationItemCaptureTime"].clone();
                }
                Some((key, out))
            })
            .collect();
        let (list, next) = page(found, &b["limit"], &b["nextToken"], 100)?;
        let mut out = json!({ "resourceIdentifiers": list });
        if let Some(n) = next {
            out["nextToken"] = json!(n);
        }
        Ok(out)
    }

    pub(crate) fn batch_get(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let keys = b["resourceKeys"]
            .as_array()
            .filter(|k| (1..=100).contains(&k.len()))
            .ok_or_else(|| invalid("resourceKeys takes 1 to 100 keys"))?;
        let mut found = Vec::new();
        let mut unprocessed = Vec::new();
        for key in keys {
            let (kind, id) = (text(&key["resourceType"]), text(&key["resourceId"]));
            custom(kind)?;
            let item = self
                .get(ctx, "resource", &format!("{kind}\n{id}"))
                .and_then(|r| items(&r).pop())
                .filter(|i| !deleted(i));
            match item {
                Some(i) => found.push(i),
                None => unprocessed.push(key.clone()),
            }
        }
        Ok(json!({"baseConfigurationItems": found, "unprocessedResourceKeys": unprocessed}))
    }
}
