//! What a pipe request may ask for. Anything MCLE would not act on is refused.

use crate::{invalid, template};
use mcle_cloud_aws::targets::target_kind;
use mcle_engine_pubsub::filter;
use mcle_sdk::CloudError;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    Queue,
    Kinesis,
    Dynamo,
}

pub(crate) fn source_of(arn: &str) -> Option<Source> {
    let p: Vec<&str> = arn.splitn(6, ':').collect();
    if p.len() < 6 || p[0] != "arn" {
        return None;
    }
    match p[2] {
        "sqs" => Some(Source::Queue),
        "kinesis" if p[5].starts_with("stream/") => Some(Source::Kinesis),
        "dynamodb" if p[5].contains("/stream/") => Some(Source::Dynamo),
        _ => None,
    }
}

/// The member of `SourceParameters` that goes with a source.
pub(crate) fn source_member(source: Source) -> &'static str {
    match source {
        Source::Queue => "SqsQueueParameters",
        Source::Kinesis => "KinesisStreamParameters",
        Source::Dynamo => "DynamoDBStreamParameters",
    }
}

/// Fails on a member outside `allowed` that was given.
fn only(v: &Value, allowed: &[&str], what: &str) -> Result<(), CloudError> {
    match v {
        Value::Null => Ok(()),
        Value::Object(o) => match o
            .iter()
            .find(|(k, v)| !v.is_null() && !allowed.contains(&k.as_str()))
        {
            None => Ok(()),
            Some((k, _)) => Err(invalid(format!("MCLE does not support {what}.{k}"))),
        },
        _ => Err(invalid(format!("{what} must be an object"))),
    }
}

fn number(v: &Value, low: i64, high: i64, what: &str) -> Result<(), CloudError> {
    match v {
        Value::Null => Ok(()),
        v if v.as_i64().is_some_and(|n| (low..=high).contains(&n)) => Ok(()),
        _ => Err(invalid(format!("{what} must be from {low} to {high}"))),
    }
}

/// The filter patterns of `SourceParameters`, parsed.
pub(crate) fn patterns(source_parameters: &Value) -> Result<Vec<Value>, CloudError> {
    let filters = &source_parameters["FilterCriteria"]["Filters"];
    let Some(filters) = filters.as_array() else {
        return Ok(Vec::new());
    };
    if filters.len() > 5 {
        return Err(invalid("a pipe can have at most 5 filters"));
    }
    filters
        .iter()
        .map(|f| {
            let text = f["Pattern"].as_str().unwrap_or_default();
            let bad = || invalid(format!("Invalid filter pattern: {text}"));
            if text.len() > 4096 {
                return Err(bad());
            }
            let pattern: Value = serde_json::from_str(text).map_err(|_| bad())?;
            filter::validate(&pattern).map_err(|_| bad())?;
            Ok(pattern)
        })
        .collect()
}

pub(crate) fn check_source_parameters(source: Source, p: &Value) -> Result<(), CloudError> {
    let member = source_member(source);
    only(p, &["FilterCriteria", member], "SourceParameters")?;
    only(
        &p["FilterCriteria"],
        &["Filters"],
        "SourceParameters.FilterCriteria",
    )?;
    patterns(p)?;
    let own = &p[member];
    let shared = ["BatchSize", "MaximumBatchingWindowInSeconds"];
    let mut allowed = shared.to_vec();
    if source != Source::Queue {
        allowed.extend([
            "StartingPosition",
            "MaximumRetryAttempts",
            "MaximumRecordAgeInSeconds",
            "DeadLetterConfig",
            "OnPartialBatchItemFailure",
            "ParallelizationFactor",
        ]);
    }
    if source == Source::Kinesis {
        allowed.push("StartingPositionTimestamp");
    }
    only(own, &allowed, member)?;
    number(&own["BatchSize"], 1, 10_000, "BatchSize")?;
    number(
        &own["MaximumBatchingWindowInSeconds"],
        0,
        300,
        "MaximumBatchingWindowInSeconds",
    )?;
    if source == Source::Queue {
        return Ok(());
    }
    number(
        &own["MaximumRetryAttempts"],
        -1,
        10_000,
        "MaximumRetryAttempts",
    )?;
    number(
        &own["MaximumRecordAgeInSeconds"],
        -1,
        604_800,
        "MaximumRecordAgeInSeconds",
    )?;
    number(&own["ParallelizationFactor"], 1, 1, "ParallelizationFactor")?;
    if !own["OnPartialBatchItemFailure"].is_null() {
        return Err(invalid("MCLE does not support OnPartialBatchItemFailure"));
    }
    let positions: &[&str] = match source {
        Source::Kinesis => &["TRIM_HORIZON", "LATEST", "AT_TIMESTAMP"],
        _ => &["TRIM_HORIZON", "LATEST"],
    };
    let position = own["StartingPosition"].as_str().unwrap_or_default();
    if !positions.contains(&position) {
        return Err(invalid(format!(
            "StartingPosition must be one of {}",
            positions.join(", ")
        )));
    }
    if (position == "AT_TIMESTAMP") != own["StartingPositionTimestamp"].is_number() {
        return Err(invalid(
            "StartingPositionTimestamp goes with the AT_TIMESTAMP position",
        ));
    }
    let dlq = &own["DeadLetterConfig"];
    if !dlq.is_null()
        && !dlq["Arn"]
            .as_str()
            .is_some_and(|a| matches!(target_kind(a), Some("sqs" | "sns")))
    {
        return Err(invalid(
            "DeadLetterConfig.Arn must be an SQS queue or SNS topic",
        ));
    }
    Ok(())
}

