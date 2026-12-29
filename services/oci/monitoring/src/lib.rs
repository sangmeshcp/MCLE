#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod metrics;

use mcle_cloud_oci::ocid::{defaults, invalid, Kind, Ocids};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub(crate) static KINDS: [Kind; 2] = [
    Kind::new("Alarm", "Alarms", "alarmId", "alarm", "ACTIVE"),
    Kind::new(
        "AlarmSuppression",
        "AlarmSuppressions",
        "alarmSuppressionId",
        "alarmsuppression",
        "ACTIVE",
    ),
];

/// Monitoring: custom metrics, MQL queries and alarms on them.
pub struct Monitoring {
    ocids: Ocids,
    telemetry: Telemetry,
    history: Store<Value>,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Monitoring {
        ocids: Ocids::new(host),
        telemetry: Telemetry::new(host),
        history: Store::new(host.state.clone(), "oci-alarm-history"),
        host: host.clone(),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    if kind.noun == "AlarmSuppression" {
        defaults(
            b,
            json!({"level": "ALARM", "description": null, "dimensions": {}}),
        );
        return Ok(());
    }
    defaults(
        b,
        json!({"resolution": "1m", "pendingDuration": "PT1M", "isNotificationsPerMetricDimensionEnabled": false, "messageFormat": "RAW", "suppression": null, "resourceGroup": null, "repeatNotificationDuration": null, "body": null, "overrides": [], "ruleName": "BASE", "notificationVersion": "1.X", "notificationTitle": null, "evaluationSlackDuration": "PT3M", "alarmSummary": null}),
    );
    Ok(())
}

impl Monitoring {
    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        match op {
            "PostMetricData" => return self.post_metric_data(ctx, &input.body),
            "SummarizeMetricsData" => return self.summarize(ctx, input),
            "ListMetrics" => return self.list_metrics(ctx, input),
            "ListAlarmsStatus" => return self.alarms_status(ctx, input),
            "GetAlarmHistory" => return self.alarm_history(ctx, input),
            _ => {}
        }
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out;
        }
        let mut input = input.clone();
        match op {
            "CreateAlarmSuppression" => {
                for field in ["displayName", "timeSuppressFrom", "timeSuppressUntil"] {
                    if input.body[field].as_str().is_none() {
                        return Err(invalid(format!("{field} is required")));
                    }
                }
                let alarm = input.body["alarmSuppressionTarget"]["alarmId"].clone();
                let alarm = self
                    .ocids
                    .get(ctx, &KINDS[0], alarm.as_str().unwrap_or_default())?;
                input.body["compartmentId"] = alarm["compartmentId"].clone();
            }
            "ListAlarmSuppressions" => {
                let items: Vec<Value> = self
                    .ocids
                    .all(ctx, &KINDS[1], input.query("compartmentId"))
                    .into_iter()
                    .filter(|s| {
                        input
                            .query("alarmId")
                            .is_none_or(|a| s["alarmSuppressionTarget"]["alarmId"] == a)
                    })
                    .collect();
                return Ok(OpOutput::json(json!({"items": items})));
            }
            "RemoveAlarmSuppression" => {
                let id = input.param("alarmId").unwrap_or_default();
                self.ocids.modify(ctx, &KINDS[0], id, |alarm| {
                    alarm["suppression"] = Value::Null;
                    Ok(())
                })?;
                return Ok(OpOutput::empty(200));
            }
            _ => {}
        }
        let input = &input;
        self.ocids
            .serve(ctx, &KINDS, op, input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("monitoring", op)))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Monitoring {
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
        self.handle(ctx, meta.name, &input)
    }
}
