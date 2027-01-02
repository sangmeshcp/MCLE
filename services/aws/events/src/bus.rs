use crate::Events;
use mcle_cloud_aws::targets::{self, TargetParams};
use mcle_engine_pubsub::filter;
use mcle_engine_queue::NewMessage;
use mcle_sdk::{CloudError, CrudRecord, OpInput, RequestContext, Scope};
use serde_json::{json, Value};
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub(crate) fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

pub(crate) fn rule_arn(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = scope(ctx);
    format!("arn:aws:events:{region}:{account}:rule/{name}")
}

fn invalid_pattern(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidEventPatternException")
}

pub(crate) fn check_pattern(p: &str) -> Result<Value, CloudError> {
    let v: Value = serde_json::from_str(p)
        .map_err(|e| invalid_pattern(format!("Event pattern is not valid. Reason: {e}")))?;
    filter::validate(&v)
        .map_err(|e| invalid_pattern(format!("Event pattern is not valid. Reason: {}", e.0)))?;
    Ok(v)
}

/// `name` of a bus given by name or ARN.
pub(crate) fn bus_name(v: Option<&str>) -> &str {
    match v {
        None | Some("") => "default",
        Some(s) => s.rsplit_once("event-bus/").map_or(s, |(_, n)| n),
    }
}

/// `$`, or a dotted path such as `$.detail.id`.
fn path<'a>(doc: &'a Value, p: &str) -> Option<&'a Value> {
    let rest = p.strip_prefix('$')?;
    rest.split('.')
        .filter(|s| !s.is_empty())
        .try_fold(doc, |v, k| v.get(k))
}

fn transform(t: &Value, event: &Value, rule: &str) -> String {
    let mut out = t["InputTemplate"].as_str().unwrap_or_default().to_string();
    if let Some(paths) = t["InputPathsMap"].as_object() {
        for (k, p) in paths {
            let v = p.as_str().and_then(|p| path(event, p));
            let text = match v {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => String::new(),
            };
            out = out.replace(&format!("<{k}>"), &text);
        }
    }
    out.replace("<aws.events.rule-name>", rule)
        .replace("<aws.events.event>", &event.to_string())
        .replace("<aws.events.event.json>", &event.to_string())
}

/// What a target receives: the whole event, a constant, a path into it, or a template.
fn payload(target: &Value, event: &Value, rule: &str) -> String {
    if let Some(s) = target["Input"].as_str() {
        return s.to_string();
    }
    if let Some(p) = target["InputPath"].as_str() {
        return match path(event, p) {
            Some(v) => v.to_string(),
            None => String::new(),
        };
    }
    if target["InputTransformer"].is_object() {
        return transform(&target["InputTransformer"], event, rule);
    }
    event.to_string()
}

fn failed(code: &str, msg: &str) -> Value {
    json!({"ErrorCode": code, "ErrorMessage": msg})
}

impl Events {
    fn time(&self, entry: &Value) -> String {
        let t = match &entry["Time"] {
            Value::Number(n) => n
                .as_f64()
                .and_then(|s| OffsetDateTime::from_unix_timestamp(s as i64).ok()),
            Value::String(s) => OffsetDateTime::parse(s, &Rfc3339).ok().or_else(|| {
                s.parse::<f64>()
                    .ok()
                    .and_then(|s| OffsetDateTime::from_unix_timestamp(s as i64).ok())
            }),
            _ => None,
        }
        .unwrap_or_else(|| self.host.clock.now());
        let t = t.replace_nanosecond(0).unwrap_or(t);
        t.format(&Rfc3339).unwrap_or_default()
    }

    pub(crate) fn custom(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        match op {
            "PutEvents" => self.put_events(ctx, &input.body),
            "TestEventPattern" => {
                let p = check_pattern(input.body_str("EventPattern").unwrap_or_default())?;
                let event: Value = serde_json::from_str(input.body_str("Event").unwrap_or("{}"))
                    .map_err(|e| {
                        CloudError::invalid(format!("Event is not valid JSON: {e}"))
                            .with_code("InvalidEventPatternException")
                    })?;
                Ok(json!({"Result": filter::matches(&p, &event)}))
            }
            _ => Err(CloudError::not_implemented("events", op)),
        }
    }

