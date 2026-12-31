#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{invalid, Kind, Ocids};
use mcle_engine_telemetry::{NewEvent, Telemetry, SCOPE};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// The logs that Logging management creates; entries are kept per log on the telemetry engine.
static LOG: Kind = Kind::new("Log", "Logs", "logId", "log", "ACTIVE");

/// Custom log entries pushed with PutLogs, searchable with Logging Search.
pub struct LoggingIngestion {
    ocids: Ocids,
    telemetry: Telemetry,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(LoggingIngestion {
        ocids: Ocids::new(host),
        telemetry: Telemetry::new(host),
    })
}

fn time_ms(s: &str) -> Option<i64> {
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}

fn iso(ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .map(mcle_cloud_oci::ts)
        .unwrap_or_default()
}

impl LoggingIngestion {
    fn put_logs(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let log_id = input.param("logId").unwrap_or_default();
        let log = self.ocids.get(ctx, &LOG, log_id).map_err(|_| {
            CloudError::new(
                mcle_sdk::error::ErrorKind::NotFound,
                format!("Log {log_id} not found or not authorized."),
            )
            .with_code("NotAuthorizedOrNotFound")
        })?;
        let b = &input.body;
        if b["specversion"].as_str().is_some_and(|v| v != "1.0") {
            return Err(invalid("specversion must be 1.0."));
        }
        let batches = b["logEntryBatches"]
            .as_array()
            .filter(|x| !x.is_empty())
            .ok_or_else(|| invalid("logEntryBatches must not be empty."))?;
        let compartment = log["compartmentId"].as_str().unwrap_or_default();
        let group_id = log["logGroupId"].as_str().unwrap_or_default();
        let group = format!("{compartment}/{group_id}{SCOPE}{log_id}");
        let tenancy = match &ctx.scope {
            mcle_sdk::Scope::Oci { tenancy, .. } => tenancy.clone(),
            _ => String::new(),
        };
        let now = self.telemetry.now_ms();
        for batch in batches {
            let source = batch["source"]
                .as_str()
                .ok_or_else(|| invalid("Each log entry batch needs a source."))?;
            let kind = batch["type"]
                .as_str()
                .ok_or_else(|| invalid("Each log entry batch needs a type."))?;
            let default_ms = batch["defaultlogentrytime"]
                .as_str()
                .and_then(time_ms)
                .unwrap_or(now);
            let mut events = vec![];
            for e in batch["entries"].as_array().into_iter().flatten() {
                let raw = e["data"]
                    .as_str()
                    .ok_or_else(|| invalid("Each log entry needs data."))?;
                let id = e["id"]
                    .as_str()
                    .ok_or_else(|| invalid("Each log entry needs an id."))?;
                let t = e["time"].as_str().and_then(time_ms).unwrap_or(default_ms);
                let data = match serde_json::from_str::<Value>(raw) {
                    Ok(v @ Value::Object(_)) => v,
                    _ => json!({ "message": raw }),
                };
                let content = json!({
                    "data": data,
                    "id": id,
                    "oracle": {
                        "compartmentid": compartment,
                        "ingestedtime": iso(now),
                        "loggroupid": group_id,
                        "logid": log_id,
                        "tenantid": tenancy,
                    },
                    "source": source,
                    "specversion": "1.0",
                    "subject": batch["subject"],
                    "time": iso(t),
                    "type": kind,
                });
                events.push(NewEvent {
                    time_ms: t,
                    message: raw.to_string(),
                    fields: content,
                });
            }
            self.telemetry
                .append(&ctx.sandbox, &group, source, events, true)
                .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        }
        Ok(OpOutput::empty(200))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for LoggingIngestion {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        match meta.name {
            "PutLogs" => self.put_logs(ctx, &input),
            other => Err(CloudError::not_implemented("loggingingestion", other)),
        }
    }
}
