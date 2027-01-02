//! What each resource must hold, checked on the body a write would store.

use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CloudError, SandboxId};
use serde_json::Value;

const ACTION_GROUP: &str = "action_group";

/// Receiver lists of an action group.
pub const RECEIVERS: [&str; 11] = [
    "emailReceivers",
    "smsReceivers",
    "webhookReceivers",
    "itsmReceivers",
    "azureAppPushReceivers",
    "automationRunbookReceivers",
    "voiceReceivers",
    "logicAppReceivers",
    "azureFunctionReceivers",
    "armRoleReceivers",
    "eventHubReceivers",
];

fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequest")
}

/// Whole seconds of an ISO 8601 duration made of days, hours, minutes and seconds.
pub fn duration_s(s: &str) -> Option<i64> {
    let rest = s.strip_prefix('P')?;
    let (date, time) = rest.split_once('T').unwrap_or((rest, ""));
    let mut total: i64 = 0;
    let mut any = false;
    for (part, units) in [
        (date, [('D', 86_400)].as_slice()),
        (time, &[('H', 3600), ('M', 60), ('S', 1)]),
    ] {
        let mut digits = String::new();
        let mut next = 0;
        for c in part.chars() {
            if c.is_ascii_digit() {
                digits.push(c);
                continue;
            }
            let at = units[next..].iter().position(|(u, _)| *u == c)? + next;
            let n: i64 = digits.parse().ok()?;
            total = total.checked_add(n.checked_mul(units[at].1)?)?;
            next = at + 1;
            digits.clear();
            any = true;
        }
        if !digits.is_empty() {
            return None;
        }
    }
    any.then_some(total)
}

fn strings<'a>(v: &'a Value, what: &str) -> Result<Vec<&'a str>, CloudError> {
    v.as_array()
        .filter(|a| !a.is_empty())
        .and_then(|a| a.iter().map(Value::as_str).collect())
        .ok_or_else(|| bad(format!("'{what}' needs at least one resource id")))
}

/// Whether `id` names a subscription, a resource group or a stored resource.
pub fn exists(engine: &CrudEngine, sb: &SandboxId, id: &str) -> bool {
    let key = id.trim_end_matches('/').to_ascii_lowercase();
    let segments: Vec<&str> = key.split('/').filter(|s| !s.is_empty()).collect();
    (segments.len() == 2 && segments[0] == "subscriptions")
        || engine
            .list_all_with_id_prefix(sb, &key)
            .iter()
            .any(|r| r.id == key)
}

fn action_group(engine: &CrudEngine, sb: &SandboxId, id: &Value) -> Result<(), CloudError> {
    let id = id
        .as_str()
        .ok_or_else(|| bad("an action needs an 'actionGroupId'"))?;
    if engine
        .get(sb, ACTION_GROUP, &id.to_ascii_lowercase())
        .is_none()
    {
        return Err(bad(format!("The action group '{id}' was not found.")));
    }
    Ok(())
}

