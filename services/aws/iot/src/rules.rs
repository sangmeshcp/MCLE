//! Topic rules: their records, and delivering what the data plane publishes.

use crate::common::{all, compact, exists, invalid, load, page, save, Req, R};
use crate::sql::{self, Message};
use crate::Iot;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use mcle_cloud_aws::targets::{self, Call};
use mcle_sdk::event::CloudEvent;
use mcle_sdk::host::EventSubscriber;
use mcle_sdk::{CloudError, CloudId, Principal, SandboxId};
use serde_json::{json, Map, Value};
use std::sync::Weak;

/// The event the data plane publishes for each message.
pub const PUBLISHED: &str = "aws.iot.message";

/// Rules republishing to rules stop here.
const MAX_REPUBLISH: u64 = 8;

/// The actions delivered, and the members each needs.
const ACTIONS: [(&str, &[&str], &[&str]); 7] = [
    ("sqs", &["roleArn", "queueUrl"], &["useBase64"]),
    ("sns", &["roleArn", "targetArn"], &["messageFormat"]),
    ("lambda", &["functionArn"], &[]),
    ("kinesis", &["roleArn", "streamName"], &["partitionKey"]),
    ("s3", &["roleArn", "bucketName", "key"], &["cannedAcl"]),
    (
        "firehose",
        &["roleArn", "deliveryStreamName"],
        &["separator", "batchMode"],
    ),
    ("republish", &["roleArn", "topic"], &["qos"]),
];

fn parse_error(message: String) -> CloudError {
    CloudError::invalid(format!("MCLE cannot evaluate this SQL: {message}"))
        .with_code("SqlParseException")
}

/// The `${…}` parts of `template`, as their text ranges.
fn substitutions(template: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(start) = template[from..].find("${").map(|i| from + i) {
        let Some(end) = template[start..].find('}').map(|i| start + i) else {
            break;
        };
        out.push((start, end));
        from = end;
    }
    out
}

fn check_action(action: &Value) -> R<()> {
    let object = action
        .as_object()
        .filter(|o| o.len() == 1)
        .ok_or_else(|| invalid("an action names exactly one target"))?;
    for (kind, members) in object {
        let (_, required, optional) = ACTIONS
            .iter()
            .find(|(k, ..)| k == kind)
            .ok_or_else(|| invalid(format!("MCLE does not deliver {kind} actions")))?;
        for m in *required {
            if members[*m].as_str().is_none_or(str::is_empty) {
                return Err(invalid(format!("{kind}.{m} is required")));
            }
        }
        for (m, value) in members.as_object().into_iter().flatten() {
            if !required.contains(&m.as_str()) && !optional.contains(&m.as_str()) {
                return Err(invalid(format!("MCLE does not support {kind}.{m}")));
            }
            if m == "batchMode" && value == true {
                return Err(invalid("MCLE does not support firehose.batchMode"));
            }
            if let Some(s) = value.as_str() {
                for (a, b) in substitutions(s) {
                    sql::expression(&s[a + 2..b]).map_err(parse_error)?;
                }
            }
        }
        if kind == "republish"
            && members["topic"]
                .as_str()
                .is_some_and(|t| t.starts_with('$'))
        {
            return Err(invalid("MCLE does not republish to reserved ($) topics"));
        }
    }
    Ok(())
}

