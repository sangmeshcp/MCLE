//! The evaluation loop of metric alerts, their status, and action group test notifications.

use crate::evaluate::{self, Series};
use crate::notify::{self, Notice};
use crate::{held, validate, Monitor, METRIC_ALERT};
use mcle_cloud_azure::shaper::arm_id;
use mcle_cloud_azure::DEFAULT_TENANT;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId, Scope};
use serde_json::{json, Map, Value};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

const STATE: &str = "metric_alert_state";
const NOTIFICATION: &str = "action_group_notification";
const TICK: Duration = Duration::from_millis(100);

fn subscription_scope(id: &str) -> Scope {
    let part = |name: &str| {
        let mut s = id.split('/');
        s.find(|x| x.eq_ignore_ascii_case(name))?;
        s.next()
    };
    Scope::Azure {
        tenant: Uuid::parse_str(DEFAULT_TENANT).unwrap_or_default(),
        subscription: part("subscriptions")
            .and_then(|s| Uuid::parse_str(s).ok())
            .unwrap_or_default(),
        resource_group: part("resourceGroups").map(String::from),
        location: None,
    }
}

/// What one evaluation of an alert found: every condition's breaching series.
struct Outcome {
    /// `None` when there was not enough data to judge.
    fired: Option<bool>,
    /// The series of the condition that has them split by dimension, and whether each breaches.
    series: Vec<(Map<String, Value>, bool)>,
    /// For the notice: the conditions with the value each was judged on.
    conditions: Vec<Value>,
}

/// A series' dimension values, whether it breaches, and its value.
type Judged = (Map<String, Value>, bool, f64);

fn judge(c: &Value, series: &[Series]) -> (Option<bool>, Vec<Judged>) {
    let op = c["operator"].as_str().unwrap_or_default();
    let threshold = c["threshold"].as_f64().unwrap_or_default();
    let judged: Vec<_> = series
        .iter()
        .filter_map(|s| {
            let v = s.value?;
            Some((
                s.dimensions.clone(),
                evaluate::breaches(op, v, threshold),
                v,
            ))
        })
        .collect();
    let fired = (!judged.is_empty()).then(|| judged.iter().any(|(_, b, _)| *b));
    (fired, judged)
}

impl Monitor {
    fn now_ms(&self) -> i64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    fn iso(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn enabled_alerts(&self, sb: &SandboxId) -> Vec<mcle_sdk::CrudRecord> {
        let mut all = self.generic.engine().list(sb, METRIC_ALERT, "/");
        all.retain(|r| r.body["properties"]["enabled"] == true);
        all
    }

    /// Looks after `sb` while it has alerts to evaluate.
    pub(crate) fn watch(self: &Arc<Self>, sb: &SandboxId) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut running = held(&self.running);
        if running.contains(&sb.0) || self.enabled_alerts(sb).is_empty() {
            return;
        }
        running.insert(sb.0.clone());
        let generation = self.generation.load(Ordering::SeqCst);
        rt.spawn(run(Arc::downgrade(self), sb.clone(), generation));
    }

    fn component_key(&self, sb: &SandboxId, scope: &str) -> Option<String> {
        let rec = self
            .generic
            .engine()
            .get(sb, "component", &scope.to_ascii_lowercase())?;
        rec.body["properties"]["InstrumentationKey"]
            .as_str()
            .map(String::from)
    }

