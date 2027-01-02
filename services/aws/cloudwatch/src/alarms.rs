use crate::metrics::{dims, invalid, iso, metric_id, ts_ms};
use crate::{err, num, parent, CloudWatch, ALARM};
use mcle_engine_pubsub::relay;
use mcle_engine_telemetry::{Comparison, MetricId, Missing, Rule, State};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::{error::ErrorKind, CloudError, RequestContext, Scope};
use serde_json::{json, Value};

pub(crate) const HISTORY_KEEP: usize = 100;

fn state_name(s: State) -> &'static str {
    match s {
        State::Ok => "OK",
        State::Alarm => "ALARM",
        State::InsufficientData => "INSUFFICIENT_DATA",
    }
}

fn rule(a: &Value) -> Option<Rule> {
    let comparison = match a["ComparisonOperator"].as_str()? {
        "GreaterThanThreshold" => Comparison::GreaterThan,
        "GreaterThanOrEqualToThreshold" => Comparison::GreaterOrEqual,
        "LessThanThreshold" => Comparison::LessThan,
        "LessThanOrEqualToThreshold" => Comparison::LessOrEqual,
        _ => return None,
    };
    let statistic = a["Statistic"]
        .as_str()
        .or(a["ExtendedStatistic"].as_str())?
        .to_string();
    let periods = num(&a["EvaluationPeriods"]).unwrap_or(1.0).max(1.0) as usize;
    Some(Rule {
        statistic,
        period_s: num(&a["Period"]).unwrap_or(60.0) as i64,
        evaluation_periods: periods,
        datapoints_to_alarm: num(&a["DatapointsToAlarm"]).map_or(periods, |d| d as usize),
        threshold: num(&a["Threshold"])?,
        comparison,
        missing: match a["TreatMissingData"].as_str() {
            Some("ignore") => Missing::Ignore,
            Some("breaching") => Missing::Breaching,
            Some("notBreaching") => Missing::NotBreaching,
            _ => Missing::Missing,
        },
    })
}

pub(crate) fn metric_of(ctx: &RequestContext, a: &Value) -> Option<MetricId> {
    let ns = a["Namespace"].as_str()?;
    a["MetricName"].as_str()?;
    Some(metric_id(ctx, ns, a))
}

impl CloudWatch {
    pub(crate) fn alarms(&self, ctx: &RequestContext) -> Vec<CrudRecord> {
        self.generic
            .engine()
            .list(&ctx.sandbox, ALARM, &parent(ctx))
    }

    /// Re-evaluates the alarms on metrics `keep` accepts.
    pub(crate) fn evaluate_alarms(
        &self,
        ctx: &RequestContext,
        keep: &dyn Fn(&MetricId) -> bool,
    ) -> Result<(), CloudError> {
        let now = self.telemetry.now_ms();
        for rec in self.alarms(ctx) {
            let a = &rec.body;
            let (Some(id), Some(r)) = (metric_of(ctx, a), rule(a)) else {
                continue;
            };
            if !keep(&id) || num(&a["_ManualUntil"]).is_some_and(|t| (t as i64) > now) {
                continue;
            }
            let ev = self.telemetry.evaluate(&ctx.sandbox, &id, &r);
            let Some(state) = ev.state else { continue };
            let data = json!({
                "version": "1.0",
                "queryDate": iso(now),
                "statistic": r.statistic,
                "period": r.period_s,
                "recentDatapoints": ev.values.iter().flatten().collect::<Vec<_>>(),
                "threshold": r.threshold,
                "evaluatedDatapoints": ev.values.iter().flatten().map(|v| json!({"value": v})).collect::<Vec<_>>(),
            });
            self.transition(ctx, rec.clone(), state_name(state), &ev.reason, Some(data))?;
        }
        self.evaluate_composites(ctx)
    }