pub fn action_groups(body: &Value) -> Result<(), CloudError> {
    if body["location"].as_str().is_none_or(str::is_empty) {
        return Err(bad("'location' is required"));
    }
    let p = &body["properties"];
    let short = p["groupShortName"].as_str().unwrap_or_default();
    if short.is_empty() || short.chars().count() > 12 {
        return Err(bad(
            "'groupShortName' is required and at most 12 characters",
        ));
    }
    if !p["enabled"].is_boolean() {
        return Err(bad("'enabled' must be a boolean"));
    }
    let mut names = Vec::new();
    for list in RECEIVERS {
        let items = match &p[list] {
            Value::Null => continue,
            v => v
                .as_array()
                .ok_or_else(|| bad(format!("'{list}' must be a list")))?,
        };
        for r in items {
            let name = r["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .ok_or_else(|| bad(format!("every receiver in '{list}' needs a name")))?;
            let lower = name.to_ascii_lowercase();
            if names.contains(&lower) {
                return Err(bad(format!(
                    "Receiver names must be unique within an action group: '{name}'"
                )));
            }
            names.push(lower);
            receiver(list, r)?;
        }
    }
    Ok(())
}

fn receiver(list: &str, r: &Value) -> Result<(), CloudError> {
    let url = |field: &str| {
        r[field]
            .as_str()
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .map(drop)
            .ok_or_else(|| bad(format!("'{field}' must be an http or https URL")))
    };
    let digits = |field: &str| {
        r[field]
            .as_str()
            .filter(|d| !d.is_empty() && d.len() <= 20 && d.bytes().all(|b| b.is_ascii_digit()))
            .map(drop)
            .ok_or_else(|| bad(format!("'{field}' must be digits")))
    };
    match list {
        "emailReceivers" => r["emailAddress"]
            .as_str()
            .and_then(|a| a.split_once('@'))
            .filter(|(user, host)| !user.is_empty() && host.contains('.'))
            .map(drop)
            .ok_or_else(|| bad("'emailAddress' is not a valid email address")),
        "smsReceivers" | "voiceReceivers" => {
            digits("countryCode")?;
            digits("phoneNumber")
        }
        "webhookReceivers" => url("serviceUri"),
        "logicAppReceivers" => url("callbackUrl"),
        "azureFunctionReceivers" => url("httpTriggerUrl"),
        "automationRunbookReceivers" if r["serviceUri"].is_string() => url("serviceUri"),
        _ => Ok(()),
    }
}

const FREQUENCIES: [i64; 5] = [60, 300, 900, 1800, 3600];
const WINDOWS: [i64; 8] = [60, 300, 900, 1800, 3600, 21_600, 43_200, 86_400];

pub fn metric_alert(engine: &CrudEngine, sb: &SandboxId, body: &Value) -> Result<(), CloudError> {
    if body["location"].as_str() != Some("global") {
        return Err(bad("the 'location' of a metric alert must be 'global'"));
    }
    let p = &body["properties"];
    if p["severity"].as_u64().is_none_or(|s| s > 4) {
        return Err(bad("'severity' is required, from 0 to 4"));
    }
    if !p["enabled"].is_boolean() || !p["autoMitigate"].is_boolean() {
        return Err(bad("'enabled' and 'autoMitigate' must be booleans"));
    }
    let scopes = strings(&p["scopes"], "scopes")?;
    if scopes.len() > 1 {
        return Err(bad("MCLE supports metric alerts with one scope"));
    }
    if !exists(engine, sb, scopes[0]) {
        return Err(bad(format!("The scope '{}' was not found.", scopes[0])));
    }
    let period = |field: &str, allowed: &[i64]| {
        p[field]
            .as_str()
            .and_then(duration_s)
            .filter(|s| allowed.contains(s))
            .ok_or_else(|| bad(format!("'{field}' is not one of the allowed durations")))
    };
    let frequency = period("evaluationFrequency", &FREQUENCIES)?;
    if period("windowSize", &WINDOWS)? < frequency {
        return Err(bad(
            "'windowSize' cannot be shorter than 'evaluationFrequency'",
        ));
    }
    let criteria = &p["criteria"];
    match criteria["odata.type"].as_str() {
        Some(
            "Microsoft.Azure.Monitor.SingleResourceMultipleMetricCriteria"
            | "Microsoft.Azure.Monitor.MultipleResourceMultipleMetricCriteria",
        ) => {}
        _ => return Err(bad("MCLE supports metric criteria only (not web tests)")),
    }
    let all = criteria["allOf"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 5)
        .ok_or_else(|| bad("'criteria.allOf' needs 1 to 5 conditions"))?;
    for c in all {
        if c["criterionType"]
            .as_str()
            .is_some_and(|t| t != "StaticThresholdCriterion")
        {
            return Err(bad("MCLE does not support dynamic thresholds"));
        }
        for field in ["name", "metricName"] {
            if c[field].as_str().is_none_or(str::is_empty) {
                return Err(bad(format!("every condition needs '{field}'")));
            }
        }
        if !matches!(
            c["operator"].as_str(),
            Some("Equals" | "GreaterThan" | "GreaterThanOrEqual" | "LessThan" | "LessThanOrEqual")
        ) {
            return Err(bad("'operator' is not a static threshold operator"));
        }
        if !matches!(
            c["timeAggregation"].as_str(),
            Some("Average" | "Minimum" | "Maximum" | "Total" | "Count")
        ) {
            return Err(bad("'timeAggregation' is not one of the allowed values"));
        }
        if !c["threshold"].is_number() {
            return Err(bad("every condition needs a numeric 'threshold'"));
        }
        for d in c["dimensions"].as_array().into_iter().flatten() {
            if d["name"].as_str().is_none()
                || !matches!(d["operator"].as_str(), Some("Include" | "Exclude"))
                || d["values"].as_array().is_none_or(Vec::is_empty)
            {
                return Err(bad(
                    "a dimension needs a name, Include or Exclude, and values",
                ));
            }
        }
    }
    for a in p["actions"].as_array().into_iter().flatten() {
        action_group(engine, sb, &a["actionGroupId"])?;
    }
    Ok(())
}

pub fn activity_log_alert(
    engine: &CrudEngine,
    sb: &SandboxId,
    body: &Value,
) -> Result<(), CloudError> {
    if body["location"].as_str().is_none_or(str::is_empty) {
        return Err(bad("'location' is required"));
    }
    let p = &body["properties"];
    for scope in strings(&p["scopes"], "scopes")? {
        if !scope.to_ascii_lowercase().starts_with("/subscriptions/") {
            return Err(bad(
                "a scope must be a subscription, resource group or resource",
            ));
        }
    }
    let all = p["condition"]["allOf"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| bad("'condition.allOf' is required"))?;
    let leaf = |c: &Value| {
        c["field"].is_string()
            && (c["equals"].is_string()
                || c["containsAny"].as_array().is_some_and(|a| !a.is_empty()))
    };
    for c in all {
        let any = c["anyOf"]
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.iter().all(leaf));
        if !leaf(c) && !any {
            return Err(bad(
                "a condition needs 'field' with 'equals' or 'containsAny', or an 'anyOf' of them",
            ));
        }
    }
    if !all.iter().any(|c| {
        c["field"]
            .as_str()
            .is_some_and(|f| f.eq_ignore_ascii_case("category"))
    }) {
        return Err(bad("the condition must include the 'category' field"));
    }
    let groups = p["actions"]["actionGroups"]
        .as_array()
        .ok_or_else(|| bad("'actions.actionGroups' is required"))?;
    for a in groups {
        action_group(engine, sb, &a["actionGroupId"])?;
    }
    Ok(())
}