    pub(crate) fn put_events(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let entries = body["Entries"].as_array().cloned().unwrap_or_default();
        if entries.is_empty() || entries.len() > 10 {
            return Err(CloudError::invalid(
                "1 validation error detected: Value at 'entries' failed to satisfy constraint: Member must have length between 1 and 10",
            )
            .with_code("ValidationException"));
        }
        let (account, region) = scope(ctx);
        let rules = self.generic.engine().list(&ctx.sandbox, "rule", "");
        let mut results = Vec::new();
        let mut failures = 0;
        for e in &entries {
            let missing = ["Source", "DetailType", "Detail"]
                .into_iter()
                .find(|f| e[*f].as_str().is_none_or(str::is_empty));
            if let Some(f) = missing {
                failures += 1;
                results.push(failed(
                    "InvalidArgument",
                    &format!("Parameter {f} is not valid. Reason: {f} is a required argument."),
                ));
                continue;
            }
            let Ok(detail) = serde_json::from_str::<Value>(e["Detail"].as_str().unwrap_or("{}"))
                .map_err(|_| ())
                .and_then(|d| if d.is_object() { Ok(d) } else { Err(()) })
            else {
                failures += 1;
                results.push(failed("MalformedDetail", "Detail is malformed."));
                continue;
            };
            let id = self.host.ids.uuid().to_string();
            let event = json!({
                "version": "0",
                "id": id,
                "detail-type": e["DetailType"],
                "source": e["Source"],
                "account": account,
                "time": self.time(e),
                "region": region,
                "resources": e["Resources"].as_array().cloned().unwrap_or_default(),
                "detail": detail,
            });
            let named = e["EventBusName"].as_str();
            let bus = bus_name(named);
            // A bus named by ARN may belong to another account or region: its rules run there,
            // and the event keeps the sender's account.
            let (owner, at) = named
                .and_then(|a| {
                    let mut p = a.strip_prefix("arn:")?.split(':').skip(2);
                    Some((p.next()?.to_string(), p.next()?.to_string()))
                })
                .map_or_else(
                    || (account.clone(), region.clone()),
                    |(region, account)| (account, region),
                );
            let mut there = ctx.clone();
            there.scope = Scope::Aws {
                account: owner.clone(),
                region: at.clone(),
            };
            self.archive(&there, bus, &event);
            self.route(&there, &rules, bus, &event, None, &id);
            results.push(json!({"EventId": id}));
        }
        Ok(json!({"FailedEntryCount": failures, "Entries": results}))
    }

    /// Delivers `event` to the targets of the rules of `ctx`'s scope on `bus` that match it,
    /// of those named by `only` if given.
    pub(crate) fn route(
        &self,
        ctx: &RequestContext,
        rules: &[CrudRecord],
        bus: &str,
        event: &Value,
        only: Option<&[String]>,
        id: &str,
    ) {
        let (owner, at) = scope(ctx);
        let prefix = format!("{owner}/{at}/");
        for r in rules {
            let rb = &r.body;
            if !r.id.starts_with(&prefix)
                || rb["State"].as_str() != Some("ENABLED")
                || bus_name(rb["EventBusName"].as_str()) != bus
            {
                continue;
            }
            let rule = crate::buses::short(rb["Name"].as_str().unwrap_or(&r.name));
            let path = match bus {
                "default" => rule.to_string(),
                _ => format!("{bus}/{rule}"),
            };
            if only.is_some_and(|arns| !arns.contains(&rule_arn(ctx, &path))) {
                continue;
            }
            let Some(pattern) = rb["EventPattern"]
                .as_str()
                .and_then(|p| serde_json::from_str::<Value>(p).ok())
            else {
                continue;
            };
            if !filter::matches(&pattern, event) {
                continue;
            }
            for t in rb["Targets"].as_array().into_iter().flatten() {
                self.deliver(ctx, t, event, rule, id);
            }
        }
    }

