//! What a written entry does besides being stored: project exclusions keep it out, and the
//! project's sinks send it to Pub/Sub, Cloud Storage or BigQuery.

use crate::config::{EXCLUSION, SINK};
use crate::{filter, Logging};
use base64::Engine as _;
use mcle_engine_pubsub::relay;
use mcle_sdk::RequestContext;
use serde_json::{json, Value};

/// Whether `entry` matches an exclusion in the list.
fn excluded<'a>(exclusions: impl Iterator<Item = &'a Value>, entry: &Value) -> bool {
    exclusions.filter(|x| x["disabled"] != true).any(|x| {
        filter::parse(x["filter"].as_str().unwrap_or_default())
            .is_ok_and(|f| filter::matches(&f, entry))
    })
}

impl Logging {
    /// Whether the project's exclusions keep `entry` out of its logs.
    pub(crate) fn dropped(&self, ctx: &RequestContext, project: &str, entry: &Value) -> bool {
        let all = self.records(ctx, EXCLUSION, &format!("projects/{project}/exclusions/"));
        excluded(all.iter().map(|r| &r.body), entry)
    }

    pub(crate) fn export(&self, ctx: &RequestContext, project: &str, log: &str, entry: &Value) {
        for sink in self.records(ctx, SINK, &format!("projects/{project}/sinks/")) {
            let s = &sink.body;
            if s["disabled"] == true {
                continue;
            }
            let selected = filter::parse(s["filter"].as_str().unwrap_or_default())
                .is_ok_and(|f| filter::matches(&f, entry));
            if !selected || excluded(s["exclusions"].as_array().into_iter().flatten(), entry) {
                continue;
            }
            let destination = s["destination"].as_str().unwrap_or_default();
            let (kind, target, input) = if let Some(topic) =
                destination.strip_prefix("pubsub.googleapis.com/")
            {
                let data = base64::engine::general_purpose::STANDARD.encode(entry.to_string());
                let attributes = json!({"logging.googleapis.com/timestamp": entry["timestamp"]});
                let message = json!({"data": data, "attributes": attributes});
                let input = json!({"topic": topic, "message": message});
                ("gcp:pubsub:Publish", topic, input)
            } else if let Some(bucket) = destination.strip_prefix("storage.googleapis.com/") {
                let time = entry["timestamp"].as_str().unwrap_or_default();
                // `log/YYYY/MM/DD/HH:00:00_HH:59:59_S0.json`, one object per log and hour.
                let day = time.get(..10).unwrap_or_default().replace('-', "/");
                let hour = time.get(11..13).unwrap_or("00");
                let object = format!("{log}/{day}/{hour}:00:00_{hour}:59:59_S0.json");
                let input = json!({"bucket": bucket, "object": object, "line": entry.to_string()});
                ("gcp:storage:AppendLog", bucket, input)
            } else if let Some(dataset) = destination.strip_prefix("bigquery.googleapis.com/") {
                let day = entry["timestamp"]
                    .as_str()
                    .and_then(|t| t.get(..10))
                    .unwrap_or_default()
                    .replace('-', "");
                let log: String = log
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                let partitioned = s["bigqueryOptions"]["usePartitionedTables"] == true;
                let table = if partitioned {
                    log
                } else {
                    format!("{log}_{day}")
                };
                let input = json!({"dataset": dataset, "table": table, "entry": entry});
                ("gcp:bigquery:InsertLog", dataset, input)
            } else {
                // A log bucket: the entry is already in the project's logs.
                continue;
            };
            relay::send(&self.host, ctx, &ctx.scope, kind, target, input);
        }
    }
}