/// The roles a rule's actions run as.
pub fn roles(payload: &Value) -> Vec<String> {
    let mut out: Vec<String> = payload["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .chain([&payload["errorAction"]])
        .filter_map(Value::as_object)
        .flat_map(Map::values)
        .filter_map(|params| params["roleArn"].as_str().map(str::to_string))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The rule as stored, and the topic filter of its SQL.
fn rule_of(payload: &Value) -> R<Value> {
    let text = payload["sql"]
        .as_str()
        .ok_or_else(|| invalid("sql is required"))?;
    let query = sql::parse(text).map_err(parse_error)?;
    let actions = payload["actions"]
        .as_array()
        .ok_or_else(|| invalid("actions is required"))?;
    if actions.len() > 10 {
        return Err(invalid("a rule has at most 10 actions"));
    }
    for a in actions {
        check_action(a)?;
    }
    if !payload["errorAction"].is_null() {
        check_action(&payload["errorAction"])?;
    }
    let version = payload["awsIotSqlVersion"].as_str().unwrap_or("2015-10-08");
    if !matches!(version, "2015-10-08" | "2016-03-23" | "beta") {
        return Err(parse_error(format!("unknown SQL version {version}")));
    }
    Ok(compact(json!({
        "sql": text,
        "description": payload["description"],
        "actions": actions,
        "errorAction": payload["errorAction"],
        "awsIotSqlVersion": version,
        "ruleDisabled": payload["ruleDisabled"] == true,
        "topicPattern": query.topic_filter,
    })))
}

impl Iot {
    pub(crate) fn rules_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "CreateTopicRule" => self.put_rule(req, true),
            "ReplaceTopicRule" => self.put_rule(req, false),
            "GetTopicRule" => self.get_rule(req),
            "ListTopicRules" => self.list_rules(req),
            "DeleteTopicRule" => req.required("ruleName").map(|name| {
                self.rules.delete(&req.ctx.sandbox, &req.key(&name));
                self.drop_tags(req, &req.arn(&format!("rule/{name}")));
                json!({})
            }),
            "EnableTopicRule" => self.disable_rule(req, false),
            "DisableTopicRule" => self.disable_rule(req, true),
            _ => return None,
        })
    }

    fn put_rule(&self, req: &Req, create: bool) -> R<Value> {
        let name = req.required("ruleName")?;
        if name.len() > 128 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(invalid(format!("Invalid ruleName: {name:?}")));
        }
        let mut rule = rule_of(req.body())?;
        let old = self.rules.get(&req.ctx.sandbox, &req.key(&name));
        match (&old, create) {
            (Some(_), true) => return Err(exists(format!("Rule {name} already exists"))),
            (None, false) => load(&self.rules, req, &name, "Rule").map(|_| ())?,
            _ => {}
        }
        rule["createdAt"] = old.map_or_else(|| json!(self.now()), |o| o["createdAt"].clone());
        if create {
            if let Some(header) = req.input.header("x-amz-tagging") {
                let tags: Vec<Value> = header
                    .split('&')
                    .filter_map(|p| p.split_once('='))
                    .map(|(k, v)| json!({ "Key": k, "Value": v }))
                    .collect();
                self.set_tags(req, &req.arn(&format!("rule/{name}")), &json!(tags))?;
            }
        }
        save(&self.rules, req, &name, &rule)?;
        Ok(json!({}))
    }

    fn get_rule(&self, req: &Req) -> R<Value> {
        let name = req.required("ruleName")?;
        let mut rule = load(&self.rules, req, &name, "Rule")?;
        if let Some(o) = rule.as_object_mut() {
            o.remove("topicPattern");
        }
        rule["ruleName"] = json!(name);
        Ok(json!({ "ruleArn": req.arn(&format!("rule/{name}")), "rule": rule }))
    }

    fn list_rules(&self, req: &Req) -> R<Value> {
        let topic = req.arg("topic");
        let disabled = req.arg("ruleDisabled").map(|v| v == "true");
        let items = all(&self.rules, req)
            .into_iter()
            .filter(|(_, r)| {
                topic
                    .as_deref()
                    .is_none_or(|t| r["topicPattern"].as_str() == Some(t))
            })
            .filter(|(_, r)| disabled.is_none_or(|d| r["ruleDisabled"] == d))
            .map(|(name, r)| {
                compact(json!({
                    "ruleArn": req.arn(&format!("rule/{name}")),
                    "ruleName": name,
                    "topicPattern": r["topicPattern"],
                    "createdAt": r["createdAt"],
                    "ruleDisabled": r["ruleDisabled"],
                }))
            })
            .collect();
        page(req, "rules", items, false)
    }

    fn disable_rule(&self, req: &Req, disabled: bool) -> R<Value> {
        let name = req.required("ruleName")?;
        let mut rule = load(&self.rules, req, &name, "Rule")?;
        rule["ruleDisabled"] = json!(disabled);
        save(&self.rules, req, &name, &rule)?;
        Ok(json!({}))
    }
}

/// A message on its way through the rules.
#[derive(Clone)]
struct Published {
    sandbox: SandboxId,
    account: String,
    region: String,
    topic: String,
    payload: Vec<u8>,
    client_id: String,
    depth: u64,
}

