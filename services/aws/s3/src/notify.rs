//! S3 event notifications: queue, topic and EventBridge destinations of a bucket's
//! notification configuration.

use mcle_engine_pubsub::relay;
use mcle_engine_queue::{NewMessage, QueueEngine};
use mcle_s3::Change;
use mcle_sdk::util::percent_encode;
use mcle_sdk::{Host, RequestContext, Scope};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;

fn list(v: Option<&Value>) -> Vec<&Value> {
    match v {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(Value::Null) | None => Vec::new(),
        Some(v) => vec![v],
    }
}

/// `s3:ObjectCreated:*` covers `ObjectCreated:Put`; `s3:ObjectRemoved:Delete` only itself.
fn event_matches(pattern: &str, event: &str) -> bool {
    let p = pattern.strip_prefix("s3:").unwrap_or(pattern);
    match p.strip_suffix('*') {
        Some(prefix) => event.starts_with(prefix),
        None => p == event,
    }
}

fn key_matches(cfg: &Value, key: &str) -> bool {
    let filter = &cfg["Filter"];
    let rules = filter
        .pointer("/S3Key/FilterRule")
        .or_else(|| filter.pointer("/Key/FilterRules"));
    list(rules).into_iter().all(|r| {
        let value = r["Value"].as_str().unwrap_or_default();
        match r["Name"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "prefix" => key.starts_with(value),
            "suffix" => key.ends_with(value),
            _ => true,
        }
    })
}

fn configs<'a>(root: &'a Value, xml: &str, json: &str) -> Vec<&'a Value> {
    list(root.get(xml).or_else(|| root.get(json)))
}

fn wanted(cfg: &Value, change: &Change) -> bool {
    list(cfg.get("Event").or_else(|| cfg.get("Events")))
        .into_iter()
        .filter_map(Value::as_str)
        .any(|p| event_matches(p, change.event))
        && key_matches(cfg, &change.key)
}

pub(crate) struct Notifier {
    pub host: Host,
    pub queues: QueueEngine,
}

pub(crate) struct Bucket<'a> {
    pub name: &'a str,
    pub account: &'a str,
    pub region: &'a str,
}

impl Notifier {
    fn now(&self) -> String {
        let t = self.host.clock.now();
        let ms = t
            .replace_nanosecond(t.millisecond() as u32 * 1_000_000)
            .unwrap_or(t);
        ms.format(&Rfc3339).unwrap_or_default()
    }

    fn record(&self, ctx: &RequestContext, b: &Bucket, c: &Change, config_id: &str) -> Value {
        let lifecycle = c.event.starts_with("LifecycleExpiration");
        let principal = if lifecycle {
            "s3.amazonaws.com".to_string()
        } else {
            ctx.principal.id.clone()
        };
        let mut object = json!({
            "key": percent_encode(&c.key).replace("%2F", "/"),
            "sequencer": format!("{:016X}", self.host.clock.now().unix_timestamp_nanos()),
        });
        if let Some(s) = c.size {
            object["size"] = json!(s);
        }
        if let Some(e) = &c.etag {
            object["eTag"] = json!(e);
        }
        if let Some(v) = &c.version {
            object["versionId"] = json!(v);
        }
        json!({
            "eventVersion": "2.1",
            "eventSource": "aws:s3",
            "awsRegion": b.region,
            "eventTime": self.now(),
            "eventName": c.event,
            "userIdentity": {"principalId": principal},
            "requestParameters": {"sourceIPAddress": "127.0.0.1"},
            "responseElements": {
                "x-amz-request-id": ctx.request_id,
                "x-amz-id-2": ctx.request_id,
            },
            "s3": {
                "s3SchemaVersion": "1.0",
                "configurationId": config_id,
                "bucket": {
                    "name": b.name,
                    "ownerIdentity": {"principalId": b.account},
                    "arn": format!("arn:aws:s3:::{}", b.name),
                },
                "object": object,
            },
        })
    }

