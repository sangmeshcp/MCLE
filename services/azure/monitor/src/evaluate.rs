//! Metric values of an Application Insights component, and whether a condition holds on them.

use mcle_cloud_azure::monitor::group;
use mcle_engine_telemetry::{Range, Telemetry};
use mcle_sdk::SandboxId;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const COMPONENT_NAMESPACE: &str = "microsoft.insights/components";
const CUSTOM_NAMESPACE: &str = "azure.applicationinsights";

/// The table a standard metric counts, whether only failures, and whether it measures durations.
fn standard(metric: &str) -> Option<(&'static str, bool, bool)> {
    Some(match metric {
        "requests/count" => ("AppRequests", false, false),
        "requests/failed" => ("AppRequests", true, false),
        "requests/duration" => ("AppRequests", false, true),
        "dependencies/count" => ("AppDependencies", false, false),
        "dependencies/failed" => ("AppDependencies", true, false),
        "dependencies/duration" => ("AppDependencies", false, true),
        "exceptions/count" => ("AppExceptions", false, false),
        "traces/count" => ("AppTraces", false, false),
        _ => return None,
    })
}

#[derive(Default)]
struct Values {
    sum: f64,
    count: f64,
    min: Option<f64>,
    max: Option<f64>,
}

impl Values {
    fn add(&mut self, sum: f64, count: f64, min: f64, max: f64) {
        self.sum += sum;
        self.count += count;
        self.min = Some(self.min.map_or(min, |m| m.min(min)));
        self.max = Some(self.max.map_or(max, |m| m.max(max)));
    }

    fn aggregate(&self, how: &str, counting: bool) -> Option<f64> {
        match how {
            _ if self.count == 0.0 => None,
            "Count" => Some(self.count),
            "Total" => Some(self.sum),
            "Average" if !counting => Some(self.sum / self.count),
            "Minimum" if !counting => self.min,
            "Maximum" if !counting => self.max,
            _ => None,
        }
    }
}

/// One series a condition is judged on: its dimension values and the aggregate, if there is data.
pub struct Series {
    pub dimensions: Map<String, Value>,
    pub value: Option<f64>,
}

/// The series of condition `c` over `[start_ms, end_ms)` for the component whose instrumentation
/// key is `ikey`, or `None` when MCLE cannot evaluate this metric.
pub fn series(
    telemetry: &Telemetry,
    sb: &SandboxId,
    ikey: &str,
    c: &Value,
    start_ms: i64,
    end_ms: i64,
) -> Option<Vec<Series>> {
    let metric = c["metricName"].as_str()?;
    let aggregation = c["timeAggregation"].as_str()?;
    let namespace = c["metricNamespace"]
        .as_str()
        .unwrap_or(COMPONENT_NAMESPACE)
        .to_ascii_lowercase();
    let dimensions: Vec<&Value> = c["dimensions"].as_array().into_iter().flatten().collect();
    let (table, failed_only, duration, custom) = match namespace.as_str() {
        CUSTOM_NAMESPACE => ("AppMetrics", false, false, true),
        COMPONENT_NAMESPACE => {
            let (table, failed, duration) = standard(&metric.to_ascii_lowercase())?;
            // The dimensions of the standard metrics are not modelled.
            if !dimensions.is_empty() {
                return None;
            }
            (table, failed, duration, false)
        }
        _ => return None,
    };
    // A count has no minimum, maximum or average.
    let counting = !custom && !duration;
    if counting && !matches!(aggregation, "Count" | "Total") {
        return None;
    }
    let table = group(table);
    let range = Range {
        start_ms: Some(start_ms),
        end_ms: Some(end_ms),
    };
    let rows = telemetry.search(
        sb,
        &|g, source| g == table && source.eq_ignore_ascii_case(ikey),
        range,
        &|_| true,
    );
    let mut by: BTreeMap<String, (Map<String, Value>, Values)> = BTreeMap::new();
    for (_, _, event) in rows {
        let row = &event.fields;
        let n = row["ItemCount"].as_f64().unwrap_or(1.0);
        if custom && row["Name"].as_str() != Some(metric) {
            continue;
        }
        if failed_only && row["Success"] != false {
            continue;
        }
        let mut key = Map::new();
        let mut kept = true;
        for d in &dimensions {
            let name = d["name"].as_str().unwrap_or_default();
            let Some(value) = row["Properties"][name].as_str() else {
                kept = false;
                break;
            };
            let listed = d["values"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| v == "*" || v.as_str() == Some(value));
            if listed != (d["operator"] == "Include") {
                kept = false;
                break;
            }
            key.insert(name.to_string(), Value::from(value));
        }
        if !kept {
            continue;
        }
        let slot = by
            .entry(Value::Object(key.clone()).to_string())
            .or_insert_with(|| (key, Values::default()));
        if custom {
            let sum = row["Sum"].as_f64().unwrap_or_default();
            slot.1.add(
                sum,
                n,
                row["Min"].as_f64().unwrap_or(sum),
                row["Max"].as_f64().unwrap_or(sum),
            );
        } else if duration {
            let Some(ms) = row["DurationMs"].as_f64() else {
                continue;
            };
            slot.1.add(ms * n, n, ms, ms);
        } else {
            // A counting metric's total is the number of items.
            slot.1.add(n, n, 1.0, 1.0);
        }
    }
    let mut out: Vec<Series> = by
        .into_values()
        .map(|(dimensions, values)| Series {
            value: values.aggregate(aggregation, counting),
            dimensions,
        })
        .collect();
    // No items is a count of zero; any other metric has no value then.
    if out.is_empty() && dimensions.is_empty() {
        out.push(Series {
            dimensions: Map::new(),
            value: counting.then_some(0.0),
        });
    }
    Some(out)
}

pub fn breaches(operator: &str, value: f64, threshold: f64) -> bool {
    match operator {
        "GreaterThan" => value > threshold,
        "GreaterThanOrEqual" => value >= threshold,
        "LessThan" => value < threshold,
        "LessThanOrEqual" => value <= threshold,
        "Equals" => value.total_cmp(&threshold).is_eq(),
        _ => false,
    }
}
