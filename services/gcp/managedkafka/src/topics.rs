//! Topics and consumer groups: views of the listener's logs and their committed offsets.

use crate::{integer, ManagedKafka};
use mcle_cloud_gcp::aip::{exists, invalid, name_of, not_found};
use mcle_cloud_gcp::{lists, query};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const MAX_PARTITIONS: i64 = 10_000;

fn partition_count(v: &Value) -> Result<usize, CloudError> {
    integer(v)
        .filter(|n| (1..=MAX_PARTITIONS).contains(n))
        .map(|n| n as usize)
        .ok_or_else(|| invalid("partitionCount must be between 1 and 10000."))
}

/// `<cluster>` of `<cluster>/<collection>/<id>`, and the id.
fn split(name: &str) -> (&str, &str) {
    let mut parts = name.rsplitn(3, '/');
    let id = parts.next().unwrap_or_default();
    parts.next();
    (parts.next().unwrap_or_default(), id)
}

impl ManagedKafka {
    pub(crate) fn drop_topics(&self, ctx: &RequestContext, cluster: &str) {
        let sb = &ctx.sandbox;
        for (topic, record) in self.topics.list(sb, "") {
            if record["cluster"] == cluster {
                self.logs.remove(sb, &mcle_wire_kafka::topic_log(&topic));
                self.topics.delete(sb, &topic);
            }
        }
    }

    fn topic(&self, ctx: &RequestContext, cluster: &str, id: &str) -> Option<Value> {
        let log = mcle_wire_kafka::topic_log(id);
        let partitions = self.logs.partitions(&ctx.sandbox, &log).ok()?;
        let config = self.logs.config(&ctx.sandbox, &log)?;
        let record = self.topics.get(&ctx.sandbox, id).unwrap_or_default();
        let mut topic = json!({
            "name": format!("{cluster}/topics/{id}"),
            "partitionCount": partitions.len(),
            "replicationFactor": integer(&record["replicationFactor"]).unwrap_or(1),
        });
        if config.meta["configs"]
            .as_object()
            .is_some_and(|c| !c.is_empty())
        {
            topic["configs"] = config.meta["configs"].clone();
        }
        Some(topic)
    }

    fn topic_names(&self, ctx: &RequestContext) -> Vec<String> {
        self.logs
            .list(&ctx.sandbox, mcle_wire_kafka::PREFIX)
            .into_iter()
            .filter_map(|(k, _)| Some(k.strip_prefix(mcle_wire_kafka::PREFIX)?.to_string()))
            .collect()
    }

    fn configs(sent: &Value) -> Result<mcle_engine_log::Config, CloudError> {
        let configs = match sent {
            Value::Null => Map::new(),
            Value::Object(o) => o.clone(),
            _ => return Err(invalid("configs must be a map of strings.")),
        };
        mcle_wire_kafka::topic_config(&configs).map_err(invalid)
    }