    fn to_queue(&self, ctx: &RequestContext, arn: &str, body: String) {
        let p: Vec<&str> = arn.split(':').collect();
        if p.len() < 6 || p[2] != "sqs" {
            return;
        }
        let key = format!("sqs/{}/{}/{}", p[4], p[3], p[5]);
        let Some(cfg) = self.queues.config(&ctx.sandbox, &key) else {
            return;
        };
        let _ = self.queues.send(
            &ctx.sandbox,
            &key,
            NewMessage {
                body,
                meta: json!({"attributes": {}, "system": null, "sender": "s3.amazonaws.com"}),
                delay: None,
                group: cfg.fifo.then(|| "s3".to_string()),
                dedup: cfg.fifo.then(|| self.host.ids.uuid().to_string()),
                id: None,
            },
        );
    }

    fn to_topic(&self, ctx: &RequestContext, arn: &str, message: String) {
        let p: Vec<&str> = arn.split(':').collect();
        if p.len() < 6 || p[2] != "sns" {
            return;
        }
        let scope = Scope::Aws {
            account: p[4].to_string(),
            region: p[3].to_string(),
        };
        relay::send(
            &self.host,
            ctx,
            &scope,
            "aws:sns:Publish",
            arn,
            json!({"TopicArn": arn, "Message": message, "Subject": "Amazon S3 Notification"}),
        );
    }

    fn to_function(&self, ctx: &RequestContext, arn: &str, event: Value) {
        let p: Vec<&str> = arn.split(':').collect();
        if p.len() < 7 || p[2] != "lambda" {
            return;
        }
        let scope = Scope::Aws {
            account: p[4].to_string(),
            region: p[3].to_string(),
        };
        relay::send(
            &self.host,
            ctx,
            &scope,
            "aws:lambda:Invoke",
            arn,
            json!({"FunctionName": arn, "Payload": event}),
        );
    }

    /// Sends `s3:TestEvent` to every queue and topic, as S3 does when the configuration is set.
    pub fn test_event(&self, ctx: &RequestContext, b: &Bucket, config: &Value) {
        let root = config.get("NotificationConfiguration").unwrap_or(config);
        let body = json!({
            "Service": "Amazon S3",
            "Event": "s3:TestEvent",
            "Time": self.now(),
            "Bucket": b.name,
            "RequestId": ctx.request_id,
            "HostId": ctx.request_id,
        })
        .to_string();
        for q in configs(root, "QueueConfiguration", "QueueConfigurations") {
            if let Some(arn) = q.get("Queue").or(q.get("QueueArn")).and_then(Value::as_str) {
                self.to_queue(ctx, arn, body.clone());
            }
        }
        for t in configs(root, "TopicConfiguration", "TopicConfigurations") {
            if let Some(arn) = t.get("Topic").or(t.get("TopicArn")).and_then(Value::as_str) {
                self.to_topic(ctx, arn, body.clone());
            }
        }
    }

    pub fn notify(&self, ctx: &RequestContext, b: &Bucket, config: &Value, changes: &[Change]) {
        let root = config.get("NotificationConfiguration").unwrap_or(config);
        for c in changes {
            for q in configs(root, "QueueConfiguration", "QueueConfigurations") {
                if wanted(q, c) {
                    let id = q["Id"].as_str().unwrap_or_default();
                    let arn = q.get("Queue").or(q.get("QueueArn"));
                    if let Some(arn) = arn.and_then(Value::as_str) {
                        let msg = json!({"Records": [self.record(ctx, b, c, id)]});
                        self.to_queue(ctx, arn, msg.to_string());
                    }
                }
            }
            for t in configs(root, "TopicConfiguration", "TopicConfigurations") {
                if wanted(t, c) {
                    let id = t["Id"].as_str().unwrap_or_default();
                    let arn = t.get("Topic").or(t.get("TopicArn"));
                    if let Some(arn) = arn.and_then(Value::as_str) {
                        let msg = json!({"Records": [self.record(ctx, b, c, id)]});
                        self.to_topic(ctx, arn, msg.to_string());
                    }
                }
            }
            for f in configs(
                root,
                "CloudFunctionConfiguration",
                "LambdaFunctionConfigurations",
            ) {
                if wanted(f, c) {
                    let id = f["Id"].as_str().unwrap_or_default();
                    let arn = f.get("CloudFunction").or(f.get("LambdaFunctionArn"));
                    if let Some(arn) = arn.and_then(Value::as_str) {
                        let msg = json!({"Records": [self.record(ctx, b, c, id)]});
                        self.to_function(ctx, arn, msg);
                    }
                }
            }
            if root.get("EventBridgeConfiguration").is_some() {
                self.to_eventbridge(ctx, b, c);
            }
        }
    }

