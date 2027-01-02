#![forbid(unsafe_code)]

//! The AWS IoT data plane over HTTPS: device shadows and Publish. Every message goes on the
//! event bus, where IoT Core's topic rules take it.

#[path = "../gen/mod.rs"]
pub mod gen;
mod shadow;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CloudEvent, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use shadow::Shadow;
use std::sync::{Arc, Mutex};

/// The event IoT Core's rules subscribe to.
const PUBLISHED: &str = "aws.iot.message";
const MAX_SHADOW: usize = 8192;
const MAX_MESSAGE: usize = 128 * 1024;

#[derive(Clone, Serialize, Deserialize)]
struct Retained {
    payload: String,
    qos: u8,
    modified_ms: i64,
}

pub struct IotData {
    host: Host,
    shadows: Store<Shadow>,
    retained: Store<Retained>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(IotData {
        host: host.clone(),
        shadows: Store::new(host.state.clone(), "iotdata-shadows"),
        retained: Store::new(host.state.clone(), "iotdata-retained"),
        lock: Mutex::new(()),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn check_name(what: &str, name: &str, max: usize) -> Result<(), CloudError> {
    let ok = !name.is_empty()
        && name.len() <= max
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ":_-".contains(c));
    if !ok {
        return Err(invalid(format!("Invalid {what}: {name:?}")));
    }
    Ok(())
}

fn check_topic(topic: &str) -> Result<(), CloudError> {
    let bad = topic.is_empty()
        || topic.len() > 256
        || topic.contains(['+', '#'])
        || topic.matches('/').count() > 7 + if topic.starts_with('$') { 5 } else { 0 };
    if bad {
        return Err(invalid(format!("Invalid topic: {topic:?}")));
    }
    Ok(())
}

/// The shadow a `$aws/things/…/shadow…/{action}` topic addresses.
fn shadow_topic(topic: &str) -> Option<(&str, &str, &str)> {
    let rest = topic.strip_prefix("$aws/things/")?;
    match rest.split('/').collect::<Vec<_>>().as_slice() {
        [thing, "shadow", action] => Some((thing, "", action)),
        [thing, "shadow", "name", name, action] => Some((thing, name, action)),
        _ => None,
    }
}

fn payload_output(v: &Value) -> OpOutput {
    OpOutput {
        status: 200,
        headers: Vec::new(),
        body: Body::Bytes {
            content_type: "application/json".into(),
            data: v.to_string().into_bytes().into(),
        },
    }
}

/// A shadow operation's target.
struct Target<'a> {
    ctx: &'a RequestContext,
    thing: String,
    name: String,
}

impl Target<'_> {
    fn key(&self) -> String {
        let (account, region) = scope(self.ctx);
        format!("{account}/{region}/{}/{}", self.thing, self.name)
    }

    fn topic(&self, suffix: &str) -> String {
        let named = if self.name.is_empty() {
            String::new()
        } else {
            format!("/name/{}", self.name)
        };
        format!("$aws/things/{}/shadow{named}/{suffix}", self.thing)
    }

    fn no_shadow(&self) -> CloudError {
        let name = if self.name.is_empty() {
            &self.thing
        } else {
            &self.name
        };
        missing(format!("No shadow exists with name: '{name}'"))
    }
}

impl IotData {
    fn now_ms(&self) -> i64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    fn emit(&self, ctx: &RequestContext, topic: &str, payload: &[u8]) {
        let (account, region) = scope(ctx);
        self.host.bus.publish(CloudEvent {
            id: self.host.ids.uuid().to_string(),
            source: format!("arn:aws:iot:{region}:{account}:topic/{topic}"),
            kind: PUBLISHED.into(),
            time: self.host.clock.now(),
            data: json!({
                "account": account,
                "region": region,
                "topic": topic,
                "payload": B64.encode(payload),
                "clientId": "",
            }),
            sandbox: ctx.sandbox.clone(),
        });
    }

    fn live(&self, t: &Target) -> Option<Shadow> {
        self.shadows
            .get(&t.ctx.sandbox, &t.key())
            .filter(|s| !s.deleted)
    }

    fn get_shadow(&self, t: &Target) -> Result<Value, CloudError> {
        let s = self.live(t).ok_or_else(|| t.no_shadow())?;
        let (mut state, mut metadata) = s.view();
        let (delta, at) = shadow::delta(&s.desired, &s.desired_at, &s.reported);
        if !delta.is_empty() {
            state["delta"] = Value::Object(delta);
            metadata["delta"] = Value::Object(at);
        }
        Ok(json!({
            "state": state,
            "metadata": metadata,
            "version": s.version,
            "timestamp": self.now_ms() / 1000,
        }))
    }