    pub(crate) fn topic_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let verb = op.rsplit('.').next().unwrap_or_default();
        let name = name_of(op, input);
        let store = |e: mcle_engine_log::LogError| CloudError::internal(format!("{e:?}"));
        let _guard = self.records.lock();
        Ok(OpOutput::json(match verb {
            "list" => {
                self.records.require(sb, &name)?;
                let items = self
                    .topic_names(ctx)
                    .iter()
                    .filter_map(|t| self.topic(ctx, &name, t))
                    .collect();
                lists::page(input, "topics", items)?
            }
            "create" => {
                self.records.require(sb, &name)?;
                let id = query(input, "topicId").unwrap_or_default();
                if !mcle_wire_kafka::valid_topic(id) {
                    return Err(invalid(format!("Invalid topic id '{id}'.")));
                }
                let count = partition_count(&input.body["partitionCount"])?;
                let replicas = integer(&input.body["replicationFactor"])
                    .filter(|n| (1..=10).contains(n))
                    .ok_or_else(|| invalid("replicationFactor must be between 1 and 10."))?;
                let config = Self::configs(&input.body["configs"])?;
                let log = mcle_wire_kafka::topic_log(id);
                let made = self
                    .logs
                    .create(sb, &log, vec![Value::Null; count], config)
                    .map_err(store)?;
                if !made {
                    return Err(exists(&format!("{name}/topics/{id}")));
                }
                let record = json!({"cluster": name, "replicationFactor": replicas});
                self.topics.put(sb, id, &record)?;
                self.topic(ctx, &name, id).unwrap_or_default()
            }
            _ => {
                let (cluster, id) = split(&name);
                self.records.require(sb, cluster)?;
                let current = self
                    .topic(ctx, cluster, id)
                    .ok_or_else(|| not_found(&name))?;
                let log = mcle_wire_kafka::topic_log(id);
                match verb {
                    "get" => current,
                    "delete" => {
                        self.logs.remove(sb, &log);
                        self.topics.delete(sb, id);
                        json!({})
                    }
                    _ => {
                        let mask = query(input, "updateMask").unwrap_or("partitionCount,configs");
                        let mut grow = 0;
                        let mut configs = None;
                        for field in mask.split(',') {
                            match field.trim().split('.').next().unwrap_or_default() {
                                "partitionCount" | "partition_count" => {
                                    if input.body["partitionCount"].is_null() {
                                        continue;
                                    }
                                    let wanted = partition_count(&input.body["partitionCount"])?;
                                    let have = integer(&current["partitionCount"]).unwrap_or(0);
                                    grow = wanted.checked_sub(have as usize).ok_or_else(|| {
                                        invalid("The partition count can only be increased.")
                                    })?;
                                }
                                "configs" => {
                                    configs = Some(Self::configs(&input.body["configs"])?);
                                }
                                other => {
                                    return Err(invalid(format!(
                                        "Field '{other}' cannot be changed."
                                    )))
                                }
                            }
                        }
                        if let Some(new) = configs {
                            self.logs.configure(sb, &log, |c| *c = new).map_err(store)?;
                        }
                        if grow > 0 {
                            self.logs
                                .add_partitions(sb, &log, vec![Value::Null; grow])
                                .map_err(store)?;
                        }
                        self.topic(ctx, cluster, id).unwrap_or_default()
                    }
                }
            }
        }))
    }

    /// A group as its committed offsets on every topic.
    fn group(&self, ctx: &RequestContext, cluster: &str, group: &str) -> Option<Value> {
        let mut topics = Map::new();
        for topic in self.topic_names(ctx) {
            let log = mcle_wire_kafka::topic_log(&topic);
            let offsets = self
                .logs
                .committed(&ctx.sandbox, &log, group)
                .unwrap_or_default();
            if offsets.is_empty() {
                continue;
            }
            let partitions: BTreeMap<String, Value> = offsets
                .into_iter()
                .map(|(p, (offset, meta))| {
                    let mut v = json!({"offset": offset.to_string()});
                    if let Some(m) = meta["metadata"].as_str().filter(|m| !m.is_empty()) {
                        v["metadata"] = json!(m);
                    }
                    (p.to_string(), v)
                })
                .collect();
            topics.insert(
                format!("{cluster}/topics/{topic}"),
                json!({ "partitions": partitions }),
            );
        }
        (!topics.is_empty())
            .then(|| json!({"name": format!("{cluster}/consumerGroups/{group}"), "topics": topics}))
    }

    /// Commits the offsets of a patch. Nothing is committed unless every one is valid.
    fn set_offsets(
        &self,
        ctx: &RequestContext,
        group: &str,
        topics: &Value,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let mut commits = Vec::new();
        for (name, metadata) in topics.as_object().into_iter().flatten() {
            let topic = name.rsplit('/').next().unwrap_or_default();
            let log = mcle_wire_kafka::topic_log(topic);
            let count = self
                .logs
                .partitions(sb, &log)
                .map_err(|_| not_found(name))?
                .len();
            for (partition, v) in metadata["partitions"].as_object().into_iter().flatten() {
                let p: u32 = partition
                    .parse()
                    .ok()
                    .filter(|p| (*p as usize) < count)
                    .ok_or_else(|| invalid(format!("Unknown partition {partition}.")))?;
                let offset = integer(&v["offset"])
                    .filter(|o| *o >= 0)
                    .ok_or_else(|| invalid("offset must be a non-negative integer."))?;
                let meta = json!({"metadata": v["metadata"]});
                commits.push((log.clone(), p, offset as u64, meta));
            }
        }
        for (log, p, offset, meta) in commits {
            self.logs
                .commit(sb, &log, group, p, offset, meta)
                .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        }
        Ok(())
    }

    pub(crate) fn group_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let verb = op.rsplit('.').next().unwrap_or_default();
        let name = name_of(op, input);
        let _guard = self.records.lock();
        if verb == "list" {
            self.records.require(sb, &name)?;
            let mut groups: Vec<String> = self
                .topic_names(ctx)
                .iter()
                .flat_map(|t| {
                    self.logs
                        .groups(sb, &mcle_wire_kafka::topic_log(t))
                        .unwrap_or_default()
                })
                .collect();
            groups.sort();
            groups.dedup();
            let items = groups
                .iter()
                .filter_map(|g| self.group(ctx, &name, g))
                .collect();
            return Ok(OpOutput::json(lists::page(input, "consumerGroups", items)?));
        }
        let (cluster, group) = split(&name);
        self.records.require(sb, cluster)?;
        let current = self
            .group(ctx, cluster, group)
            .ok_or_else(|| not_found(&name))?;
        Ok(OpOutput::json(match verb {
            "get" => current,
            "patch" => {
                if query(input, "updateMask").is_some_and(|m| m != "topics" && m != "*") {
                    return Err(invalid("Only topics can be updated."));
                }
                self.set_offsets(ctx, group, &input.body["topics"])?;
                self.group(ctx, cluster, group).unwrap_or_default()
            }
            _ => {
                for topic in self.topic_names(ctx) {
                    self.logs
                        .delete_group(sb, &mcle_wire_kafka::topic_log(&topic), group)
                        .map_err(|e| CloudError::internal(format!("{e:?}")))?;
                }
                json!({})
            }
        }))
    }
}
