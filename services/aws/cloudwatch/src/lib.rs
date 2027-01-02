#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod alarms;
mod composite;
mod dashboards;
mod metrics;

use mcle_cloud_aws::shaper::filter_list;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::crud::CrudResult;
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, CrudShaper, CrudVerb, Host, OpId, OpInput, OpMeta,
    OpOutput, RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const ALARM: &str = "alarm";

/// Metric alarms are generic CRUD records evaluated against the telemetry engine's series
/// whenever data arrives or alarms are read; metric data lives in the engine.
pub struct CloudWatch {
    generic: GenericCrudFacade,
    shaper: Arc<dyn CrudShaper>,
    telemetry: Telemetry,
    history: Store<Vec<Value>>,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(CloudWatch {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper.clone(),
        ),
        shaper,
        telemetry: Telemetry::new(host),
        history: Store::new(host.state.clone(), "cloudwatch-alarm-history"),
        host: host.clone(),
    })
}

pub(crate) fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code).with_status(400)
}

/// A number, or a numeric string as query clients send.
pub(crate) fn num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

const FLOATS: &[&str] = &[
    "Value",
    "Values",
    "Sum",
    "Average",
    "Minimum",
    "Maximum",
    "SampleCount",
    "Threshold",
];
const TIMES: &[&str] = &[
    "Timestamp",
    "Timestamps",
    "LastModified",
    "StateUpdatedTimestamp",
    "StateTransitionedTimestamp",
    "AlarmConfigurationUpdatedTimestamp",
];

/// JSON for query and JSON clients; CBOR clients need timestamps and doubles typed.
fn respond(ctx: &RequestContext, v: Value) -> OpOutput {
    if ctx.protocol == "awsQuery" {
        let style = mcle_cloud_aws::xml::Style {
            default_item: "member",
            hint: &|h: &str| (h == "xml.map.ExtendedStatistics").then_some("1"),
            rename: mcle_cloud_aws::xml::same,
            wire: false,
        };
        return mcle_cloud_aws::query::render_with(
            &ctx.op,
            "http://monitoring.amazonaws.com/doc/2010-08-01/",
            &ctx.request_id,
            &v,
            &style,
        );
    }
    if ctx.protocol != "rpcv2Cbor" {
        return OpOutput::json(v);
    }
    mcle_cloud_aws::cbor::output(200, &v, &|h: &str| {
        let (kind, member) = h.rsplit_once('.').unwrap_or_default();
        let percentile =
            member.len() > 1 && member.starts_with('p') && member[1..].parse::<f64>().is_ok();
        let hit = match kind {
            "cbor.time" => TIMES.contains(&member),
            "cbor.float" => FLOATS.contains(&member) || percentile,
            _ => false,
        };
        hit.then_some("1")
    })
}

fn parent(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, region } => format!("{account}/{region}"),
        _ => "000000000000/us-east-1".into(),
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for CloudWatch {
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
        let res = gen::CRUD_RESOURCES
            .first()
            .ok_or_else(|| CloudError::internal("undeclared resource"))?;
        let names: Vec<String> = input.body["AlarmNames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        let b = &input.body;
        match meta.name {
            "PutMetricData" | "GetMetricStatistics" | "GetMetricData" | "ListMetrics" => {
                self.metrics(ctx, meta.name, b).map(|v| respond(ctx, v))
            }
            "PutDashboard" | "GetDashboard" | "ListDashboards" | "DeleteDashboards" => self
                .dashboard_op(ctx, meta.name, b)
                .map(|v| respond(ctx, v)),
            "DescribeAlarmHistory" => self.alarm_history(ctx, b).map(|v| respond(ctx, v)),
            "SetAlarmState"
            | "EnableAlarmActions"
            | "DisableAlarmActions"
            | "DescribeAlarmsForMetric" => match self.alarm_op(ctx, meta.name, b)? {
                Some(recs) => self
                    .shaper
                    .render(ctx, res, CrudVerb::List, CrudResult::Many(&recs)),
                None => Ok(respond(ctx, json!({}))),
            },
            "PutCompositeAlarm" => {
                self.put_composite(ctx, b)?;
                Ok(respond(ctx, json!({})))
            }
            "PutMetricAlarm" => {
                if self
                    .generic
                    .engine()
                    .get(
                        &ctx.sandbox,
                        ALARM,
                        &format!(
                            "{}/{}",
                            parent(ctx),
                            b["AlarmName"].as_str().unwrap_or_default()
                        ),
                    )
                    .is_some_and(|r| !r.body["AlarmRule"].is_null())
                {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "ValidationError",
                        "A composite alarm has this name.",
                    ));
                }
                let name = b["AlarmName"].as_str().unwrap_or_default().to_string();
                let out = self.generic.serve_now(ctx, meta, input)?;
                if let Some(id) = self
                    .generic
                    .engine()
                    .get(&ctx.sandbox, ALARM, &format!("{}/{name}", parent(ctx)))
                    .and_then(|r| alarms::metric_of(ctx, &r.body))
                {
                    self.evaluate_alarms(ctx, &|m| *m == id)?;
                }
                Ok(out)
            }
            "DescribeAlarms" => {
                self.evaluate_alarms(ctx, &|_| true)?;
                let composites = b["AlarmTypes"]
                    .as_array()
                    .is_some_and(|t| t.contains(&json!("CompositeAlarm")));
                if composites
                    || !b["ChildrenOfAlarmName"].is_null()
                    || !b["ParentsOfAlarmName"].is_null()
                {
                    return self
                        .describe_with_composites(ctx, b)
                        .map(|v| respond(ctx, v));
                }
                let state = b.get("StateValue").and_then(Value::as_str);
                let prefix = b
                    .get("AlarmNamePrefix")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let action = b.get("ActionPrefix").and_then(Value::as_str);
                let types = &input.body["AlarmTypes"];
                let metric = types
                    .as_array()
                    .is_none_or(|t| t.contains(&json!("MetricAlarm")));
                let recs = if metric {
                    self.generic
                        .engine()
                        .list(&ctx.sandbox, res.type_name, &parent(ctx))
                } else {
                    vec![]
                };
                let fields = input.body.as_object().cloned().unwrap_or_default();
                let mut recs = filter_list(res, meta.name, &fields, recs)?;
                recs.retain(|r| r.body["AlarmRule"].is_null());
                recs.retain(|r| {
                    let actions = ["AlarmActions", "OKActions", "InsufficientDataActions"];
                    r.name.starts_with(prefix)
                        && state.is_none_or(|s| r.body["StateValue"] == s)
                        && action.is_none_or(|p| {
                            actions.iter().any(|f| {
                                r.body[*f]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .any(|a| a.as_str().is_some_and(|a| a.starts_with(p)))
                            })
                        })
                });
                recs.sort_by(|a, b| a.name.cmp(&b.name));
                self.shaper
                    .render(ctx, res, CrudVerb::List, CrudResult::Many(&recs))
            }
            // Unknown names are ignored, as in AWS.
            "DeleteAlarms" => {
                for name in names {
                    let id = format!("{}/{name}", parent(ctx));
                    self.generic
                        .engine()
                        .delete(&ctx.sandbox, res.type_name, &id);
                }
                Ok(OpOutput::json(json!({})))
            }
            _ => self.generic.serve_now(ctx, meta, input),
        }
    }
}
