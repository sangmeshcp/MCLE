//! The ARN of the resource a request names. Extractors give a name, a `kind/name` pair or an
//! ARN; IAM judges ARNs.

use mcle_sdk::Scope;

/// The ARN for `named`, judged under `action`'s service. `None` when the operation has no
/// resource (the extractor gave the scope). A part MCLE cannot tell is left as `*`, which only a
/// pattern covering every such resource allows, and every pattern it could be denies.
pub fn resource_arn(action: &str, scope: &Scope, named: &str) -> Option<String> {
    let Scope::Aws { account, region } = scope else {
        return None;
    };
    if named == scope.to_string() {
        return None;
    }
    let service = action.split(':').next().unwrap_or_default();
    // `a|b` names the resource by whichever parameter was sent; two that disagree are unknown.
    // Only these services' manifests do so: elsewhere, or a second time, `|` is the caller's.
    let alternatives: Vec<&str> = match service {
        "kinesis" | "logs" => named.split('|').collect(),
        _ => vec![named],
    };
    let mut arns: Vec<String> = match alternatives[..] {
        [one_name] => vec![one(service, account, region, one_name)],
        [a, b] => [a, b]
            .into_iter()
            .filter(|part| *part != "*" && !part.starts_with("*:log-stream:"))
            .map(|part| one(service, account, region, part))
            .collect(),
        _ => vec![],
    };
    arns.dedup();
    let arn = match arns.len() {
        1 => arns.remove(0),
        _ => one(service, account, region, "*"),
    };
    // A new secret's ARN ends in six characters nobody knows yet.
    Some(match action {
        "secretsmanager:CreateSecret" => format!("{arn}-??????"),
        _ => arn,
    })
}

/// Services and tasks are `kind/cluster/name`, and each part of a request may be a name or an
/// ARN; a request that names no cluster means `default`. A task definition without a revision
/// stands for any revision of its family.
fn ecs(account: &str, region: &str, named: &str) -> Option<String> {
    let base = |rest: String| format!("arn:aws:ecs:{region}:{account}:{rest}");
    let (kind, rest) = named.split_once('/')?;
    match kind {
        "service" | "task" => {
            // An ARN of the service or task itself names its cluster.
            if let Some(arn) = rest
                .rfind("arn:")
                .and_then(|i| rest.get(i..))
                .filter(|a| a.contains(&format!(":{kind}/")))
            {
                return Some(arn.to_string());
            }
            let cluster = match rest.split_once("cluster/") {
                Some((_, after)) => after.split('/').next(),
                None if rest.starts_with("arn:") => None,
                None => rest.split('/').next(),
            };
            let name = rest.rsplit('/').next()?;
            let cluster = match cluster {
                None => return None,
                Some("*" | "") => "default",
                Some(c) => c,
            };
            Some(base(format!("{kind}/{cluster}/{name}")))
        }
        "task-definition" if !rest.starts_with("arn:") && !rest.contains([':', '*']) => {
            Some(base(format!("task-definition/{rest}:*")))
        }
        _ => None,
    }
}