pub fn autoscale(
    engine: &CrudEngine,
    sb: &SandboxId,
    id: &str,
    body: &Value,
) -> Result<(), CloudError> {
    if body["location"].as_str().is_none_or(str::is_empty) {
        return Err(bad("'location' is required"));
    }
    let p = &body["properties"];
    let target = p["targetResourceUri"]
        .as_str()
        .ok_or_else(|| bad("'targetResourceUri' is required"))?;
    if !exists(engine, sb, target) {
        return Err(bad(format!(
            "The target resource '{target}' was not found."
        )));
    }
    let profiles = p["profiles"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 20)
        .ok_or_else(|| bad("'profiles' needs 1 to 20 profiles"))?;
    for profile in profiles {
        autoscale_profile(profile)?;
    }
    let enabled = p["enabled"] == true;
    let taken = engine.list(sb, "autoscale", "/").into_iter().any(|r| {
        r.id != id.to_ascii_lowercase()
            && enabled
            && r.body["properties"]["enabled"] == true
            && r.body["properties"]["targetResourceUri"]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case(target))
    });
    if taken {
        return Err(CloudError::conflict(
            "Another enabled autoscale setting already targets this resource.",
        )
        .with_code("Conflict"));
    }
    Ok(())
}

fn autoscale_profile(profile: &Value) -> Result<(), CloudError> {
    if profile["name"].as_str().is_none_or(str::is_empty) {
        return Err(bad("every profile needs a name"));
    }
    let capacity = |field: &str| {
        profile["capacity"][field]
            .as_str()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|n| *n <= 1000)
            .ok_or_else(|| {
                bad(format!(
                    "'capacity.{field}' must be a number from 0 to 1000"
                ))
            })
    };
    let (min, max, default) = (
        capacity("minimum")?,
        capacity("maximum")?,
        capacity("default")?,
    );
    if !(min <= default && default <= max) {
        return Err(bad("capacity needs minimum <= default <= maximum"));
    }
    if !profile["fixedDate"].is_null() && !profile["recurrence"].is_null() {
        return Err(bad("a profile has 'fixedDate' or 'recurrence', not both"));
    }
    let rules = profile["rules"]
        .as_array()
        .filter(|r| r.len() <= 10)
        .ok_or_else(|| bad("every profile needs 'rules' (at most 10)"))?;
    for rule in rules {
        let t = &rule["metricTrigger"];
        let duration = |v: &Value| v.as_str().and_then(duration_s).is_some();
        if t["metricName"].as_str().is_none_or(str::is_empty)
            || !t["metricResourceUri"].is_string()
            || !duration(&t["timeGrain"])
            || !duration(&t["timeWindow"])
            || !t["statistic"].is_string()
            || !t["timeAggregation"].is_string()
            || !t["operator"].is_string()
            || !t["threshold"].is_number()
        {
            return Err(bad("a rule's 'metricTrigger' is incomplete"));
        }
        let a = &rule["scaleAction"];
        if !matches!(
            a["direction"].as_str(),
            Some("None" | "Increase" | "Decrease")
        ) || !matches!(
            a["type"].as_str(),
            Some("ChangeCount" | "PercentChangeCount" | "ExactCount" | "ServiceAllowedNextValue")
        ) || !duration(&a["cooldown"])
        {
            return Err(bad("a rule's 'scaleAction' is incomplete"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration_s("PT1M"), Some(60));
        assert_eq!(duration_s("PT1H30M"), Some(5400));
        assert_eq!(duration_s("P1D"), Some(86_400));
        assert_eq!(duration_s("PT"), None);
        assert_eq!(duration_s("P1M"), None);
        assert_eq!(duration_s("PT5"), None);
        assert_eq!(duration_s("5M"), None);
    }
}