    fn to_eventbridge(&self, ctx: &RequestContext, b: &Bucket, c: &Change) {
        let (detail_type, reason) = match c.event.split(':').collect::<Vec<_>>()[..] {
            ["ObjectCreated", how] => ("Object Created", how_created(how)),
            ["ObjectRemoved", _] => ("Object Deleted", "DeleteObject"),
            ["LifecycleExpiration", _] => ("Object Deleted", "Lifecycle Expiration"),
            ["ObjectTagging", "Put"] => ("Object Tags Added", "PutObjectTagging"),
            ["ObjectTagging", _] => ("Object Tags Deleted", "DeleteObjectTagging"),
            _ => return,
        };
        let mut object = json!({
            "key": c.key,
            "sequencer": format!("{:016X}", self.host.clock.now().unix_timestamp_nanos()),
        });
        if let Some(s) = c.size {
            object["size"] = json!(s);
        }
        if let Some(e) = &c.etag {
            object["etag"] = json!(e);
        }
        if let Some(v) = &c.version {
            object["version-id"] = json!(v);
        }
        let mut detail = json!({
            "version": "0",
            "bucket": {"name": b.name},
            "object": object,
            "request-id": ctx.request_id,
            "requester": b.account,
            "source-ip-address": "127.0.0.1",
            "reason": reason,
        });
        if detail_type == "Object Deleted" {
            detail["deletion-type"] = json!(if c.event.ends_with("DeleteMarkerCreated") {
                "Delete Marker Created"
            } else {
                "Permanently Deleted"
            });
        }
        let scope = Scope::Aws {
            account: b.account.to_string(),
            region: b.region.to_string(),
        };
        relay::send(
            &self.host,
            ctx,
            &scope,
            "aws:events:PutEvents",
            "default",
            json!({"Entries": [{
                "Source": "aws.s3",
                "DetailType": detail_type,
                "Detail": detail.to_string(),
                "Resources": [format!("arn:aws:s3:::{}", b.name)],
            }]}),
        );
    }
}

fn how_created(how: &str) -> &'static str {
    match how {
        "Copy" => "CopyObject",
        "CompleteMultipartUpload" => "CompleteMultipartUpload",
        _ => "PutObject",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching() {
        assert!(event_matches("s3:ObjectCreated:*", "ObjectCreated:Copy"));
        assert!(!event_matches("s3:ObjectCreated:Put", "ObjectCreated:Copy"));
        assert!(event_matches("s3:ObjectRemoved:*", "ObjectRemoved:Delete"));
        assert!(!event_matches(
            "s3:ObjectRemoved:*",
            "LifecycleExpiration:Delete"
        ));
        let cfg = json!({"Filter": {"S3Key": {"FilterRule": [
            {"Name": "prefix", "Value": "in/"}, {"Name": "Suffix", "Value": ".json"}]}}});
        assert!(key_matches(&cfg, "in/a.json"));
        assert!(!key_matches(&cfg, "in/a.txt"));
        assert!(key_matches(&json!({}), "x"));
    }
}
