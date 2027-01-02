//! Deployment configurations: AWS's own and the account's.

use serde_json::{json, Value};

const HOSTS: [(&str, &str, u64); 3] = [
    ("CodeDeployDefault.OneAtATime", "HOST_COUNT", 1),
    ("CodeDeployDefault.HalfAtATime", "FLEET_PERCENT", 50),
    ("CodeDeployDefault.AllAtOnce", "HOST_COUNT", 0),
];

/// Names of the Lambda and ECS shifting configurations, without their prefix.
const SHIFTS: [(&str, &str); 14] = [
    ("Lambda", "AllAtOnce"),
    ("Lambda", "Canary10Percent5Minutes"),
    ("Lambda", "Canary10Percent10Minutes"),
    ("Lambda", "Canary10Percent15Minutes"),
    ("Lambda", "Canary10Percent30Minutes"),
    ("Lambda", "Linear10PercentEvery1Minute"),
    ("Lambda", "Linear10PercentEvery2Minutes"),
    ("Lambda", "Linear10PercentEvery3Minutes"),
    ("Lambda", "Linear10PercentEvery10Minutes"),
    ("ECS", "AllAtOnce"),
    ("ECS", "Canary10Percent5Minutes"),
    ("ECS", "Canary10Percent15Minutes"),
    ("ECS", "Linear10PercentEvery1Minutes"),
    ("ECS", "Linear10PercentEvery3Minutes"),
];

/// The number before `unit` in a configuration's name.
fn number(name: &str, before: &str, unit: &str) -> u64 {
    name.split(before)
        .nth(1)
        .and_then(|rest| rest.split(unit).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_default()
}

pub fn builtin_names() -> Vec<String> {
    HOSTS
        .iter()
        .map(|(n, ..)| n.to_string())
        .chain(
            SHIFTS
                .iter()
                .map(|(p, n)| format!("CodeDeployDefault.{p}{n}")),
        )
        .collect()
}

pub fn builtin(name: &str) -> Option<Value> {
    let id = |name: &str| format!("00000000-0000-0000-0000-{:012x}", name.len());
    if let Some((n, kind, value)) = HOSTS.iter().find(|(n, ..)| *n == name) {
        return Some(json!({
            "deploymentConfigId": id(n),
            "deploymentConfigName": n,
            "computePlatform": "Server",
            "minimumHealthyHosts": { "type": kind, "value": value },
        }));
    }
    let short = name.strip_prefix("CodeDeployDefault.")?;
    let (platform, shape) = SHIFTS
        .iter()
        .find(|(p, n)| short == format!("{p}{n}"))
        .copied()?;
    let routing = if let Some(percent) = shape.strip_prefix("Canary") {
        json!({ "type": "TimeBasedCanary", "timeBasedCanary": {
            "canaryPercentage": number(shape, "Canary", "Percent"),
            "canaryInterval": number(percent, "Percent", "Minute"),
        }})
    } else if shape.starts_with("Linear") {
        json!({ "type": "TimeBasedLinear", "timeBasedLinear": {
            "linearPercentage": number(shape, "Linear", "Percent"),
            "linearInterval": number(shape, "Every", "Minute"),
        }})
    } else {
        json!({ "type": "AllAtOnce" })
    };
    Some(json!({
        "deploymentConfigId": id(name),
        "deploymentConfigName": name,
        "computePlatform": platform,
        "trafficRoutingConfig": routing,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn names_say_their_shape() {
        let c = builtin("CodeDeployDefault.LambdaCanary10Percent15Minutes").unwrap();
        assert_eq!(
            c["trafficRoutingConfig"]["timeBasedCanary"],
            json!({ "canaryPercentage": 10, "canaryInterval": 15 })
        );
        let l = builtin("CodeDeployDefault.ECSLinear10PercentEvery3Minutes").unwrap();
        assert_eq!(
            l["trafficRoutingConfig"]["timeBasedLinear"]["linearInterval"],
            3
        );
        assert!(builtin_names().iter().all(|n| builtin(n).is_some()));
    }
}
