//! Pub/Sub notifications and Object Lifecycle Management for Cloud Storage buckets.

use crate::objects::{Bucket, Objects};
use base64::Engine as _;
use mcle_cloud_gcp::ts;
use mcle_engine_object::Candidate;
use mcle_engine_pubsub::relay;
use mcle_sdk::{RequestContext, Scope};
use serde_json::{json, Map, Value};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
pub const EVENT_TYPES: [&str; 4] = [
    "OBJECT_FINALIZE",
    "OBJECT_METADATA_UPDATE",
    "OBJECT_DELETE",
    "OBJECT_ARCHIVE",
];

/// `//pubsub.googleapis.com/projects/p/topics/t` (or the short form) to `projects/p/topics/t`.
pub fn topic_name(t: &str) -> &str {
    t.trim_start_matches("//pubsub.googleapis.com/")
}

fn date(v: &Value) -> Option<OffsetDateTime> {
    let s = v.as_str()?;
    if let Ok(t) = OffsetDateTime::parse(s, &Rfc3339) {
        return Some(t);
    }
    let fmt = time::macros::format_description!("[year]-[month]-[day]");
    Date::parse(s, &fmt).ok().map(|d| d.midnight().assume_utc())
}

fn any_str(v: &Value, f: impl Fn(&str) -> bool) -> bool {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(f)
}

/// Whether a `Delete` rule's conditions all hold for `c`. A rule with no condition never
/// matches, since Cloud Storage requires at least one.
fn rule_matches(rule: &Value, c: &Candidate) -> bool {
    if rule["action"]["type"] != "Delete" {
        return false;
    }
    let Some(cond) = rule["condition"].as_object().filter(|m| !m.is_empty()) else {
        return false;
    };
    let int = |k: &str| {
        cond.get(k)
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
    };
    let v = c.version;
    let mut ok = true;
    if let Some(n) = int("age") {
        ok &= c.age_days() >= n;
    }
    if let Some(d) = cond.get("createdBefore").and_then(date) {
        ok &= v.modified < d;
    }
    if let Some(live) = cond.get("isLive").and_then(Value::as_bool) {
        ok &= c.current == live;
    }
    if let Some(n) = int("numNewerVersions") {
        ok &= c.newer_objects as i64 >= n;
    }
    if let Some(n) = int("daysSinceNoncurrentTime") {
        ok &= c.noncurrent_days().is_some_and(|d| d >= n);
    }
    if let Some(d) = cond.get("noncurrentTimeBefore").and_then(date) {
        ok &= c.noncurrent_since.is_some_and(|t| t < d);
    }
    if let Some(n) = int("daysSinceCustomTime") {
        ok &= v.meta["customTime"]
            .as_str()
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
            .is_some_and(|t| (c.now - t).whole_days() >= n);
    }
    if let Some(p) = cond.get("matchesPrefix") {
        ok &= any_str(p, |p| c.key.starts_with(p));
    }
    if let Some(s) = cond.get("matchesSuffix") {
        ok &= any_str(s, |s| c.key.ends_with(s));
    }
    if let Some(sc) = cond.get("matchesStorageClass") {
        let class = v.meta["storageClass"].as_str().unwrap_or("STANDARD");
        ok &= any_str(sc, |s| s == class);
    }
    ok
}

/// Whether bucket lifecycle `rules` delete `c`. Delete markers are bookkeeping here: one left
/// alone is always removed.
pub fn expires(rules: &[Value], c: &Candidate) -> bool {
    if c.version.delete_marker {
        return c.lone_marker;
    }
    rules.iter().any(|r| rule_matches(r, c))
}

impl Objects {
    /// Publishes `event` about version `v` of `name` to the bucket's matching notification
    /// configurations. `extra` attributes (overwrite generations) are added to each message.
    pub(crate) fn notify(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        event: &str,
        name: &str,
        resource: &Value,
        extra: &[(&str, String)],
    ) {
        self.eventarc(ctx, b, event, name, resource);
        for n in &b.notifications {
            let types = n["event_types"].as_array();
            if types.is_some_and(|t| !t.is_empty() && !t.iter().any(|t| t == event)) {
                continue;
            }
            if !name.starts_with(n["object_name_prefix"].as_str().unwrap_or_default()) {
                continue;
            }
            let id = n["id"].as_str().unwrap_or_default();
            let format = n["payload_format"].as_str().unwrap_or("JSON_API_V1");
            let mut attrs: Map<String, Value> = n["custom_attributes"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            for (k, v) in [
                (
                    "notificationConfig",
                    format!("projects/_/buckets/{}/notificationConfigs/{id}", b.name),
                ),
                ("eventType", event.to_string()),
                ("payloadFormat", format.to_string()),
                ("bucketId", b.name.clone()),
                ("objectId", name.to_string()),
                (
                    "objectGeneration",
                    resource["generation"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                ),
                ("eventTime", ts(self.clock_now())),
            ] {
                attrs.insert(k.into(), json!(v));
            }
            for (k, v) in extra {
                attrs.insert((*k).into(), json!(v));
            }
            let data = if format == "JSON_API_V1" {
                B64.encode(resource.to_string())
            } else {
                String::new()
            };
            let topic = topic_name(n["topic"].as_str().unwrap_or_default()).to_string();
            let project = topic.split('/').nth(1).unwrap_or_default().to_string();
            let scope = Scope::Gcp {
                project,
                location: "global".into(),
            };
            relay::send(
                self.host(),
                ctx,
                &scope,
                "gcp:pubsub:Publish",
                &topic,
                json!({"topic": topic, "message": {"data": data, "attributes": attrs}}),
            );
        }
    }

    /// The same change as a CloudEvent, for Eventarc triggers on the bucket.
    fn eventarc(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        event: &str,
        name: &str,
        resource: &Value,
    ) {
        let kind = match event {
            "OBJECT_FINALIZE" => "finalized",
            "OBJECT_DELETE" => "deleted",
            "OBJECT_ARCHIVE" => "archived",
            "OBJECT_METADATA_UPDATE" => "metadataUpdated",
            _ => return,
        };
        let event = json!({
            "id": self.host().ids.uuid().to_string(),
            "source": format!("//storage.googleapis.com/projects/_/buckets/{}", b.name),
            "type": format!("google.cloud.storage.object.v1.{kind}"),
            "subject": format!("objects/{name}"),
            "time": ts(self.clock_now()),
            "data": resource,
        });
        relay::send(
            self.host(),
            ctx,
            &ctx.scope,
            mcle_cloud_gcp::EVENTARC_KIND,
            &b.name,
            json!({ "event": event }),
        );
    }
}
