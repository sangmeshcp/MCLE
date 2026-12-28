//! Object events for the Events service, and object lifecycle policies.

use crate::objects::{Bucket, Objects};
use mcle_engine_object::{Candidate, Version};
use mcle_engine_pubsub::relay;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

const POLICY: &str = "oci.lifecycle";
pub const CREATE: &str = "com.oraclecloud.objectstorage.createobject";
pub const UPDATE: &str = "com.oraclecloud.objectstorage.updateobject";
pub const DELETE: &str = "com.oraclecloud.objectstorage.deleteobject";

/// `*` matches any run of characters, `?` one character.
fn glob(p: &[u8], s: &[u8]) -> bool {
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if let Some(at) = star {
            pi = at + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

fn strs(v: &Value) -> Vec<&str> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn name_matches(filter: &Value, name: &str) -> bool {
    let prefixes = strs(&filter["inclusionPrefixes"]);
    let include = strs(&filter["inclusionPatterns"]);
    let exclude = strs(&filter["exclusionPatterns"]);
    (prefixes.is_empty() || prefixes.iter().any(|p| name.starts_with(p)))
        && (include.is_empty() || include.iter().any(|p| glob(p.as_bytes(), name.as_bytes())))
        && !exclude.iter().any(|p| glob(p.as_bytes(), name.as_bytes()))
}

fn days(rule: &Value) -> Option<i64> {
    let n = rule["timeAmount"].as_i64()?;
    Some(match rule["timeUnit"].as_str() {
        Some("YEARS") => n * 365,
        _ => n,
    })
}

fn enabled_rules<'a>(policy: &'a Value, target: &str, action: &str) -> Vec<&'a Value> {
    policy["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["isEnabled"] != false)
        .filter(|r| r["target"].as_str().unwrap_or("objects") == target)
        .filter(|r| r["action"] == action)
        .collect()
}

/// Whether a `DELETE` rule of `policy` removes `c`.
pub fn expires(policy: &Value, c: &Candidate) -> bool {
    if c.version.delete_marker {
        return c.lone_marker;
    }
    let (target, age) = if c.current {
        ("objects", Some(c.age_days()))
    } else {
        ("previous-object-versions", c.noncurrent_days())
    };
    enabled_rules(policy, target, "DELETE")
        .into_iter()
        .any(|r| {
            name_matches(&r["objectNameFilter"], c.key)
                && age.zip(days(r)).is_some_and(|(a, d)| a >= d)
        })
}

fn no_policy() -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        "There is no lifecycle policy for the bucket",
    )
    .with_code("LifecyclePolicyNotFound")
    .with_status(404)
}

impl Objects {
    fn policy_id(b: &Bucket) -> String {
        format!("{}/{}", b.namespace, b.name)
    }

    pub fn policy(&self, ctx: &RequestContext, b: &Bucket) -> Option<Value> {
        self.legacy
            .get(&ctx.sandbox, POLICY, &Self::policy_id(b))
            .map(|r| r.body)
    }

    /// `PutObjectLifecyclePolicy`, `GetObjectLifecyclePolicy` and
    /// `DeleteObjectLifecyclePolicy`.
    pub fn serve_policy(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let id = Self::policy_id(b);
        match op {
            "PutObjectLifecyclePolicy" => {
                let mut items = input.body["items"].as_array().cloned().unwrap_or_default();
                for r in &mut items {
                    if r["name"].as_str().is_none_or(str::is_empty)
                        || r["action"].as_str().is_none()
                        || r["timeAmount"].as_i64().is_none()
                        || !matches!(r["timeUnit"].as_str(), Some("DAYS" | "YEARS"))
                    {
                        return Err(CloudError::new(
                            ErrorKind::InvalidArgument,
                            "Each rule needs a name, an action, a timeAmount and a timeUnit of DAYS or YEARS",
                        )
                        .with_code("InvalidParameter")
                        .with_status(400));
                    }
                    if r["target"].is_null() {
                        r["target"] = json!("objects");
                    }
                }
                let body = json!({
                    "timeCreated": mcle_cloud_oci::ts(self.host.clock.now()),
                    "items": items,
                });
                self.legacy.delete(sb, POLICY, &id);
                let t = mcle_sdk::crud::CrudTarget {
                    id: id.clone(),
                    name: b.name.clone(),
                    parent: b.namespace.clone(),
                };
                self.legacy
                    .create(sb, POLICY, &t, body.clone())
                    .map_err(|e| CloudError::internal(e.to_string()))?;
                Ok(body)
            }
            "GetObjectLifecyclePolicy" => self.policy(ctx, b).ok_or_else(no_policy),
            _ => {
                self.legacy.delete(sb, POLICY, &id);
                Ok(Value::Null)
            }
        }
    }