    /// Moves an alarm to `state`, recording history and running its actions.
    pub(crate) fn transition(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        state: &str,
        reason: &str,
        data: Option<Value>,
    ) -> Result<(), CloudError> {
        let old = rec.body["StateValue"]
            .as_str()
            .unwrap_or("INSUFFICIENT_DATA")
            .to_string();
        if old == state {
            return Ok(());
        }
        let now = iso(self.telemetry.now_ms());
        let name = rec.name.clone();
        let mut body = rec.body.clone();
        let old_reason = body["StateReason"].clone();
        body["StateValue"] = json!(state);
        body["StateReason"] = json!(reason);
        match &data {
            Some(d) => body["StateReasonData"] = json!(d.to_string()),
            None => {
                body.as_object_mut().map(|o| o.remove("StateReasonData"));
            }
        }
        body["StateUpdatedTimestamp"] = json!(now);
        body["StateTransitionedTimestamp"] = json!(now);
        self.generic
            .engine()
            .replace(&ctx.sandbox, rec, body.clone())?;
        let history = json!({
            "version": "1.0",
            "oldState": {"stateValue": old, "stateReason": old_reason},
            "newState": {"stateValue": state, "stateReason": reason, "stateReasonData": data},
        });
        self.record(
            ctx,
            &name,
            "StateUpdate",
            &format!("Alarm updated from {old} to {state}"),
            history,
        )?;
        if body["ActionsEnabled"] == false || body["ActionsEnabled"] == "false" {
            return Ok(());
        }
        let field = match state {
            "ALARM" => "AlarmActions",
            "OK" => "OKActions",
            _ => "InsufficientDataActions",
        };
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        for arn in body[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let p: Vec<&str> = arn.split(':').collect();
            if p.len() < 6 || p[2] != "sns" {
                continue;
            }
            let message = json!({
                "AlarmName": name,
                "AlarmDescription": body.get("AlarmDescription"),
                "AWSAccountId": account,
                "AlarmConfigurationUpdatedTimestamp": body.get("AlarmConfigurationUpdatedTimestamp"),
                "NewStateValue": state,
                "NewStateReason": reason,
                "StateChangeTime": now,
                "Region": region,
                "AlarmArn": body.get("AlarmArn"),
                "OldStateValue": old,
                "Trigger": {
                    "MetricName": body.get("MetricName"),
                    "Namespace": body.get("Namespace"),
                    "Statistic": body.get("Statistic"),
                    "Dimensions": body.get("Dimensions"),
                    "Period": body.get("Period"),
                    "EvaluationPeriods": body.get("EvaluationPeriods"),
                    "ComparisonOperator": body.get("ComparisonOperator"),
                    "Threshold": body.get("Threshold"),
                    "TreatMissingData": body.get("TreatMissingData"),
                },
            });
            let scope = Scope::Aws {
                account: p[4].to_string(),
                region: p[3].to_string(),
            };
            relay::send(
                &self.host,
                ctx,
                &scope,
                "aws:sns:Publish",
                arn,
                json!({"TopicArn": arn, "Message": message.to_string(),
                       "Subject": format!("{state}: \"{name}\" in {region}")}),
            );
            self.record(
                ctx,
                &name,
                "Action",
                &format!("Successfully executed action {arn}"),
                json!({"actionState": "Succeeded", "notificationResource": arn, "stateUpdateTimestamp": now}),
            )?;
        }
        Ok(())
    }

    fn record(
        &self,
        ctx: &RequestContext,
        alarm: &str,
        ty: &str,
        summary: &str,
        data: Value,
    ) -> Result<(), CloudError> {
        let key = format!("{}/{alarm}", parent(ctx));
        let composite = self
            .generic
            .engine()
            .get(&ctx.sandbox, ALARM, &key)
            .is_some_and(|r| !r.body["AlarmRule"].is_null());
        let alarm_type = if composite {
            "CompositeAlarm"
        } else {
            "MetricAlarm"
        };
        let mut items: Vec<Value> = self.history.get(&ctx.sandbox, &key).unwrap_or_default();
        items.push(json!({
            "AlarmName": alarm,
            "AlarmType": alarm_type,
            "Timestamp": iso(self.telemetry.now_ms()),
            "HistoryItemType": ty,
            "HistorySummary": summary,
            "HistoryData": data.to_string(),
        }));
        if items.len() > HISTORY_KEEP {
            items.drain(..items.len() - HISTORY_KEEP);
        }
        self.history.put(&ctx.sandbox, &key, &items)
    }

