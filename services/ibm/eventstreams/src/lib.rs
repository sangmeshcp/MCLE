#![forbid(unsafe_code)]
//! IBM Event Streams: the admin REST API for topics and the REST producer API. Topics are
//! those of MCLE's Kafka listener.

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, Records};
use mcle_engine_log::{LogEngine, NewRecord};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use mcle_wire_kafka::topics::{self, Topic, TopicError};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// The REST producer's limit on a request's payload.
const MAX_PAYLOAD: usize = 64 * 1024;

pub struct EventStreams {
    logs: LogEngine,
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(EventStreams {
        logs: LogEngine::new(host),
        records: Records::new(host),
    })
}

fn unprocessable(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message.into())
        .with_status(422)
        .with_code("unprocessable_entity")
}

fn topic_error(name: &str) -> impl Fn(TopicError) -> CloudError + '_ {
    move |e| match e {
        TopicError::NotFound => not_found("Topic", name),
        TopicError::Exists => unprocessable(format!("Topic '{name}' already exists.")),
        TopicError::InvalidName => unprocessable(format!("Topic name '{name}' is not valid.")),
        TopicError::Partitions => unprocessable(format!(
            "The partition count must be between 1 and {} and can only be increased.",
            topics::MAX_PARTITIONS
        )),
        TopicError::Config(why) => unprocessable(why),
    }
}

fn detail(t: &Topic) -> Value {
    let config = |name: &str| {
        t.configs
            .iter()
            .find(|(n, _)| *n == name)
            .map_or("", |(_, v)| v.as_str())
    };
    let configs: Map<String, Value> = t
        .configs
        .iter()
        .map(|(n, v)| (n.to_string(), json!(v)))
        .collect();
    let replicas: Vec<Value> = (0..t.partitions)
        .map(|p| json!({"id": p, "brokers": {"replicas": [0]}}))
        .collect();
    json!({
        "name": t.name,
        "partitions": t.partitions,
        "replicationFactor": 1,
        "retentionMs": config("retention.ms").parse::<i64>().unwrap_or_default(),
        "cleanupPolicy": config("cleanup.policy"),
        "configs": configs,
        "replicaAssignments": replicas,
    })
}

/// The `configs` of a create or update body as changes; `None` restores the default.
fn settings(body: &Value) -> Result<Vec<(String, Option<String>)>, CloudError> {
    let Some(configs) = body.get("configs").filter(|c| !c.is_null()) else {
        return Ok(Vec::new());
    };
    let configs = configs
        .as_array()
        .ok_or_else(|| records::invalid("configs must be an array"))?;
    configs
        .iter()
        .map(|c| {
            let name = c["name"]
                .as_str()
                .ok_or_else(|| records::invalid("each config needs a name"))?;
            let value = match (c["reset_to_default"].as_bool(), c["value"].as_str()) {
                (Some(true), _) => None,
                (_, Some(v)) => Some(v.to_string()),
                _ => return Err(records::invalid(format!("config {name} needs a value"))),
            };
            Ok((name.to_string(), value))
        })
        .collect()
}

fn count(body: &Value, field: &str) -> Result<Option<usize>, CloudError> {
    match body.get(field).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|n| Some(usize::try_from(n).unwrap_or(usize::MAX)))
            .ok_or_else(|| records::invalid(format!("{field} must be a number"))),
    }
}

/// A key or value of the REST producer: `{"type": "text"|"binary"|"json", "data": …}`.
fn payload(body: &Value, field: &str) -> Result<Option<Vec<u8>>, CloudError> {
    let Some(v) = body.get(field).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    if ["schema", "schema_id", "schema_name"]
        .iter()
        .any(|k| !v[*k].is_null())
    {
        return Err(records::invalid("MCLE does not support schemas"));
    }
    let bad = |what: &str| records::invalid(format!("'{field}' {what}"));
    let data = &v["data"];
    match v["type"].as_str() {
        Some("text") => data
            .as_str()
            .map(|s| Some(s.as_bytes().to_vec()))
            .ok_or_else(|| bad("data must be a string")),
        Some("binary") => data
            .as_str()
            .and_then(|s| B64.decode(s).ok())
            .map(Some)
            .ok_or_else(|| bad("data must be base64")),
        Some("json") => match data {
            Value::Null => Err(bad("needs data")),
            Value::String(s) => serde_json::from_str::<Value>(s)
                .map(|_| Some(s.as_bytes().to_vec()))
                .map_err(|_| bad("data must be JSON")),
            v => Ok(Some(v.to_string().into_bytes())),
        },
        _ => Err(bad("type must be text, binary or json")),
    }
}