    /// SQS queues, Lambda functions and API destinations are delivered to; other target types are accepted and
    /// not invoked.
    fn deliver(&self, ctx: &RequestContext, t: &Value, event: &Value, rule: &str, id: &str) {
        let Some(arn) = t["Arn"].as_str() else {
            return;
        };
        if mcle_cloud_aws::targets::target_kind(arn) == Some("apidestination") {
            self.deliver_to_destination(ctx, t, payload(t, event, rule), rule);
            return;
        }
        let p: Vec<&str> = arn.split(':').collect();
        if p.len() >= 7 && p[2] == "lambda" {
            let body = payload(t, event, rule);
            let input = serde_json::from_str(&body).unwrap_or(Value::String(body));
            let scope = Scope::Aws {
                account: p[4].to_string(),
                region: p[3].to_string(),
            };
            mcle_engine_pubsub::relay::send(
                &self.host,
                ctx,
                &scope,
                "aws:lambda:Invoke",
                arn,
                json!({"FunctionName": arn, "Payload": input}),
            );
            return;
        }
        if p.len() < 6 || p[2] != "sqs" {
            return;
        }
        let key = format!("sqs/{}/{}/{}", p[4], p[3], p[5]);
        let Some(cfg) = self.queues.config(&ctx.sandbox, &key) else {
            return;
        };
        let (account, _) = scope(ctx);
        let group = t["SqsParameters"]["MessageGroupId"]
            .as_str()
            .map(str::to_string);
        let _ = self.queues.send(
            &ctx.sandbox,
            &key,
            NewMessage {
                body: payload(t, event, rule),
                meta: json!({"attributes": {}, "system": null, "sender": account}),
                delay: None,
                group: if cfg.fifo { group } else { None },
                dedup: if cfg.fifo { Some(id.to_string()) } else { None },
                id: None,
            },
        );
    }
}

impl Events {
    /// Calls an API destination as the target's role, trying three times before the target's
    /// dead-letter queue.
    fn deliver_to_destination(&self, ctx: &RequestContext, t: &Value, body: String, rule: &str) {
        let (Ok(rt), Some(arn), Some(role)) = (
            tokio::runtime::Handle::try_current(),
            t["Arn"].as_str().map(str::to_string),
            t["RoleArn"].as_str().map(str::to_string),
        ) else {
            return;
        };
        let (host, sandbox, target) = (self.host.clone(), ctx.sandbox.clone(), t.clone());
        let source = rule_arn(ctx, rule);
        rt.spawn(async move {
            let base = host.config().public_base_url;
            let params = TargetParams {
                http: target["HttpParameters"].clone(),
                ..Default::default()
            };
            let run = |arn: String, call| {
                let who = targets::As {
                    sandbox: &sandbox,
                    principal: targets::role_principal(&role, "events", "events", &source),
                    origin: targets::resource_id(&source),
                    depth: 1,
                };
                let host = &host;
                async move { targets::invoke(host, who, &arn, call).await }
            };
            for attempt in 0..3u32 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(500 << attempt)).await;
                }
                let Ok(call) = targets::target_call(&base, &arn, &body, &params) else {
                    return;
                };
                if run(arn.clone(), call).await.is_ok() {
                    return;
                }
            }
            let Some(queue) = target["DeadLetterConfig"]["Arn"].as_str() else {
                return;
            };
            if let Ok(call) = targets::target_call(&base, queue, &body, &TargetParams::default()) {
                // Nothing more can be done for a queue that refuses it.
                let _ = run(queue.to_string(), call).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_shape_their_input() {
        let ev = json!({"source": "app", "detail": {"id": 7, "who": "ann"}});
        assert_eq!(payload(&json!({}), &ev, "r"), ev.to_string());
        assert_eq!(payload(&json!({"Input": "k"}), &ev, "r"), "k");
        assert_eq!(payload(&json!({"InputPath": "$.detail.id"}), &ev, "r"), "7");
        let t = json!({"InputTransformer": {
            "InputPathsMap": {"who": "$.detail.who"},
            "InputTemplate": "\"<who> via <aws.events.rule-name>\""
        }});
        assert_eq!(payload(&t, &ev, "r1"), "\"ann via r1\"");
        assert_eq!(
            bus_name(Some("arn:aws:events:us-east-1:1:event-bus/b")),
            "b"
        );
    }
}