    fn outcome(&self, sb: &SandboxId, alert: &Value) -> Option<Outcome> {
        let p = &alert["properties"];
        let ikey = self.component_key(sb, p["scopes"][0].as_str()?)?;
        let window = p["windowSize"].as_str().and_then(validate::duration_s)? * 1000;
        let end = self.now_ms() + 1;
        let mut out = Outcome {
            fired: Some(true),
            series: Vec::new(),
            conditions: Vec::new(),
        };
        for c in p["criteria"]["allOf"].as_array()? {
            let series = evaluate::series(&self.telemetry, sb, &ikey, c, end - window, end)?;
            let (fired, judged) = judge(c, &series);
            out.fired = match (out.fired, fired) {
                (Some(a), Some(b)) => Some(a && b),
                // A condition that does not hold settles it, whatever has no data.
                (Some(false), None) | (None, Some(false)) => Some(false),
                _ => None,
            };
            for (dimensions, breaching, value) in judged {
                out.conditions.push(json!({"metricName": c["metricName"],
                    "metricNamespace": c["metricNamespace"], "operator": c["operator"],
                    "threshold": c["threshold"], "timeAggregation": c["timeAggregation"],
                    "dimensions": dimensions.iter().map(|(k, v)| json!({"name": k, "value": v}))
                        .collect::<Vec<_>>(),
                    "metricValue": value}));
                if !dimensions.is_empty() || out.series.is_empty() {
                    out.series.push((dimensions, breaching));
                }
            }
        }
        Some(out)
    }

    fn notice(&self, alert: &Value, outcome: &Outcome, fired: bool) -> Notice {
        let p = &alert["properties"];
        let name = alert["name"].as_str().unwrap_or_default();
        let id = alert["id"].as_str().unwrap_or_default();
        let condition = if fired { "Fired" } else { "Resolved" };
        let severity = format!("Sev{}", p["severity"].as_u64().unwrap_or(3));
        let now = self.iso();
        let context = json!({"conditionType": "SingleResourceMultipleMetricCriteria",
            "condition": {"windowSize": p["windowSize"], "allOf": outcome.conditions}});
        let mut essentials = json!({"alertId": id, "alertRule": name, "severity": severity,
            "signalType": "Metric", "monitorCondition": condition,
            "monitoringService": "Platform", "alertTargetIDs": p["scopes"],
            "description": p["description"], "essentialsVersion": "1.0",
            "alertContextVersion": "1.0"});
        essentials[if fired {
            "firedDateTime"
        } else {
            "resolvedDateTime"
        }] = json!(now);
        Notice {
            subject: format!("Azure Monitor alert '{name}' {}", condition.to_lowercase()),
            text: format!(
                "Alert rule: {name}\nSeverity: {severity}\nState: {condition}\nTarget: {}\nTime: {now}\n",
                p["scopes"][0].as_str().unwrap_or_default()
            ),
            common: json!({"schemaId": "azureMonitorCommonAlertSchema",
                "data": {"essentials": essentials, "alertContext": context}}),
            plain: json!({"schemaId": "AzureMonitorMetricAlert", "data": {"version": "2.0",
                "status": if fired { "Activated" } else { "Deactivated" },
                "context": {"timestamp": now, "id": id, "name": name,
                    "description": p["description"], "severity": p["severity"],
                    "resourceId": p["scopes"][0], "condition": context["condition"]}}}),
        }
    }