impl EventStreams {
    /// An instance's own host must name a live Event Streams instance.
    fn check_instance(&self, ctx: &RequestContext, input: &OpInput) -> Result<(), CloudError> {
        let host = input.header("host").unwrap_or_default();
        let host = host.split(':').next().unwrap_or_default();
        if !host.ends_with(".eventstreams.cloud.ibm.com") {
            return Ok(());
        }
        let guid = host.split('.').next().unwrap_or_default();
        self.records
            .find(ctx, &records::RESOURCE_INSTANCE, guid)
            .filter(|i| i["resource_id"] == "messagehub" && i["state"] != "removed")
            .map(|_| ())
            .ok_or_else(|| not_found("Event Streams instance", guid))
    }

    fn produce(
        &self,
        sb: &SandboxId,
        name: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        if body.to_string().len() > MAX_PAYLOAD {
            return Err(CloudError::invalid("The payload is larger than 64 KiB").with_status(413));
        }
        let key = payload(body, "key")?;
        let value = payload(body, "value")?.ok_or_else(|| records::invalid("value is required"))?;
        let mut headers = Vec::new();
        for h in body["headers"].as_array().into_iter().flatten() {
            let value = h["value"].as_str().and_then(|v| B64.decode(v).ok());
            let (Some(name), Some(value)) = (h["name"].as_str(), value) else {
                return Err(records::invalid(
                    "each header needs a name and a base64 value",
                ));
            };
            headers.push((name.to_string(), value));
        }
        let log = topics::log_key(name);
        let partitions = self
            .logs
            .partitions(sb, &log)
            .map_err(|_| not_found("Topic", name))?;
        // Records with one key share a partition; the others are spread evenly.
        let partition = match &key {
            Some(k) => {
                let hash = k.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                    (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
                });
                (hash % partitions.len().max(1) as u64) as u32
            }
            None => partitions
                .iter()
                .enumerate()
                .min_by_key(|(_, p)| p.next)
                .map_or(0, |(i, _)| i as u32),
        };
        let record = NewRecord {
            key,
            value,
            headers,
            time: None,
            meta: Value::Null,
        };
        let (offsets, time) = self
            .logs
            .append(sb, &log, partition, vec![record])
            .map_err(|e| {
                CloudError::new(ErrorKind::Internal, format!("cannot append: {e:?}"))
            })?;
        Ok(OpOutput::json_status(
            202,
            json!({"metadata": {
                "topic": name,
                "partition": partition,
                "offset": offsets.first(),
                "timestamp": (time.unix_timestamp_nanos() / 1_000_000) as i64,
            }}),
        ))
    }

    fn serve(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.check_instance(ctx, input)?;
        let sb = &ctx.sandbox;
        let name = input.param("topic_name").unwrap_or_default();
        Ok(match op {
            "create_topic" => {
                let body = &input.body;
                let name = body["name"]
                    .as_str()
                    .ok_or_else(|| records::invalid("name is required"))?;
                let partitions = count(body, "partitions")?
                    .or(count(body, "partition_count")?)
                    .unwrap_or(1);
                topics::create(&self.logs, sb, name, partitions, &settings(body)?)
                    .map_err(topic_error(name))?;
                OpOutput::empty(202)
            }
            "list_topics" => {
                let filter = input.query("topic_filter").unwrap_or_default();
                let number = |k: &str| input.query(k).and_then(|v| v.parse::<usize>().ok());
                let per_page = number("per_page").unwrap_or(usize::MAX);
                let skip = (number("page").unwrap_or(1).max(1) - 1).saturating_mul(per_page);
                let items: Vec<Value> = topics::list(&self.logs, sb)
                    .iter()
                    .filter(|t| t.name.contains(filter))
                    .skip(skip)
                    .take(per_page)
                    .map(detail)
                    .collect();
                OpOutput::json(Value::Array(items))
            }
            "get_topic" => OpOutput::json(detail(
                &topics::get(&self.logs, sb, name).map_err(topic_error(name))?,
            )),
            "update_topic" => {
                let partitions = count(&input.body, "new_total_partition_count")?;
                topics::update(&self.logs, sb, name, partitions, &settings(&input.body)?)
                    .map_err(topic_error(name))?;
                OpOutput::empty(202)
            }
            "delete_topic" => {
                topics::delete(&self.logs, sb, name).map_err(topic_error(name))?;
                OpOutput::empty(202)
            }
            "produce_record" => self.produce(sb, name, &input.body)?,
            _ => return Err(CloudError::not_implemented("eventstreams", op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for EventStreams {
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
        self.serve(ctx, meta.name, &input)
    }
}