fn check_template(v: &Value) -> Result<(), CloudError> {
    match v {
        Value::Null => Ok(()),
        Value::String(s) if s.len() <= template::MAX_TEMPLATE => Ok(()),
        _ => Err(invalid(
            "InputTemplate must be a string of at most 8192 characters",
        )),
    }
}

pub(crate) fn check_enrichment(arn: Option<&str>, p: &Value) -> Result<(), CloudError> {
    only(
        p,
        &["InputTemplate", "HttpParameters"],
        "EnrichmentParameters",
    )?;
    check_template(&p["InputTemplate"])?;
    if !p["HttpParameters"].is_null() && arn.and_then(target_kind) != Some("apidestination") {
        return Err(invalid("HttpParameters go with an API destination"));
    }
    match arn {
        None | Some("") if p["InputTemplate"].is_null() => Ok(()),
        None | Some("") => Err(invalid("EnrichmentParameters need an Enrichment")),
        Some(a) if matches!(target_kind(a), Some("lambda" | "states" | "apidestination")) => Ok(()),
        Some(a) => Err(invalid(format!(
            "MCLE enriches with a Lambda function, an express state machine or an API destination, not {a}"
        ))),
    }
}

/// The member of `TargetParameters` that goes with a kind of target, and its members.
fn target_member(kind: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match kind {
        "lambda" => ("LambdaFunctionParameters", &["InvocationType"]),
        "states" => ("StepFunctionStateMachineParameters", &["InvocationType"]),
        "sqs" => (
            "SqsQueueParameters",
            &["MessageGroupId", "MessageDeduplicationId"],
        ),
        "kinesis" => ("KinesisStreamParameters", &["PartitionKey"]),
        "events" => (
            "EventBridgeEventBusParameters",
            &["DetailType", "Source", "Resources"],
        ),
        "logs" => ("CloudWatchLogsParameters", &["LogStreamName"]),
        "apidestination" => (
            "HttpParameters",
            &[
                "PathParameterValues",
                "HeaderParameters",
                "QueryStringParameters",
            ],
        ),
        _ => return None,
    })
}

pub(crate) fn kind_of(arn: &str) -> Option<&'static str> {
    if arn.starts_with("arn:") && arn.split(':').nth(2) == Some("logs") {
        return arn.contains(":log-group:").then_some("logs");
    }
    target_kind(arn)
}

pub(crate) fn check_target(arn: &str, p: &Value) -> Result<(), CloudError> {
    let kind =
        kind_of(arn).ok_or_else(|| invalid(format!("MCLE cannot deliver a pipe to {arn}")))?;
    let member = target_member(kind);
    let mut allowed = vec!["InputTemplate"];
    allowed.extend(member.map(|(m, _)| m));
    only(p, &allowed, "TargetParameters")?;
    check_template(&p["InputTemplate"])?;
    if let Some((m, inner)) = member {
        only(&p[m], inner, m)?;
    }
    for m in [
        "LambdaFunctionParameters",
        "StepFunctionStateMachineParameters",
    ] {
        let kind = &p[m]["InvocationType"];
        if !kind.is_null()
            && !["REQUEST_RESPONSE", "FIRE_AND_FORGET"].contains(&kind.as_str().unwrap_or(""))
        {
            return Err(invalid(
                "InvocationType must be REQUEST_RESPONSE or FIRE_AND_FORGET",
            ));
        }
    }
    if kind == "kinesis"
        && p["KinesisStreamParameters"]["PartitionKey"]
            .as_str()
            .is_none()
    {
        return Err(invalid("KinesisStreamParameters.PartitionKey is required"));
    }
    if kind == "logs"
        && p["CloudWatchLogsParameters"]["LogStreamName"]
            .as_str()
            .is_none()
    {
        return Err(invalid(
            "CloudWatchLogsParameters.LogStreamName is required",
        ));
    }
    Ok(())
}