pub struct Subscriber(pub Weak<Iot>);

#[async_trait::async_trait]
impl EventSubscriber for Subscriber {
    async fn deliver(&self, event: &CloudEvent) -> Result<(), String> {
        let Some(iot) = self.0.upgrade() else {
            return Ok(());
        };
        let d = &event.data;
        let string = |k: &str| d[k].as_str().unwrap_or_default().to_string();
        let first = Published {
            sandbox: event.sandbox.clone(),
            account: string("account"),
            region: string("region"),
            topic: string("topic"),
            payload: B64.decode(string("payload")).unwrap_or_default(),
            client_id: string("clientId"),
            depth: 0,
        };
        let mut queue = vec![first];
        while let Some(message) = queue.pop() {
            iot.run_rules(&message, &mut queue).await;
        }
        // Failed actions go to the rule's error action; the event is not sent again.
        Ok(())
    }
}

impl Iot {
    async fn run_rules(&self, m: &Published, republished: &mut Vec<Published>) {
        let prefix = format!("{}/{}/", m.account, m.region);
        for (key, rule) in self.rules.list(&m.sandbox, &prefix) {
            let name = &key[prefix.len()..];
            if rule["ruleDisabled"] == true {
                continue;
            }
            let Some(query) = rule["sql"].as_str().and_then(|s| sql::parse(s).ok()) else {
                continue;
            };
            let selected = query
                .topic_filter
                .as_deref()
                .is_some_and(|f| sql::matches(f, &m.topic));
            if !selected {
                continue;
            }
            let message = Message {
                topic: &m.topic,
                payload: &m.payload,
                client_id: &m.client_id,
                account: &m.account,
                now_ms: (self.now() * 1000.0) as i64,
                uuid: self.host.ids.uuid().to_string(),
            };
            let Some(output) = query.apply(&message) else {
                continue;
            };
            let parsed: Value = serde_json::from_slice(&m.payload).unwrap_or(Value::Null);
            let mut failures = Vec::new();
            for action in rule["actions"].as_array().into_iter().flatten() {
                let Some((kind, params)) = action.as_object().and_then(first_entry) else {
                    continue;
                };
                let params = substituted(params, &message, &parsed);
                if let Err((resource, error)) =
                    self.act(m, name, kind, &params, &output, republished).await
                {
                    failures.push(json!({
                        "failedAction": format!("{}Action", capitalized(kind)),
                        "failedResource": resource,
                        "errorMessage": error,
                    }));
                }
            }
            if failures.is_empty() {
                continue;
            }
            let Some((kind, params)) = rule["errorAction"].as_object().and_then(first_entry) else {
                continue;
            };
            let report = json!({
                "ruleName": name,
                "topic": m.topic,
                "clientId": m.client_id,
                "base64OriginalPayload": B64.encode(&m.payload),
                "failures": failures,
            });
            let params = substituted(params, &message, &parsed);
            let report = report.to_string().into_bytes();
            // Nothing is left to report an error action's own failure to.
            let _ = self.act(m, name, kind, &params, &report, republished).await;
        }
    }

