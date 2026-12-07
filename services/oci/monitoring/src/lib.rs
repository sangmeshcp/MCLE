#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod metrics;

use mcle_cloud_oci::ocid::{defaults, Kind, Ocids};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub(crate) static KINDS: [Kind; 1] = [Kind::new("Alarm", "Alarms", "alarmId", "alarm", "ACTIVE")];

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

fn fill(_kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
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
        self.ocids
            .serve(ctx, &KINDS, op, input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("monitoring", op)))
    }
}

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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.handle(ctx, meta.name, &input)
    }
}
