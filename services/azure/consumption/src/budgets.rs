//! What `Budgets - Create Or Update` accepts.

use mcle_sdk::CloudError;
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Date, Month, OffsetDateTime};

const GRAINS: [&str; 6] = [
    "Monthly",
    "Quarterly",
    "Annually",
    "BillingMonth",
    "BillingQuarter",
    "BillingAnnual",
];
const OPERATORS: [&str; 3] = ["EqualTo", "GreaterThan", "GreaterThanOrEqualTo"];

fn refuse(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequest")
}

fn date(v: &Value, field: &str) -> Result<OffsetDateTime, CloudError> {
    v.as_str()
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
        .ok_or_else(|| refuse(format!("timePeriod.{field} must be a date and time.")))
}

fn count(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

fn notification(name: &str, n: &Value) -> Result<(), CloudError> {
    let bad = |what: &str| refuse(format!("Notification '{name}': {what}."));
    if !n["enabled"].is_boolean() {
        return Err(bad("enabled is required"));
    }
    if !n["operator"]
        .as_str()
        .is_some_and(|o| OPERATORS.contains(&o))
    {
        return Err(bad(
            "operator must be EqualTo, GreaterThan or GreaterThanOrEqualTo",
        ));
    }
    if !n["threshold"]
        .as_f64()
        .is_some_and(|t| (0.0..=1000.0).contains(&t))
    {
        return Err(bad("threshold must be between 0 and 1000"));
    }
    // `Forecasted` came after this API version's description of the field, and is accepted.
    if n.get("thresholdType")
        .is_some_and(|t| !matches!(t.as_str(), Some("Actual" | "Forecasted")))
    {
        return Err(bad("thresholdType must be Actual or Forecasted"));
    }
    let emails = count(&n["contactEmails"]);
    let groups = count(&n["contactGroups"]);
    if emails > 50 || groups > 50 {
        return Err(bad("at most 50 contacts of a kind"));
    }
    if emails == 0 && groups == 0 {
        return Err(bad("a contact email or contact group is required"));
    }
    Ok(())
}

/// Checks a budget, drops what only the service sets and fills the end date.
pub fn accept(body: &mut Value, now: OffsetDateTime) -> Result<(), CloudError> {
    if let Some(o) = body.as_object_mut() {
        o.remove("eTag");
        o.remove("etag");
    }
    let Some(p) = body.get_mut("properties").and_then(Value::as_object_mut) else {
        return Err(refuse("properties is required."));
    };
    p.remove("currentSpend");
    p.remove("forecastSpend");
    if p.get("category").and_then(Value::as_str) != Some("Cost") {
        return Err(refuse("category must be Cost."));
    }
    if !p.get("amount").is_some_and(Value::is_number) {
        return Err(refuse("amount is required."));
    }
    if !p
        .get("timeGrain")
        .and_then(Value::as_str)
        .is_some_and(|g| GRAINS.contains(&g))
    {
        return Err(refuse(format!(
            "timeGrain must be one of {}.",
            GRAINS.join(", ")
        )));
    }
    if let Some(n) = p.get("notifications").filter(|n| !n.is_null()) {
        let all = n
            .as_object()
            .ok_or_else(|| refuse("notifications must be an object."))?;
        if all.len() > 5 {
            return Err(refuse("A budget can have up to five notifications."));
        }
        for (name, n) in all {
            notification(name, n)?;
        }
    }
    let period = p
        .get_mut("timePeriod")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| refuse("timePeriod is required."))?;
    let start = date(period.get("startDate").unwrap_or(&Value::Null), "startDate")?;
    let earliest = Date::from_calendar_date(2017, Month::June, 1).map_err(|_| refuse("date"))?;
    let months = |d: OffsetDateTime| d.year() * 12 + i32::from(u8::from(d.month()));
    if start.day() != 1 {
        return Err(refuse("The start date must be the first of the month."));
    }
    if start.date() < earliest || months(start) > months(now) + 12 {
        return Err(refuse(
            "The start date must be on or after June 1, 2017 and at most twelve months ahead.",
        ));
    }
    match period.get("endDate").filter(|d| !d.is_null()) {
        Some(end) => {
            if date(end, "endDate")? <= start {
                return Err(refuse("The end date must be after the start date."));
            }
        }
        None => {
            // The first of a month exists in every year.
            let end = start.replace_year(start.year() + 10).unwrap_or(start);
            period.insert(
                "endDate".into(),
                json!(end.format(&Rfc3339).unwrap_or_default()),
            );
        }
    }
    Ok(())
}
