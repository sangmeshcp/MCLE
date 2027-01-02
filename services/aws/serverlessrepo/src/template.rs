//! What an application version's SAM or CloudFormation template declares.

use serde_json::{json, Map, Value};

const IAM_TYPES: [&str; 7] = [
    "AWS::IAM::AccessKey",
    "AWS::IAM::Group",
    "AWS::IAM::InstanceProfile",
    "AWS::IAM::ManagedPolicy",
    "AWS::IAM::Policy",
    "AWS::IAM::Role",
    "AWS::IAM::User",
];

const POLICY_TYPES: [&str; 5] = [
    "AWS::Lambda::Permission",
    "AWS::ApplicationAutoScaling::ScalingPolicy",
    "AWS::S3::BucketPolicy",
    "AWS::SQS::QueuePolicy",
    "AWS::SNS::TopicPolicy",
];

pub fn parse(body: &str) -> Result<Map<String, Value>, String> {
    let value = mcle_cloud_aws::template_yaml::parse(body)?;
    match value {
        Value::Object(m) if m.get("Resources").is_some_and(Value::is_object) => Ok(m),
        _ => Err("The template has no Resources".into()),
    }
}

/// The names `v` refers to through `Ref`, `Fn::GetAtt` or `Fn::Sub`.
fn references<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                match (k.as_str(), v) {
                    ("Ref", Value::String(name)) => out.push(name),
                    ("Fn::Sub", Value::String(text)) => substitutions(text, out),
                    ("Fn::Sub", Value::Array(a)) => {
                        if let Some(Value::String(text)) = a.first() {
                            substitutions(text, out);
                        }
                        a.iter().skip(1).for_each(|v| references(v, out));
                    }
                    _ => references(v, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|v| references(v, out)),
        _ => {}
    }
}

fn substitutions<'a>(text: &'a str, out: &mut Vec<&'a str>) {
    for part in text.split("${").skip(1) {
        if let Some((name, _)) = part.split_once('}') {
            out.push(name.split('.').next().unwrap_or(name).trim());
        }
    }
}

pub fn parameters(template: &Map<String, Value>) -> Vec<Value> {
    let resources = template.get("Resources").and_then(Value::as_object);
    let uses: Vec<(&String, Vec<&str>)> = resources
        .into_iter()
        .flatten()
        .map(|(id, r)| {
            let mut names = Vec::new();
            references(r, &mut names);
            (id, names)
        })
        .collect();
    let declared = template.get("Parameters").and_then(Value::as_object);
    declared
        .into_iter()
        .flatten()
        .map(|(name, p)| {
            let used: Vec<&String> = uses
                .iter()
                .filter(|(_, names)| names.contains(&name.as_str()))
                .map(|(id, _)| *id)
                .collect();
            let mut out = json!({"Name": name, "ReferencedByResources": used});
            let text = |v: &Value| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            for (from, to) in [
                ("Type", "Type"),
                ("Default", "DefaultValue"),
                ("Description", "Description"),
                ("AllowedPattern", "AllowedPattern"),
                ("ConstraintDescription", "ConstraintDescription"),
            ] {
                if let Some(v) = p.get(from) {
                    out[to] = json!(text(v));
                }
            }
            for bound in ["MinLength", "MaxLength", "MinValue", "MaxValue"] {
                if let Some(n) = p.get(bound).and_then(|v| text(v).parse::<i64>().ok()) {
                    out[bound] = json!(n);
                }
            }
            if let Some(values) = p.get("AllowedValues").and_then(Value::as_array) {
                out["AllowedValues"] = values.iter().map(|v| json!(text(v))).collect();
            }
            if p.get("NoEcho")
                .is_some_and(|v| text(v).eq_ignore_ascii_case("true"))
            {
                out["NoEcho"] = json!(true);
            }
            out
        })
        .collect()
}

/// The capabilities a deployment of the template has to acknowledge.
pub fn capabilities(template: &Map<String, Value>) -> Vec<&'static str> {
    let resources = template.get("Resources").and_then(Value::as_object);
    let all = || resources.into_iter().flat_map(Map::values);
    let kind = |r: &Value| r["Type"].as_str().unwrap_or_default().to_string();
    let mut out = Vec::new();
    let named = all().any(|r| {
        let k = kind(r);
        IAM_TYPES.contains(&k.as_str())
            && [
                "RoleName",
                "UserName",
                "GroupName",
                "PolicyName",
                "ManagedPolicyName",
                "InstanceProfileName",
            ]
            .iter()
            // A policy's name is required, so it does not make the template name IAM resources.
            .filter(|n| k != "AWS::IAM::Policy" || **n != "PolicyName")
            .any(|n| !r["Properties"][*n].is_null())
    });
    if named {
        out.push("CAPABILITY_NAMED_IAM");
    } else if all().any(|r| IAM_TYPES.contains(&kind(r).as_str())) {
        out.push("CAPABILITY_IAM");
    }
    if template.contains_key("Transform")
        || all().any(|r| {
            matches!(
                kind(r).as_str(),
                "AWS::CloudFormation::Stack" | "AWS::Serverless::Application"
            )
        })
    {
        out.push("CAPABILITY_AUTO_EXPAND");
    }
    if all().any(|r| POLICY_TYPES.contains(&kind(r).as_str())) {
        out.push("CAPABILITY_RESOURCE_POLICY");
    }
    out
}