    /// Applies the bucket's lifecycle policy: expired objects and previous versions are deleted
    /// and stale multipart uploads aborted. Archive and tiering rules change nothing here.
    pub fn sweep(&self, ctx: &RequestContext, b: &Bucket) {
        if self.replication_source(&ctx.sandbox, b).is_some() {
            return;
        }
        let Some(policy) = self.policy(ctx, b) else {
            return;
        };
        let current = std::cell::RefCell::new(Vec::new());
        if let Ok(gone) = self
            .engine
            .expire(&ctx.sandbox, &b.key(), b.versioning, |c| {
                let hit = expires(&policy, c)
                    && !(c.current && self.retains(&ctx.sandbox, b, c.version.modified));
                if hit && c.current && !c.version.delete_marker {
                    current.borrow_mut().push(c.version.clone());
                }
                hit
            })
        {
            let current = current.into_inner();
            for (g, v) in gone.iter().filter(|g| g.current).zip(&current) {
                self.emit(ctx, b, DELETE, &g.key, v);
            }
        }
        let aborts = enabled_rules(&policy, "multipart-uploads", "ABORT");
        if !aborts.is_empty() {
            self.engine
                .expire_uploads(&ctx.sandbox, &b.key(), |u, now| {
                    aborts.iter().any(|r| {
                        name_matches(&r["objectNameFilter"], &u.key)
                            && days(r).is_some_and(|d| (now - u.initiated).whole_days() >= d)
                    })
                });
        }
    }

    /// Emits an object event to the Events service when the bucket has object events on.
    pub fn emit(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        event_type: &str,
        name: &str,
        v: &Version,
    ) {
        if !b.events {
            return;
        }
        let mut details = json!({
            "bucketName": b.name,
            "versionId": null,
            "archivalState": "Available",
            "namespace": b.namespace,
            "bucketId": b.id,
            "eTag": v.etag,
        });
        if b.versioning != mcle_engine_object::Versioning::Unversioned {
            details["versionId"] = json!(v.id);
        }
        let event = json!({
            "eventType": event_type,
            "cloudEventsVersion": "0.1",
            "eventTypeVersion": "2.0",
            "source": "ObjectStorage",
            "eventTime": mcle_cloud_oci::ts(self.host.clock.now()),
            "contentType": "application/json",
            "data": {
                "compartmentId": b.compartment,
                "resourceName": name,
                "resourceId": format!("/n/{}/b/{}/o/{name}", b.namespace, b.name),
                "availabilityDomain": "all",
                "additionalDetails": details,
            },
            "eventID": self.host.ids.uuid().to_string(),
            "extensions": {"compartmentId": b.compartment},
        });
        relay::send(
            &self.host,
            ctx,
            &ctx.scope,
            "oci:events:Emit",
            &b.compartment,
            json!({"compartmentId": b.compartment, "event": event}),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_filters() {
        assert!(glob(b"*.log", b"a/b.log") && glob(b"a?c", b"abc") && !glob(b"a?c", b"ac"));
        let f = json!({"inclusionPrefixes": ["logs/"], "exclusionPatterns": ["*.keep"]});
        assert!(name_matches(&f, "logs/a.txt"));
        assert!(!name_matches(&f, "logs/a.keep"));
        assert!(!name_matches(&f, "data/a.txt"));
        assert!(name_matches(&Value::Null, "x"));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn many_stars_do_not_recurse() {
        assert!(!super::glob(&b"*a".repeat(30_000), &[b'a'; 100]));
        assert!(super::glob(b"a*?c*", b"axbcd"));
    }
}