    /// Delivers `output` to one action; the failed resource and why otherwise.
    async fn act(
        &self,
        m: &Published,
        rule: &str,
        kind: &str,
        params: &Value,
        output: &[u8],
        republished: &mut Vec<Published>,
    ) -> Result<(), (String, String)> {
        let text = |k: &str| params[k].as_str().unwrap_or_default().to_string();
        let arn = |service: &str, resource: &str| {
            format!("arn:aws:{service}:{}:{}:{resource}", m.region, m.account)
        };
        let lossy = || String::from_utf8_lossy(output).into_owned();
        let (resource, call) = match kind {
            "sqs" => {
                let url = text("queueUrl");
                let queue = url.rsplit('/').next().unwrap_or_default();
                let body = if params["useBase64"] == true {
                    B64.encode(output)
                } else {
                    lossy()
                };
                let call = json!({ "QueueUrl": url, "MessageBody": body });
                (arn("sqs", queue), Call::new("sqs", "SendMessage", call))
            }
            "sns" => {
                let topic = text("targetArn");
                let mut call = json!({ "TopicArn": topic, "Message": lossy() });
                if params["messageFormat"] == "JSON" {
                    call["MessageStructure"] = json!("json");
                }
                (topic, Call::new("sns", "Publish", call))
            }
            "lambda" => {
                let function = text("functionArn");
                let payload: Value = serde_json::from_slice(output).unwrap_or(Value::Null);
                let mut call = targets::lambda_call(&function, &payload);
                call.raw = Bytes::copy_from_slice(output);
                call.headers
                    .push(("x-amz-invocation-type".into(), "Event".into()));
                (function, call)
            }
            "kinesis" => {
                let stream = text("streamName");
                let mut key = text("partitionKey");
                if key.is_empty() {
                    key = self.host.ids.hex(32);
                }
                let call = json!({
                    "StreamName": stream, "PartitionKey": key, "Data": B64.encode(output),
                });
                (
                    arn("kinesis", &format!("stream/{stream}")),
                    Call::new("kinesis", "PutRecord", call),
                )
            }
            "s3" => {
                let (bucket, key) = (text("bucketName"), text("key"));
                let mut call = Call::new("s3", "PutObject", Value::Null);
                call.path.push(("Bucket".into(), bucket.clone()));
                call.path.push(("Key".into(), key.clone()));
                let acl = text("cannedAcl");
                if !acl.is_empty() {
                    call.headers.push(("x-amz-acl".into(), acl));
                }
                call.raw = Bytes::copy_from_slice(output);
                (format!("arn:aws:s3:::{bucket}/{key}"), call)
            }
            "firehose" => {
                let stream = text("deliveryStreamName");
                let mut data = output.to_vec();
                data.extend_from_slice(text("separator").as_bytes());
                let call = json!({
                    "DeliveryStreamName": stream, "Record": { "Data": B64.encode(data) },
                });
                (
                    arn("firehose", &format!("deliverystream/{stream}")),
                    Call::new("firehose", "PutRecord", call),
                )
            }
            "republish" => {
                let topic = text("topic");
                if m.depth >= MAX_REPUBLISH {
                    return Err((topic, "too many republishes in a row".into()));
                }
                republished.push(Published {
                    topic,
                    payload: output.to_vec(),
                    depth: m.depth + 1,
                    ..m.clone()
                });
                return Ok(());
            }
            other => return Err((other.into(), format!("no delivery for {other}"))),
        };
        let rule_arn = arn("iot", &format!("rule/{rule}"));
        let principal = match kind {
            "lambda" => Principal {
                cloud: Some(CloudId::AWS),
                id: "iot.amazonaws.com".into(),
                kind: "service".into(),
                access_key: None,
                account: Some(m.account.clone()),
                region: Some(m.region.clone()),
                claims: json!({ "service": "iot" }),
            },
            _ => targets::role_principal(&text("roleArn"), "iot", rule, &rule_arn),
        };
        let who = targets::As {
            sandbox: &m.sandbox,
            principal,
            origin: targets::resource_id(&rule_arn),
            depth: 1,
        };
        match targets::invoke(&self.host, who, &resource, call).await {
            Ok(out) => match targets::undelivered(&out) {
                None => Ok(()),
                Some(why) => Err((resource, why)),
            },
            Err(e) => Err((resource, targets::error_text(&e).1)),
        }
    }
}

fn first_entry(o: &Map<String, Value>) -> Option<(&str, &Value)> {
    o.iter().next().map(|(k, v)| (k.as_str(), v))
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
        .unwrap_or_default()
}

/// `params` with each `${…}` replaced by its value for the message.
fn substituted(params: &Value, message: &Message, payload: &Value) -> Value {
    let Some(object) = params.as_object() else {
        return params.clone();
    };
    let mut out = Map::new();
    for (key, value) in object {
        let value = match value.as_str() {
            Some(template) => {
                let mut text = String::new();
                let mut from = 0;
                for (a, b) in substitutions(template) {
                    text.push_str(&template[from..a]);
                    let found = sql::expression(&template[a + 2..b])
                        .ok()
                        .and_then(|e| sql::evaluate(&e, message, payload));
                    if let Some(v) = found {
                        text.push_str(&sql::text(&v));
                    }
                    from = b + 1;
                }
                text.push_str(&template[from..]);
                Value::String(text)
            }
            None => value.clone(),
        };
        out.insert(key.clone(), value);
    }
    Value::Object(out)
}