    fn notify(&self, sb: &SandboxId, alert: &Value, notice: &Notice) {
        let scope = subscription_scope(alert["id"].as_str().unwrap_or_default());
        for action in alert["properties"]["actions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(group) = action["actionGroupId"].as_str().and_then(|id| {
                self.generic
                    .engine()
                    .get(sb, "action_group", &id.to_ascii_lowercase())
            }) else {
                continue;
            };
            if group.body["properties"]["enabled"] != true {
                continue;
            }
            let deliveries = notify::deliveries(&group.body["properties"], notice);
            self.sender.send(sb, &scope, &deliveries);
        }
    }

    /// Evaluates the alerts whose time has come.
    fn evaluate_due(&self, sb: &SandboxId) {
        let _turn = held(&self.turn);
        let engine = self.generic.engine();
        let now = self.now_ms();
        for alert in self.enabled_alerts(sb) {
            let key = format!("{}/state", alert.id);
            let previous = engine.get(sb, STATE, &key);
            let p = &alert.body["properties"];
            let frequency = p["evaluationFrequency"]
                .as_str()
                .and_then(validate::duration_s)
                .unwrap_or(60)
                * 1000;
            let old = previous.as_ref().map(|r| &r.body);
            // A new alert is first evaluated one period after it was written.
            let last = old
                .and_then(|b| b["evaluated"].as_i64())
                .unwrap_or((alert.updated.unix_timestamp_nanos() / 1_000_000) as i64);
            if now - last < frequency {
                continue;
            }
            let was = old.is_some_and(|b| b["fired"] == true);
            let mut state = old.cloned().unwrap_or_else(|| json!({"fired": false}));
            state["evaluated"] = json!(now);
            if let Some(outcome) = self.outcome(sb, &alert.body) {
                if let Some(fired) = outcome.fired {
                    state["fired"] = json!(fired);
                    state["judged"] = json!(self.iso());
                    state["series"] = outcome
                        .series
                        .iter()
                        .map(|(d, b)| json!({"dimensions": d, "breaching": b}))
                        .collect();
                    // A stateless rule notifies each time it finds the conditions met.
                    let stateless = p["autoMitigate"] == false;
                    if fired && (!was || stateless) {
                        self.notify(sb, &alert.body, &self.notice(&alert.body, &outcome, true));
                    } else if !fired && was && !stateless {
                        self.notify(sb, &alert.body, &self.notice(&alert.body, &outcome, false));
                    }
                }
            }
            let written = match previous {
                Some(rec) => engine.replace(sb, rec, state).map(drop),
                None => engine
                    .create(
                        sb,
                        STATE,
                        &CrudTarget {
                            id: key,
                            name: "state".into(),
                            parent: format!("{}/", alert.id),
                        },
                        state,
                    )
                    .map(drop),
            };
            // A failed write is retried by the next tick.
            let _ = written;
        }
    }

    pub(crate) fn status(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let path = arm_id(&input.path);
        let lower = path.to_ascii_lowercase();
        let at = lower
            .rfind("/status")
            .ok_or_else(|| CloudError::invalid("bad path"))?;
        let (alert_id, wanted) = (&path[..at], path[at + "/status".len()..].trim_matches('/'));
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let alert = engine
            .get(sb, METRIC_ALERT, &alert_id.to_ascii_lowercase())
            .ok_or_else(|| {
                CloudError::not_found(format!(
                    "The Resource 'Microsoft.Insights/metricAlerts/{}' was not found.",
                    alert_id.rsplit('/').next().unwrap_or_default()
                ))
                .with_code("ResourceNotFound")
            })?;
        let state = engine.get(sb, STATE, &format!("{}/state", alert.id));
        let mut value = Vec::new();
        if let Some(state) = state.filter(|s| s.body["judged"].is_string()) {
            for series in state.body["series"].as_array().into_iter().flatten() {
                let dimensions = &series["dimensions"];
                // The name of a series: its dimension values, or `default` when it has none.
                let name = dimensions
                    .as_object()
                    .filter(|d| !d.is_empty())
                    .map_or_else(
                        || "default".to_string(),
                        |d| {
                            d.values()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(",")
                        },
                    );
                if !wanted.is_empty() && !wanted.eq_ignore_ascii_case(&name) {
                    continue;
                }
                let unhealthy = state.body["fired"] == true && series["breaching"] == true;
                value.push(json!({
                    "name": name,
                    "id": format!("{}/status/{name}", alert.body["id"].as_str().unwrap_or_default()),
                    "type": "Microsoft.Insights/metricAlerts/status",
                    "properties": {"dimensions": dimensions,
                        "status": if unhealthy { "Unhealthy" } else { "Healthy" },
                        "timestamp": state.body["judged"]},
                }));
            }
        }
        Ok(OpOutput::json(json!({ "value": value })))
    }

    fn action_group(&self, ctx: &RequestContext, path: &str) -> Result<String, CloudError> {
        let (group, _) = path.rsplit_once('/').unwrap_or((path, ""));
        match self
            .generic
            .engine()
            .get(&ctx.sandbox, "action_group", &group.to_ascii_lowercase())
        {
            Some(r) => Ok(r.body["id"].as_str().unwrap_or(group).to_string()),
            None => Err(CloudError::not_found(format!(
                "The Resource 'Microsoft.Insights/actionGroups/{}' was not found.",
                group.rsplit('/').next().unwrap_or_default()
            ))
            .with_code("ResourceNotFound")),
        }
    }

    pub(crate) async fn test_notifications(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let group = self.action_group(ctx, &arm_id(&input.path))?;
        let b = &input.body;
        let alert_type = b["alertType"]
            .as_str()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                CloudError::invalid("'alertType' is required").with_code("BadRequest")
            })?;
        validate::action_groups(&json!({"location": "global", "properties": {
            "groupShortName": "test", "enabled": true,
            "emailReceivers": b["emailReceivers"], "smsReceivers": b["smsReceivers"],
            "webhookReceivers": b["webhookReceivers"], "logicAppReceivers": b["logicAppReceivers"],
            "azureFunctionReceivers": b["azureFunctionReceivers"],
            "automationRunbookReceivers": b["automationRunbookReceivers"],
            "voiceReceivers": b["voiceReceivers"]}}))?;
        let now = self.iso();
        let essentials = json!({"alertRule": "Test notification", "severity": "Sev3",
            "signalType": "Metric", "monitorCondition": "Fired", "firedDateTime": now,
            "essentialsVersion": "1.0"});
        let notice = Notice {
            subject: "Azure Monitor test notification".into(),
            text: format!("A test of the action group {group} (alert type {alert_type}).\n"),
            common: json!({"schemaId": "azureMonitorCommonAlertSchema",
                "data": {"essentials": essentials, "alertContext": {}}}),
            plain: json!({"schemaId": "AzureMonitorMetricAlert", "data": {"version": "2.0",
                "status": "Activated", "context": {"timestamp": now, "name": "Test notification"}}}),
        };
        let deliveries = notify::deliveries(b, &notice);
        if deliveries.is_empty() {
            return Err(CloudError::invalid("no receiver to notify").with_code("BadRequest"));
        }
        let details = self
            .sender
            .test(&ctx.sandbox, &subscription_scope(&group), deliveries, &now)
            .await;
        let id = self.host.ids.uuid().to_string();
        let key = format!("{group}/notifications/{id}").to_ascii_lowercase();
        let record = json!({"context": {"notificationSource": "Microsoft.Insights/TestNotification",
                "contextStartTime": now},
            "state": "Complete", "createdTime": now, "completedTime": self.iso(),
            "actionDetails": details});
        self.generic.engine().create(
            &ctx.sandbox,
            NOTIFICATION,
            &CrudTarget {
                id: key,
                name: id.clone(),
                parent: format!("{}/", group.to_ascii_lowercase()),
            },
            record,
        )?;
        let version = input.query("api-version").unwrap_or("2023-01-01");
        let location = format!(
            "{}{group}/notificationStatus/{id}?api-version={version}",
            ctx.public_base_url.trim_end_matches('/')
        );
        let mut out = OpOutput::empty(202);
        out.headers.push(("location".into(), location));
        Ok(out)
    }

    pub(crate) fn notification_status(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let path = arm_id(&input.path);
        let id = path.rsplit('/').next().unwrap_or_default();
        let group = path
            .to_ascii_lowercase()
            .rfind("/notificationstatus/")
            .map(|at| path[..at].to_ascii_lowercase())
            .unwrap_or_default();
        self.generic
            .engine()
            .get(
                &ctx.sandbox,
                NOTIFICATION,
                &format!("{group}/notifications/{}", id.to_ascii_lowercase()),
            )
            .map(|r| OpOutput::json(r.body))
            .ok_or_else(|| {
                CloudError::not_found(format!("The notification '{id}' was not found."))
                    .with_code("ResourceNotFound")
            })
    }
}

async fn run(me: Weak<Monitor>, sb: SandboxId, generation: u64) {
    loop {
        tokio::time::sleep(TICK).await;
        let Some(m) = me.upgrade() else { return };
        if m.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        m.evaluate_due(&sb);
        let mut running = held(&m.running);
        if m.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        if m.enabled_alerts(&sb).is_empty() {
            running.remove(&sb.0);
            return;
        }
    }
}
