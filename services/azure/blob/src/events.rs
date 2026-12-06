//! Blob storage events for Event Grid system topics, and lifecycle management policies.

use crate::objects::{parse_http_date, Container, Objects};
use mcle_engine_crud::CrudEngine;
use mcle_engine_object::{Candidate, Version};
use mcle_engine_pubsub::relay;
use mcle_sdk::{RequestContext, SandboxId};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

/// The storage account's ARM ID as Azure spells it, from its `account` record.
pub fn account_id(crud: &CrudEngine, sb: &SandboxId, account: &str) -> Option<String> {
    let suffix = format!("/storageaccounts/{}", account.to_ascii_lowercase());
    let r = crud
        .list(sb, "account", "/")
        .into_iter()
        .find(|r| r.id.to_ascii_lowercase().ends_with(&suffix))?;
    let (prefix, _) = r.id.rsplit_once("/providers/")?;
    let segs: Vec<&str> = prefix.split('/').collect();
    let rg = segs
        .iter()
        .position(|x| x.eq_ignore_ascii_case("resourceGroups"))
        .and_then(|i| segs.get(i + 1))?;
    Some(format!(
        "/subscriptions/{}/resourceGroups/{rg}/providers/Microsoft.Storage/storageAccounts/{}",
        segs.get(2)?,
        r.name
    ))
}

/// The enabled rules of the account's lifecycle management policy.
pub fn policy_rules(crud: &CrudEngine, sb: &SandboxId, account: &str) -> Vec<Value> {
    let suffix = format!(
        "/storageaccounts/{}/managementpolicies/default",
        account.to_ascii_lowercase()
    );
    crud.list(sb, "management_policy", "/")
        .into_iter()
        .find(|r| r.id.to_ascii_lowercase().ends_with(&suffix))
        .and_then(|r| r.body.pointer("/properties/policy/rules").cloned())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|r| {
            r["enabled"] != false && r["type"].as_str().unwrap_or("Lifecycle") == "Lifecycle"
        })
        .collect()
}

fn older_than(now: OffsetDateTime, t: OffsetDateTime, days: &Value) -> bool {
    days.as_f64()
        .is_some_and(|d| now - t > Duration::seconds_f64(d * 86400.0))
}

fn rule_expires(rule: &Value, container: &str, c: &Candidate) -> bool {
    let def = &rule["definition"];
    let f = &def["filters"];
    if f["blobIndexMatch"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        return false;
    }
    if f["blobTypes"]
        .as_array()
        .is_some_and(|t| !t.iter().any(|t| t == "blockBlob"))
    {
        return false;
    }
    let path = format!("{container}/{}", c.key);
    if f["prefixMatch"].as_array().is_some_and(|p| {
        !p.is_empty()
            && !p
                .iter()
                .filter_map(Value::as_str)
                .any(|p| path.starts_with(p))
    }) {
        return false;
    }
    let a = &def["actions"];
    let v = c.version;
    if c.current {
        let d = &a["baseBlob"]["delete"];
        let created = v.meta["created"]
            .as_str()
            .and_then(parse_http_date)
            .unwrap_or(v.modified);
        older_than(c.now, v.modified, &d["daysAfterModificationGreaterThan"])
            || older_than(c.now, v.modified, &d["daysAfterLastAccessTimeGreaterThan"])
            || older_than(c.now, created, &d["daysAfterCreationGreaterThan"])
    } else {
        older_than(
            c.now,
            v.modified,
            &a["version"]["delete"]["daysAfterCreationGreaterThan"],
        )
    }
}

/// Whether the management policy deletes `c` in `container`. A delete marker left alone is
/// bookkeeping and always goes.
pub fn expires(rules: &[Value], container: &str, c: &Candidate) -> bool {
    if c.version.delete_marker {
        return c.lone_marker;
    }
    rules.iter().any(|r| rule_expires(r, container, c))
}

impl Objects {
    /// Applies the account's management policy to the container.
    pub fn sweep(&self, crud: &CrudEngine, ctx: &RequestContext, c: &Container) {
        let rules = policy_rules(crud, &ctx.sandbox, &c.account);
        if rules.is_empty() {
            return;
        }
        let before = std::cell::RefCell::new(Vec::new());
        let Ok(gone) = self.engine.expire(&ctx.sandbox, &c.key, c.versioning, |x| {
            let hit = expires(&rules, &c.name, x);
            if hit && x.current && !x.version.delete_marker {
                before.borrow_mut().push(x.version.clone());
            }
            hit
        }) else {
            return;
        };
        let before = before.into_inner();
        for (g, v) in gone.iter().filter(|g| g.current).zip(&before) {
            self.raise(crud, ctx, c, &g.key, false, "DeleteBlob", v);
        }
    }

    /// Raises `Microsoft.Storage.BlobCreated` or `BlobDeleted` on the account's system topics.
    #[allow(clippy::too_many_arguments)]
    pub fn raise(
        &self,
        crud: &CrudEngine,
        ctx: &RequestContext,
        c: &Container,
        name: &str,
        created: bool,
        api: &str,
        v: &Version,
    ) {
        let Some(account_id) = account_id(crud, &ctx.sandbox, &c.account) else {
            return;
        };
        let now = self.host.clock.now();
        let mut data = json!({
            "api": api,
            "requestId": ctx.request_id,
            "contentType": v.meta["content"]["content-type"].as_str().unwrap_or("application/octet-stream"),
            "blobType": "BlockBlob",
            "url": format!("https://{}.blob.core.windows.net/{}/{name}", c.account, c.name),
            "sequencer": format!("{:032X}", now.unix_timestamp_nanos()),
            "storageDiagnostics": {"batchId": self.host.ids.uuid().to_string()},
        });
        if created {
            data["eTag"] = json!(v.etag.trim_matches('"'));
            data["contentLength"] = json!(v.data.len());
        }
        let event = json!({
            "topic": account_id,
            "subject": format!("/blobServices/default/containers/{}/blobs/{name}", c.name),
            "eventType": if created { "Microsoft.Storage.BlobCreated" } else { "Microsoft.Storage.BlobDeleted" },
            "id": self.host.ids.uuid().to_string(),
            "data": data,
            "dataVersion": "",
            "metadataVersion": "1",
            "eventTime": now.format(&Rfc3339).unwrap_or_default(),
        });
        relay::send(
            &self.host,
            ctx,
            &ctx.scope,
            "azure:eventgrid:SystemEvent",
            &account_id,
            json!({
                "source": account_id,
                "topicType": "Microsoft.Storage.StorageAccounts",
                "event": event,
            }),
        );
    }
}