    fn update_shadow(&self, t: &Target, raw: &[u8]) -> Result<Value, CloudError> {
        if raw.len() > MAX_SHADOW {
            return Err(
                CloudError::invalid("The payload exceeds the maximum size allowed")
                    .with_code("RequestEntityTooLargeException")
                    .with_status(413),
            );
        }
        let document: Value =
            serde_json::from_slice(raw).map_err(|_| invalid("Payload contains invalid json"))?;
        let patch = shadow::patch(&document).map_err(invalid)?;
        let stored = self
            .shadows
            .get(&t.ctx.sandbox, &t.key())
            .unwrap_or_default();
        if let Some(v) = document.get("version") {
            if v.as_u64() != Some(stored.version) || stored.deleted {
                return Err(CloudError::new(ErrorKind::Conflict, "Version conflict")
                    .with_code("ConflictException"));
            }
        }
        let token = match document.get("clientToken") {
            None => None,
            Some(Value::String(s)) if s.len() <= 64 => Some(s.clone()),
            Some(_) => return Err(invalid("Invalid clientToken")),
        };
        let at = self.now_ms() / 1000;
        let mut next = stored.clone();
        next.apply(patch, at);
        let (old_state, old_metadata) = stored.view();
        let (state, metadata) = next.view();
        if state.to_string().len() > MAX_SHADOW {
            return Err(
                CloudError::invalid("The shadow exceeds the maximum size allowed")
                    .with_code("RequestEntityTooLargeException")
                    .with_status(413),
            );
        }
        self.shadows.put(&t.ctx.sandbox, &t.key(), &next)?;

        let mut accepted = json!({
            "state": document["state"],
            "metadata": {},
            "version": next.version,
            "timestamp": at,
        });
        for (section, value) in patch {
            accepted["metadata"][section] = shadow::stamps(value, at);
        }
        let mut documents = json!({
            "current": { "state": state, "metadata": metadata, "version": next.version },
            "timestamp": at,
        });
        if stored.version > 0 && !stored.deleted {
            documents["previous"] = json!({
                "state": old_state, "metadata": old_metadata, "version": stored.version,
            });
        }
        let (delta, delta_at) = shadow::delta(&next.desired, &next.desired_at, &next.reported);
        let mut delta_message = (!delta.is_empty()).then(|| {
            json!({
                "state": delta, "metadata": delta_at, "version": next.version, "timestamp": at,
            })
        });
        if let Some(token) = token {
            accepted["clientToken"] = json!(token);
            documents["clientToken"] = json!(token);
            if let Some(d) = &mut delta_message {
                d["clientToken"] = json!(token);
            }
        }
        self.emit(
            t.ctx,
            &t.topic("update/accepted"),
            accepted.to_string().as_bytes(),
        );
        self.emit(
            t.ctx,
            &t.topic("update/documents"),
            documents.to_string().as_bytes(),
        );
        if let Some(d) = delta_message {
            self.emit(t.ctx, &t.topic("update/delta"), d.to_string().as_bytes());
        }
        Ok(accepted)
    }

    fn delete_shadow(&self, t: &Target) -> Result<Value, CloudError> {
        let s = self.live(t).ok_or_else(|| t.no_shadow())?;
        let version = s.version;
        let gone = Shadow {
            version,
            deleted: true,
            ..Shadow::default()
        };
        self.shadows.put(&t.ctx.sandbox, &t.key(), &gone)?;
        let out = json!({ "version": version, "timestamp": self.now_ms() / 1000 });
        self.emit(
            t.ctx,
            &t.topic("delete/accepted"),
            out.to_string().as_bytes(),
        );
        Ok(out)
    }

