//! The engines, versions and instance types MCLE knows.

use crate::{account_region, bad, paged};
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

pub(crate) const ACTIVEMQ: &str = "ACTIVEMQ";
pub(crate) const RABBITMQ: &str = "RABBITMQ";
const ENGINES: [&str; 2] = [ACTIVEMQ, RABBITMQ];

/// The last version of each list is the default.
pub(crate) fn versions(engine: &str) -> &'static [&'static str] {
    match engine {
        RABBITMQ => &["3.13", "4.2"],
        _ => &["5.18", "5.19"],
    }
}

pub(crate) fn instance_types(engine: &str) -> &'static [&'static str] {
    match engine {
        RABBITMQ => &[
            "mq.t3.micro",
            "mq.m5.large",
            "mq.m5.xlarge",
            "mq.m7g.medium",
            "mq.m7g.large",
            "mq.m7g.xlarge",
        ],
        _ => &["mq.t3.micro", "mq.m5.large", "mq.m5.xlarge"],
    }
}

pub(crate) fn deployment_modes(engine: &str) -> &'static [&'static str] {
    match engine {
        RABBITMQ => &["SINGLE_INSTANCE", "CLUSTER_MULTI_AZ"],
        _ => &["SINGLE_INSTANCE", "ACTIVE_STANDBY_MULTI_AZ"],
    }
}

pub(crate) fn engine(name: &str) -> Result<&'static str, CloudError> {
    ENGINES
        .into_iter()
        .find(|e| e.eq_ignore_ascii_case(name))
        .ok_or_else(|| bad("engineType must be ACTIVEMQ or RABBITMQ."))
}

/// The listed version a requested one such as `5.18` or `5.18.4` belongs to.
pub(crate) fn version(engine: &str, requested: Option<&str>) -> Result<&'static str, CloudError> {
    let all = versions(engine);
    let Some(requested) = requested.filter(|v| !v.is_empty()) else {
        return Ok(all[all.len() - 1]);
    };
    all.iter()
        .find(|v| {
            requested
                .strip_prefix(**v)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        })
        .copied()
        .ok_or_else(|| {
            bad(format!(
                "Engine version {requested} is not supported. Use one of: {}.",
                all.join(", ")
            ))
        })
}

pub(crate) fn engine_types(input: &OpInput) -> Result<Value, CloudError> {
    let want = input.query("engineType").map(engine).transpose()?;
    let list = ENGINES
        .iter()
        .filter(|e| want.is_none_or(|w| w == **e))
        .map(|e| {
            let all: Vec<Value> = versions(e).iter().map(|v| json!({ "name": v })).collect();
            json!({ "engineType": e, "engineVersions": all })
        })
        .collect();
    paged("brokerEngineTypes", list, input)
}

pub(crate) fn instance_options(ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
    let (_, region) = account_region(ctx);
    let want = input.query("engineType").map(engine).transpose()?;
    let class = input.query("hostInstanceType");
    let storage = input.query("storageType").map(str::to_ascii_uppercase);
    let zones: Vec<Value> = ["a", "b", "c"]
        .iter()
        .map(|z| json!({ "name": format!("{region}{z}") }))
        .collect();
    let mut list = Vec::new();
    for e in ENGINES.iter().filter(|e| want.is_none_or(|w| w == **e)) {
        for t in instance_types(e)
            .iter()
            .filter(|t| class.is_none_or(|c| c == **t))
        {
            let kinds: &[&str] = match *e {
                ACTIVEMQ if *t != "mq.t3.micro" => &["EFS", "EBS"],
                ACTIVEMQ => &["EFS"],
                _ => &["EBS"],
            };
            for s in kinds
                .iter()
                .filter(|s| storage.as_deref().is_none_or(|w| w == **s))
            {
                list.push(json!({
                    "engineType": e, "hostInstanceType": t, "storageType": s,
                    "availabilityZones": zones,
                    "supportedDeploymentModes": deployment_modes(e),
                    "supportedEngineVersions": versions(e),
                }));
            }
        }
    }
    paged("brokerInstanceOptions", list, input)
}