    pub(crate) fn alarm_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Option<Vec<CrudRecord>>, CloudError> {
        let get = |name: &str| {
            self.generic
                .engine()
                .get(&ctx.sandbox, ALARM, &format!("{}/{name}", parent(ctx)))
        };
        match op {
            "SetAlarmState" => {
                let name = b["AlarmName"].as_str().unwrap_or_default();
                let rec = get(name).ok_or_else(|| {
                    err(
                        ErrorKind::NotFound,
                        "ResourceNotFound",
                        format!("Alarm {name} not found"),
                    )
                })?;
                let state = b["StateValue"].as_str().unwrap_or_default();
                if !["OK", "ALARM", "INSUFFICIENT_DATA"].contains(&state) {
                    return Err(invalid(format!(
                        "The value {state} for parameter StateValue is invalid."
                    )));
                }
                let data = match b.get("StateReasonData").and_then(Value::as_str) {
                    Some(d) => Some(
                        serde_json::from_str(d)
                            .map_err(|_| invalid("StateReasonData must be JSON."))?,
                    ),
                    None => None,
                };
                let period = num(&rec.body["Period"]).unwrap_or(60.0) * 1000.0;
                let mut rec = rec;
                rec.body["_ManualUntil"] = json!(self.telemetry.now_ms() as f64 + period);
                let rec = self
                    .generic
                    .engine()
                    .replace(&ctx.sandbox, rec.clone(), rec.body)?;
                self.transition(
                    ctx,
                    rec,
                    state,
                    b["StateReason"].as_str().unwrap_or_default(),
                    data,
                )?;
                self.evaluate_composites(ctx)?;
                Ok(None)
            }
            "EnableAlarmActions" | "DisableAlarmActions" => {
                for n in b["AlarmNames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if let Some(mut rec) = get(n) {
                        rec.body["ActionsEnabled"] = json!(op == "EnableAlarmActions");
                        let body = rec.body.clone();
                        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                    }
                }
                Ok(None)
            }
            "DescribeAlarmsForMetric" => {
                self.evaluate_alarms(ctx, &|_| true)?;
                let want = dims(b);
                let recs = self
                    .alarms(ctx)
                    .into_iter()
                    .filter(|r| {
                        let a = &r.body;
                        let eq =
                            |k: &str| b.get(k).is_none_or(|v| v.is_null() || a.get(k) == Some(v));
                        a["MetricName"] == b["MetricName"]
                            && a["Namespace"] == b["Namespace"]
                            && eq("Statistic")
                            && eq("ExtendedStatistic")
                            && eq("Unit")
                            && b.get("Period")
                                .and_then(num)
                                .is_none_or(|p| num(&a["Period"]) == Some(p))
                            && dims(a) == want
                    })
                    .collect();
                Ok(Some(recs))
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn alarm_history(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let prefix = format!("{}/", parent(ctx));
        let name = b.get("AlarmName").and_then(Value::as_str);
        let ty = b.get("HistoryItemType").and_then(Value::as_str);
        let start = ts_ms(&b["StartDate"]);
        let end = ts_ms(&b["EndDate"]);
        let mut items: Vec<Value> = self
            .history
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .filter(|(k, _)| name.is_none_or(|n| k.strip_prefix(&prefix) == Some(n)))
            .flat_map(|(_, v)| v)
            .filter(|i| ty.is_none_or(|t| i["HistoryItemType"] == t))
            .filter(|i| {
                let t = ts_ms(&i["Timestamp"]).unwrap_or_default();
                start.is_none_or(|s| t >= s) && end.is_none_or(|e| t <= e)
            })
            .collect();
        items.sort_by_key(|i| ts_ms(&i["Timestamp"]).unwrap_or_default());
        if b["ScanBy"] != "TimestampAscending" {
            items.reverse();
        }
        let at = match b.get("NextToken").and_then(Value::as_str) {
            Some(t) if !t.is_empty() => t.parse().map_err(|_| invalid("Invalid NextToken."))?,
            _ => 0usize,
        };
        let n = num(&b["MaxRecords"]).map_or(50, |n| n.clamp(1.0, 100.0) as usize);
        let page: Vec<Value> = items.iter().skip(at).take(n).cloned().collect();
        let mut out = json!({ "AlarmHistoryItems": page });
        if at + n < items.len() {
            out["NextToken"] = json!((at + n).to_string());
        }
        Ok(out)
    }
}