    fn named_shadows(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let thing = input.param("thingName").unwrap_or_default();
        check_name("thingName", thing, 128)?;
        let (account, region) = scope(ctx);
        let prefix = format!("{account}/{region}/{thing}/");
        let after = input.query("nextToken").unwrap_or_default();
        let size = match input.query("pageSize") {
            None => 25,
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| invalid("pageSize must be between 1 and 100"))?,
        };
        let mut names: Vec<String> = self
            .shadows
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .filter(|(_, s)| !s.deleted)
            .map(|(k, _)| k[prefix.len()..].to_string())
            .filter(|n| !n.is_empty() && n.as_str() > after)
            .collect();
        names.sort();
        let more = names.len() > size;
        names.truncate(size);
        let mut out = json!({ "results": names, "timestamp": self.now_ms() / 1000 });
        if more {
            out["nextToken"] = json!(names.last());
        }
        Ok(out)
    }

    fn publish(&self, ctx: &RequestContext, input: &OpInput) -> Result<(), CloudError> {
        let topic = input.param("topic").unwrap_or_default().to_string();
        check_topic(&topic)?;
        let qos = match input.query("qos") {
            None | Some("0") => 0,
            Some("1") => 1,
            Some(_) => return Err(invalid("qos must be 0 or 1")),
        };
        let mqtt5 = ["contentType", "responseTopic", "messageExpiry"];
        let headers = [
            "x-amz-mqtt5-user-properties",
            "x-amz-mqtt5-correlation-data",
        ];
        if mqtt5.iter().any(|k| input.query(k).is_some())
            || headers.iter().any(|h| input.header(h).is_some())
        {
            return Err(invalid("MCLE does not support MQTT 5 message properties"));
        }
        if input.raw.len() > MAX_MESSAGE {
            return Err(invalid("the payload is larger than 128 KB"));
        }
        if input.query("retain") == Some("true") {
            let (account, region) = scope(ctx);
            let key = format!("{account}/{region}/{topic}");
            if input.raw.is_empty() {
                self.retained.delete(&ctx.sandbox, &key);
            } else {
                let record = Retained {
                    payload: B64.encode(&input.raw),
                    qos,
                    modified_ms: self.now_ms(),
                };
                self.retained.put(&ctx.sandbox, &key, &record)?;
            }
        }
        self.emit(ctx, &topic, &input.raw);
        // The shadow service listens on its own topics.
        if let Some((thing, name, action)) = shadow_topic(&topic) {
            let t = Target {
                ctx,
                thing: thing.to_string(),
                name: name.to_string(),
            };
            let answer = match action {
                "update" => self.update_shadow(&t, &input.raw).err(),
                "get" => match self.get_shadow(&t) {
                    Ok(v) => {
                        self.emit(ctx, &t.topic("get/accepted"), v.to_string().as_bytes());
                        None
                    }
                    Err(e) => Some(e),
                },
                "delete" => self.delete_shadow(&t).err(),
                _ => None,
            };
            if let Some(e) = answer {
                let code = e.kind.http_status();
                let rejected = json!({ "code": code, "message": e.message });
                let topic = t.topic(&format!("{action}/rejected"));
                self.emit(ctx, &topic, rejected.to_string().as_bytes());
            }
        }
        Ok(())
    }

    fn retained_message(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let topic = input.param("topic").unwrap_or_default();
        let (account, region) = scope(ctx);
        let r = self
            .retained
            .get(&ctx.sandbox, &format!("{account}/{region}/{topic}"))
            .ok_or_else(|| missing("no retained message for the topic"))?;
        Ok(json!({
            "topic": topic,
            "payload": r.payload,
            "qos": r.qos,
            "lastModifiedTime": r.modified_ms,
        }))
    }

    fn retained_list(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (account, region) = scope(ctx);
        let prefix = format!("{account}/{region}/");
        let after = input.query("nextToken").unwrap_or_default();
        let size = match input.query("maxResults") {
            None => 200,
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=200).contains(n))
                .ok_or_else(|| invalid("maxResults must be between 1 and 200"))?,
        };
        let mut rest = self
            .retained
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .map(|(k, r)| (k[prefix.len()..].to_string(), r))
            .filter(|(t, _)| t.as_str() > after)
            .peekable();
        let mut topics = Vec::new();
        let mut last = None;
        for (topic, r) in rest.by_ref().take(size) {
            let bytes = B64.decode(&r.payload).map_or(0, |b| b.len());
            topics.push(json!({
                "topic": topic, "payloadSize": bytes, "qos": r.qos,
                "lastModifiedTime": r.modified_ms,
            }));
            last = Some(topic);
        }
        let mut out = json!({ "retainedTopics": topics });
        if rest.peek().is_some() {
            out["nextToken"] = json!(last);
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for IotData {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }

    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }

    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let target = || -> Result<Target, CloudError> {
            let thing = input.param("thingName").unwrap_or_default().to_string();
            check_name("thingName", &thing, 128)?;
            let name = input.query("name").or_else(|| input.query("shadowName"));
            if let Some(n) = name {
                check_name("shadowName", n, 64)?;
            }
            Ok(Target {
                ctx,
                thing,
                name: name.unwrap_or_default().to_string(),
            })
        };
        Ok(match meta.name {
            "GetThingShadow" => payload_output(&self.get_shadow(&target()?)?),
            "UpdateThingShadow" => payload_output(&self.update_shadow(&target()?, &input.raw)?),
            "DeleteThingShadow" => payload_output(&self.delete_shadow(&target()?)?),
            "ListNamedShadowsForThing" => OpOutput::json(self.named_shadows(ctx, &input)?),
            "Publish" => {
                self.publish(ctx, &input)?;
                OpOutput::json(json!({}))
            }
            "GetRetainedMessage" => OpOutput::json(self.retained_message(ctx, &input)?),
            "ListRetainedMessages" => OpOutput::json(self.retained_list(ctx, &input)?),
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
