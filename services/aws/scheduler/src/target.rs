//! A schedule's target: what is accepted, and the call that delivers to it.

use crate::invalid;
use mcle_cloud_aws::sdkops::SERVICES;
use mcle_cloud_aws::targets::{self, Call, TargetParams};
use mcle_sdk::CloudError;
use serde_json::{json, Value};

const UNIVERSAL: &str = "arn:aws:scheduler:::aws-sdk:";
const MAX_INPUT: usize = 256 * 1024;

/// Operations that only read are not offered as targets.
const READ_ONLY: &[&str] = &[
    "Get",
    "Describe",
    "List",
    "Poll",
    "Receive",
    "Search",
    "Scan",
    "Query",
    "Select",
    "Read",
    "Lookup",
    "Discover",
    "Validate",
    "BatchGet",
    "BatchDescribe",
    "BatchRead",
    "TransactGet",
    "AdminGet",
    "AdminList",
    "Retrieve",
    "Test",
];

fn universal(
    arn: &str,
) -> Option<Result<(&'static mcle_cloud_aws::sdkops::SdkService, &'static str), String>> {
    let rest = arn.strip_prefix(UNIVERSAL)?;
    Some(
        rest.split_once(':')
            .and_then(|(service, action)| {
                let entry = SERVICES.iter().find(|s| s.sdk == service)?;
                let op = entry.ops.iter().find(|op| {
                    op.len() == action.len()
                        && op[..1].eq_ignore_ascii_case(&action[..1])
                        && op[1..] == action[1..]
                })?;
                (!READ_ONLY.iter().any(|p| op.starts_with(p))).then_some((entry, *op))
            })
            .ok_or_else(|| format!("MCLE does not offer {arn} as a universal target")),
    )
}

pub(crate) fn validate(t: &Value) -> Result<(), CloudError> {
    let Some(members) = t.as_object() else {
        return Err(invalid("Target is required"));
    };
    let arn = t["Arn"]
        .as_str()
        .ok_or_else(|| invalid("Target.Arn is required"))?;
    if t["RoleArn"].as_str().is_none() {
        return Err(invalid("Target.RoleArn is required"));
    }
    let kind = match universal(arn) {
        Some(found) => {
            found.map_err(invalid)?;
            "universal"
        }
        // Firehose is delivered to by `PutRecord`, which the delivery reports if it is absent.
        None => targets::target_kind(arn)
            .ok_or_else(|| invalid(format!("MCLE does not invoke targets of the form {arn}")))?,
    };
    for (member, value) in members {
        let allowed = match member.as_str() {
            "Arn" | "RoleArn" | "Input" | "RetryPolicy" | "DeadLetterConfig" => true,
            "SqsParameters" => kind == "sqs",
            "EventBridgeParameters" => kind == "events",
            "KinesisParameters" => kind == "kinesis",
            _ => false,
        };
        if !allowed && !value.is_null() {
            return Err(invalid(format!(
                "MCLE does not support Target.{member} for this target"
            )));
        }
    }
    let input = match &t["Input"] {
        Value::Null => None,
        Value::String(s) if s.len() <= MAX_INPUT => Some(s),
        _ => return Err(invalid("Target.Input must be a string of at most 256 KB")),
    };
    let object =
        || input.is_some_and(|s| serde_json::from_str::<Value>(s).is_ok_and(|v| v.is_object()));
    if kind == "universal" && !object() {
        return Err(invalid("a universal target needs a JSON object as Input"));
    }
    if kind == "kinesis" && t["KinesisParameters"]["PartitionKey"].as_str().is_none() {
        return Err(invalid("KinesisParameters.PartitionKey is required"));
    }
    if kind == "events" {
        let p = &t["EventBridgeParameters"];
        if p["DetailType"].as_str().is_none() || p["Source"].as_str().is_none() {
            return Err(invalid("EventBridgeParameters needs DetailType and Source"));
        }
    }
    let range = |v: &Value, low: u64, high: u64, what: &str| match v {
        Value::Null => Ok(()),
        v if v.as_u64().is_some_and(|n| (low..=high).contains(&n)) => Ok(()),
        _ => Err(invalid(format!("{what} must be from {low} to {high}"))),
    };
    let retry = &t["RetryPolicy"];
    range(
        &retry["MaximumEventAgeInSeconds"],
        60,
        86400,
        "MaximumEventAgeInSeconds",
    )?;
    range(
        &retry["MaximumRetryAttempts"],
        0,
        185,
        "MaximumRetryAttempts",
    )?;
    if !t["DeadLetterConfig"].is_null()
        && !t["DeadLetterConfig"]["Arn"]
            .as_str()
            .is_some_and(|a| targets::target_kind(a) == Some("sqs"))
    {
        return Err(invalid("DeadLetterConfig.Arn must be an SQS queue ARN"));
    }
    Ok(())
}

/// The call that delivers `input`, the target's Input with its context attributes filled in.
pub(crate) fn call(public_base: &str, t: &Value, input: Option<String>) -> Result<Call, String> {
    let arn = t["Arn"].as_str().unwrap_or_default();
    if let Some(found) = universal(arn) {
        let (service, op) = found?;
        let params = input
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| json!({}));
        return mcle_cloud_aws::sdkops::call(service, op, params);
    }
    let text = |v: &Value| v.as_str().map(str::to_string);
    let params = TargetParams {
        message_group_id: text(&t["SqsParameters"]["MessageGroupId"]),
        partition_key: text(&t["KinesisParameters"]["PartitionKey"]),
        detail_type: text(&t["EventBridgeParameters"]["DetailType"]),
        event_source: text(&t["EventBridgeParameters"]["Source"]),
        asynchronous: true,
        ..Default::default()
    };
    targets::target_call(public_base, arn, input.as_deref().unwrap_or("{}"), &params)
}