fn one(service: &str, account: &str, region: &str, named: &str) -> String {
    // A sender may be sent as `Display Name <address>`; the identity is the address.
    let sender;
    let mut named = named;
    if let ("ses", Some((head, rest))) = (service, named.split_once("identity/")) {
        if let Some((address, _)) = rest.rsplit_once('<').and_then(|(_, a)| a.split_once('>')) {
            sender = format!("{head}identity/{address}");
            named = &sender;
        }
    }
    // The second check on a model call: the foundation model an inference profile routes to,
    // which is what the request names otherwise.
    if let ("bedrock", Some(model)) = (service, named.strip_prefix("foundation-model-of/")) {
        let id = model.rsplit('/').next().unwrap_or(model);
        return match crate::bedrock::profile(id) {
            Some(m) => format!("arn:aws:bedrock:{region}::foundation-model/{}", m.id),
            None => one(service, account, region, &format!("model/{model}")),
        };
    }
    // A bucket name holds no colon, so this is an access point or bucket ARN given whole.
    if service == "s3" && named.starts_with("arn:aws:s3:") {
        return named.to_string();
    }
    if service == "ecs" {
        if let Some(arn) = ecs(account, region, named) {
            return arn;
        }
    }
    // The parameter may itself be an ARN, behind the `kind/` the template put in front of it.
    // An S3 key can contain anything, so S3 is never read that way.
    if service != "s3" {
        let arn = match named.split_once('/') {
            Some((kind, rest)) if !kind.contains(':') && rest.starts_with("arn:") => rest,
            _ => named,
        };
        if arn.starts_with("arn:") {
            let trimmed = arn.strip_suffix('*').filter(|a| !a.ends_with([':', '/']));
            return trimmed.unwrap_or(arn).to_string();
        }
    }
    let name = named.strip_suffix("/index/*").unwrap_or(named);
    let regional = |rest: String| format!("arn:aws:{service}:{region}:{account}:{rest}");
    match service {
        "s3" => format!("arn:aws:s3:::{name}"),
        // A queue URL ends in the queue's name.
        "sqs" => regional(name.rsplit('/').next().unwrap_or(name).to_string()),
        "iam" => format!("arn:aws:iam::{account}:{name}"),
        "route53" => format!("arn:aws:route53:::{name}"),
        "cloudfront" => format!("arn:aws:cloudfront::{account}:{name}"),
        "bedrock" => match name.strip_prefix("model/") {
            Some(id) if crate::bedrock::is_profile_id(id) => {
                regional(format!("inference-profile/{id}"))
            }
            // A foundation model's ARN has no account.
            Some(id) => format!("arn:aws:bedrock:{region}::foundation-model/{id}"),
            None => regional(name.to_string()),
        },
        // A 2017 global table belongs to no region.
        "dynamodb" if name.starts_with("global-table/") => {
            format!("arn:aws:dynamodb::{account}:{name}")
        }
        "dynamodb" => regional(format!("table/{name}")),
        "kinesis" => regional(format!("stream/{name}")),
        "ecr" => regional(format!("repository/{name}")),
        // Public parameters belong to no account.
        "ssm" if name.trim_start_matches('/').starts_with("aws/service/") => format!(
            "arn:aws:ssm:{region}::parameter/{}",
            name.trim_start_matches('/')
        ),
        "ssm" => regional(format!("parameter/{}", name.trim_start_matches('/'))),
        "secretsmanager" => regional(format!("secret:{name}")),
        "lambda" if name.starts_with("event-source-mapping:") => regional(name.to_string()),
        "lambda" if name.starts_with("layer:arn:") => name["layer:".len()..].to_string(),
        "lambda" if name.starts_with("layer:") => regional(name.to_string()),
        "lambda" => regional(format!("function:{name}")),
        "logs" if name.starts_with("delivery") => regional(name.to_string()),
        "logs" => regional(format!("log-group:{name}")),
        // A schedule named without its group is in the default one.
        "scheduler" => regional(name.replacen("schedule/*/", "schedule/default/", 1)),
        "events"
            if ["event-bus/", "connection/", "api-destination/"]
                .iter()
                .any(|k| name.starts_with(k)) =>
        {
            regional(name.to_string())
        }
        "events" => regional(format!("rule/{name}")),
        // Dashboards are global.
        "cloudwatch" if name.starts_with("dashboard/") => {
            format!("arn:aws:cloudwatch::{account}:{name}")
        }
        "kms" if name.starts_with("alias/") => regional(name.to_string()),
        "kms" => regional(format!("key/{name}")),
        // `{Scope}/webacl/{name}/{id}` with `Scope` as the API spells it.
        "wafv2" => match name.split_once('/') {
            Some((s, rest)) => regional(format!("{}/{rest}", s.to_ascii_lowercase())),
            None => regional(name.to_string()),
        },
        _ => regional(name.to_string()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn names_become_arns() {
        let scope = Scope::Aws {
            account: "1".into(),
            region: "r".into(),
        };
        let of = |action: &str, named: &str| resource_arn(action, &scope, named).unwrap();
        for (action, named, arn) in [
            (
                "dynamodb:Query",
                "t/index/*",
                "arn:aws:dynamodb:r:1:table/t",
            ),
            (
                "dynamodb:Query",
                "t/index/i",
                "arn:aws:dynamodb:r:1:table/t/index/i",
            ),
            (
                "kinesis:PutRecord",
                "arn:aws:kinesis:r:1:stream/ok|*/other|*",
                "arn:aws:kinesis:r:1:stream/*",
            ),
            (
                "iam:PassRole",
                "arn:aws:iam::1:role/ok|*/admin",
                "arn:aws:iam::1:role/ok|*/admin",
            ),
            (
                "kinesis:PutRecord",
                "*|orders",
                "arn:aws:kinesis:r:1:stream/orders",
            ),
            (
                "kinesis:PutRecord",
                "arn:aws:kinesis:r:1:stream/s|*",
                "arn:aws:kinesis:r:1:stream/s",
            ),
            (
                "secretsmanager:CreateSecret",
                "app/db",
                "arn:aws:secretsmanager:r:1:secret:app/db-??????",
            ),
            ("kinesis:PutRecord", "a|b", "arn:aws:kinesis:r:1:stream/*"),
            (
                "s3:GetObject",
                "b/arn:aws:s3:::other/k",
                "arn:aws:s3:::b/arn:aws:s3:::other/k",
            ),
            ("sqs:SendMessage", "http://h/1/q", "arn:aws:sqs:r:1:q"),
            (
                "bedrock:InvokeModel",
                "model/a.b-v1:0",
                "arn:aws:bedrock:r::foundation-model/a.b-v1:0",
            ),
            (
                "bedrock:InvokeModel",
                "model/us.a.b-v1:0",
                "arn:aws:bedrock:r:1:inference-profile/us.a.b-v1:0",
            ),
            (
                "bedrock:InvokeModel",
                "model/arn:aws:bedrock:r::foundation-model/a.b",
                "arn:aws:bedrock:r::foundation-model/a.b",
            ),
            ("s3:PutObject", "b/a|*c", "arn:aws:s3:::b/a|*c"),
            (
                "bedrock:InvokeModel",
                "foundation-model-of/us.anthropic.claude-3-haiku-20240307-v1:0",
                "arn:aws:bedrock:r::foundation-model/anthropic.claude-3-haiku-20240307-v1:0",
            ),
            (
                "bedrock:InvokeModel",
                "foundation-model-of/arn:aws:bedrock:r:1:inference-profile/eu.amazon.nova-lite-v1:0",
                "arn:aws:bedrock:r::foundation-model/amazon.nova-lite-v1:0",
            ),
            (
                "bedrock:InvokeModel",
                "foundation-model-of/a.b",
                "arn:aws:bedrock:r::foundation-model/a.b",
            ),
            (
                "scheduler:GetSchedule",
                "schedule/*/n",
                "arn:aws:scheduler:r:1:schedule/default/n",
            ),
            ("dynamodb:BatchGetItem", "*", "arn:aws:dynamodb:r:1:table/*"),
        ] {
            assert_eq!(of(action, named), arn, "{action} {named}");
        }
        assert_eq!(
            resource_arn("sqs:ListQueues", &scope, &scope.to_string()),
            None
        );
    }
}
