//! `AWS::Serverless::Function` and `AWS::Serverless::StateMachine`, with their events.

use super::api::Apis;
use super::*;

const PROPERTIES: &[&str] = &[
    "FunctionName",
    "Handler",
    "Runtime",
    "CodeUri",
    "InlineCode",
    "ImageUri",
    "PackageType",
    "Description",
    "MemorySize",
    "Timeout",
    "Role",
    "RolePath",
    "Policies",
    "PermissionsBoundary",
    "AssumeRolePolicyDocument",
    "Environment",
    "Events",
    "Tags",
    "Tracing",
    "DeadLetterQueue",
    "ReservedConcurrentExecutions",
    "Layers",
    "Architectures",
    "EphemeralStorage",
    "AutoPublishAlias",
];

const COPIED: &[&str] = &[
    "FunctionName",
    "Handler",
    "Runtime",
    "PackageType",
    "Description",
    "MemorySize",
    "Timeout",
    "Environment",
    "ReservedConcurrentExecutions",
    "Layers",
    "Architectures",
    "EphemeralStorage",
];

fn managed(name: &str) -> String {
    format!("arn:aws:iam::aws:policy/{name}")
}

fn assume(service: &str) -> Value {
    json!({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Principal": {"Service": [service]}, "Action": ["sts:AssumeRole"]}
    ]})
}

/// Managed policy ARNs and inline documents from a `Policies` property.
fn policies(
    id: &str,
    value: Option<&Value>,
    role: &str,
) -> Result<(Vec<Value>, Vec<Value>), StackError> {
    let entries: Vec<&Value> = match value {
        None => Vec::new(),
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v) => vec![v],
    };
    let (mut arns, mut inline) = (Vec::new(), Vec::new());
    for (i, entry) in entries.iter().enumerate() {
        let mut add = |document: Value| {
            inline.push(json!({
                "PolicyName": format!("{role}Policy{i}"),
                "PolicyDocument": document,
            }));
        };
        match entry {
            Value::String(s) if s.starts_with("arn:") => arns.push(json!(s)),
            // AWS keeps the Lambda execution policies under service-role/.
            Value::String(s) if s.starts_with("AWSLambda") && s.ends_with("ExecutionRole") => {
                arns.push(json!(managed(&format!("service-role/{s}"))));
            }
            Value::String(s) => arns.push(json!(managed(s))),
            Value::Object(o) if o.contains_key("Statement") => add((*entry).clone()),
            Value::Object(o) if o.len() == 1 => {
                let Some((name, parameters)) = o.iter().next() else {
                    continue;
                };
                if name == "Ref" || name.starts_with("Fn::") {
                    arns.push((*entry).clone());
                } else {
                    add(policies::expand(name, parameters).map_err(|e| bad(id, e))?);
                }
            }
            _ => return Err(bad(id, "Property 'Policies' is invalid.")),
        }
    }
    Ok((arns, inline))
}

/// What a function's events need and make.
struct Target<'a> {
    source: &'a Source,
    id: &'a str,
    /// The function, or its alias when one is published.
    name: Value,
    arn: Value,
}

impl Target<'_> {
    fn permission(
        &self,
        out: &mut Out,
        logical_id: &str,
        principal: &str,
        source_arn: Option<Value>,
    ) -> Result<(), StackError> {
        let mut p = json!({
            "Action": "lambda:InvokeFunction",
            "FunctionName": self.name,
            "Principal": principal,
        });
        match source_arn {
            Some(arn) => p["SourceArn"] = arn,
            None => p["SourceAccount"] = reference("AWS::AccountId"),
        }
        out.add(self.source, logical_id, "AWS::Lambda::Permission", p)
    }
}

pub(super) fn function(
    out: &mut Out,
    apis: &mut Apis,
    id: &str,
    source: &Source,
) -> Result<(), StackError> {
    let props = &source.properties;
    only(id, "Function", props, PROPERTIES)?;
    let mut function = Map::new();
    for k in COPIED {
        if let Some(v) = props.get(*k).filter(|v| !v.is_null()) {
            function.insert((*k).into(), v.clone());
        }
    }
    let code = code(id, props)?;
    let image = code.get("ImageUri").is_some();
    if image {
        function.insert("PackageType".into(), json!("Image"));
    } else {
        for k in ["Handler", "Runtime"] {
            required(id, props, k)?;
        }
    }
    function.insert("Code".into(), code.clone());
    if let Some(mode) = props.get("Tracing") {
        function.insert("TracingConfig".into(), json!({ "Mode": mode }));
    }

    let mut tags = vec![json!({"Key": "lambda:createdBy", "Value": "SAM"})];
    if let Some(t) = props.get("Tags") {
        tags.extend(
            object(id, "Tags", t)?
                .iter()
                .map(|(k, v)| json!({"Key": k, "Value": v})),
        );
    }
    function.insert("Tags".into(), Value::Array(tags.clone()));

    let alias = match props.get("AutoPublishAlias") {
        None => None,
        Some(v) => {
            let name = text(id, "AutoPublishAlias", v)?;
            let clean: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
            Some((name.to_string(), format!("{id}Alias{clean}")))
        }
    };
    let target = match &alias {
        Some((_, alias_id)) => Target {
            source,
            id,
            name: reference(alias_id),
            arn: reference(alias_id),
        },
        None => Target {
            source,
            id,
            name: reference(id),
            arn: get_att(id, "Arn"),
        },
    };

    let mut event_policies: Vec<&str> = Vec::new();
    if let Some(events) = props.get("Events") {
        for (event, value) in object(id, "Events", events)? {
            let e = object(id, event, value)?;
            only(id, "event", e, &["Type", "Properties"])?;
            let kind = text(id, "Type", required(id, e, "Type")?)?;
            let empty = json!({});
            let p = object(id, "Properties", e.get("Properties").unwrap_or(&empty))?;
            if let Some(policy) = event_source(out, apis, &target, event, kind, p)? {
                if !event_policies.contains(&policy) {
                    event_policies.push(policy);
                }
            }
        }
    }

    let mut extra: Vec<Value> = Vec::new();
    if let Some(queue) = props.get("DeadLetterQueue") {
        let q = object(id, "DeadLetterQueue", queue)?;
        only(id, "DeadLetterQueue", q, &["Type", "TargetArn"])?;
        let arn = required(id, q, "TargetArn")?;
        let action = match text(id, "Type", required(id, q, "Type")?)? {
            "SQS" => "sqs:SendMessage",
            "SNS" => "sns:Publish",
            other => {
                return Err(bad(
                    id,
                    format_args!("Invalid DeadLetterQueue Type {other}."),
                ))
            }
        };
        function.insert("DeadLetterConfig".into(), json!({ "TargetArn": arn }));
        extra.push(
            json!({"PolicyName": "DeadLetterQueuePolicy", "PolicyDocument": {
                "Version": "2012-10-17",
                "Statement": [{"Effect": "Allow", "Action": [action], "Resource": arn}],
            }}),
        );
    }

    let mut depends = Vec::new();
    match props.get("Role") {
        Some(role) => {
            if props.contains_key("Policies") || props.contains_key("PermissionsBoundary") {
                // SAM ignores them; saying so is better than a role that lacks them.
                return Err(bad(
                    id,
                    "MCLE does not accept Policies or PermissionsBoundary with Role.",
                ));
            }
            function.insert("Role".into(), role.clone());
        }
        None => {
            let role_id = format!("{id}Role");
            let (arns, inline) = policies(id, props.get("Policies"), &role_id)?;
            let mut managed_arns = vec![json!(managed("service-role/AWSLambdaBasicExecutionRole"))];
            if props
                .get("Tracing")
                .is_some_and(|t| t == "Active" || t == "PassThrough")
            {
                managed_arns.push(json!(managed("AWSXrayWriteOnlyAccess")));
            }
            managed_arns.extend(
                event_policies
                    .iter()
                    .map(|p| json!(managed(&format!("service-role/{p}")))),
            );
            managed_arns.extend(arns);
            let assume = props
                .get("AssumeRolePolicyDocument")
                .cloned()
                .unwrap_or_else(|| assume("lambda.amazonaws.com"));
            let mut role = json!({
                "AssumeRolePolicyDocument": assume,
                "ManagedPolicyArns": managed_arns,
                "Tags": tags,
            });
            let all: Vec<Value> = inline.into_iter().chain(extra).collect();
            if !all.is_empty() {
                role["Policies"] = Value::Array(all);
            }
            if let Some(b) = props.get("PermissionsBoundary") {
                role["PermissionsBoundary"] = b.clone();
            }
            if let Some(path) = props.get("RolePath") {
                role["Path"] = path.clone();
            }
            out.add(source, &role_id, "AWS::IAM::Role", role)?;
            function.insert("Role".into(), get_att(&role_id, "Arn"));
            depends.push(json!(role_id));
        }
    }

    if let Some((name, alias_id)) = &alias {
        let version_id = format!("{id}Version{}", digest(&code));
        out.add(
            source,
            &version_id,
            "AWS::Lambda::Version",
            json!({"FunctionName": reference(id)}),
        )?;
        out.resources[&version_id]["DeletionPolicy"] = json!("Retain");
        out.add(
            source,
            alias_id,
            "AWS::Lambda::Alias",
            json!({
                "FunctionName": reference(id),
                "Name": name,
                "FunctionVersion": get_att(&version_id, "Version"),
            }),
        )?;
        out.aliases.insert(format!("{id}.Alias"), alias_id.clone());
        out.aliases.insert(format!("{id}.Version"), version_id);
    }

    let mut resource = json!({"Type": "AWS::Lambda::Function", "Properties": function});
    for (k, v) in &source.rest {
        resource[k] = v.clone();
    }
    match resource.get("DependsOn") {
        None => {}
        Some(Value::Array(a)) => depends.extend(a.clone()),
        Some(one) => depends.push(one.clone()),
    }
    if !depends.is_empty() {
        resource["DependsOn"] = Value::Array(depends);
    }
    out.insert(id, resource)
}

fn code(id: &str, props: &Map<String, Value>) -> Result<Value, StackError> {
    let given: Vec<&str> = ["CodeUri", "InlineCode", "ImageUri"]
        .into_iter()
        .filter(|k| props.get(*k).is_some_and(|v| !v.is_null()))
        .collect();
    // A global CodeUri gives way to code written on the function.
    let pick = ["InlineCode", "ImageUri", "CodeUri"]
        .into_iter()
        .find(|k| given.contains(k))
        .ok_or_else(|| bad(id, "Missing required property 'CodeUri' or 'InlineCode'."))?;
    let v = &props[pick];
    Ok(match pick {
        "InlineCode" => json!({ "ZipFile": v }),
        "ImageUri" => json!({ "ImageUri": v }),
        _ => s3_location(id, v)?,
    })
}

pub(super) fn s3_location(id: &str, v: &Value) -> Result<Value, StackError> {
    let invalid = || {
        bad(
            id,
            "'CodeUri' is not a valid S3 Uri of the form 's3://bucket/key'; package the template first.",
        )
    };
    if let Some(uri) = v.as_str() {
        let rest = uri.strip_prefix("s3://").ok_or_else(invalid)?;
        let (path, version) = match rest.split_once("?versionId=") {
            Some((p, v)) => (p, Some(v)),
            None => (rest, None),
        };
        let (bucket, key) = path.split_once('/').ok_or_else(invalid)?;
        let mut code = json!({"S3Bucket": bucket, "S3Key": key});
        if let Some(version) = version {
            code["S3ObjectVersion"] = json!(version);
        }
        return Ok(code);
    }
    let o = v.as_object().ok_or_else(invalid)?;
    only(id, "CodeUri", o, &["Bucket", "Key", "Version"])?;
    let mut code = json!({
        "S3Bucket": required(id, o, "Bucket")?,
        "S3Key": required(id, o, "Key")?,
    });
    if let Some(version) = o.get("Version") {
        code["S3ObjectVersion"] = version.clone();
    }
    Ok(code)
}

fn copy(into: &mut Value, from: &Map<String, Value>, keys: &[&str]) {
    for k in keys {
        if let Some(v) = from.get(*k) {
            into[*k] = v.clone();
        }
    }
}

/// The rule state of a schedule or pattern event.
fn state(id: &str, p: &Map<String, Value>) -> Result<Option<Value>, StackError> {
    match (p.get("State"), p.get("Enabled")) {
        (Some(_), Some(_)) => Err(bad(id, "State and Enabled cannot both be set.")),
        (Some(s), None) => Ok(Some(s.clone())),
        (None, Some(e)) => Ok(Some(json!(if types_boolean(e) {
            "ENABLED"
        } else {
            "DISABLED"
        }))),
        (None, None) => Ok(None),
    }
}

fn types_boolean(v: &Value) -> bool {
    crate::types::boolean(v)
}

/// The rule behind a `Schedule` or `EventBridgeRule` event, without its target.
pub(super) fn rule(
    id: &str,
    kind: &str,
    p: &Map<String, Value>,
) -> Result<(Value, Map<String, Value>), StackError> {
    let mut rule = json!({});
    let mut target = Map::new();
    if kind == "Schedule" {
        only(
            id,
            "Schedule event",
            p,
            &[
                "Schedule",
                "Name",
                "Description",
                "State",
                "Enabled",
                "Input",
            ],
        )?;
        rule["ScheduleExpression"] = required(id, p, "Schedule")?.clone();
        copy(&mut rule, p, &["Name", "Description"]);
    } else {
        only(
            id,
            "EventBridge rule event",
            p,
            &[
                "Pattern",
                "EventBusName",
                "Input",
                "InputPath",
                "State",
                "Enabled",
                "RuleName",
            ],
        )?;
        rule["EventPattern"] = required(id, p, "Pattern")?.clone();
        if let Some(n) = p.get("RuleName") {
            rule["Name"] = n.clone();
        }
        copy(&mut rule, p, &["EventBusName"]);
    }
    if let Some(s) = state(id, p)? {
        rule["State"] = s;
    }
    for k in ["Input", "InputPath"] {
        if let Some(v) = p.get(k) {
            target.insert(k.into(), v.clone());
        }
    }
    Ok((rule, target))
}

/// One event source; returns the managed policy the function's role needs to poll it.
fn event_source(
    out: &mut Out,
    apis: &mut Apis,
    t: &Target<'_>,
    event: &str,
    kind: &str,
    p: &Map<String, Value>,
) -> Result<Option<&'static str>, StackError> {
    let id = t.id;
    let logical = format!("{id}{event}");
    let permission = format!("{logical}Permission");
    match kind {
        "SQS" | "DynamoDB" | "Kinesis" => {
            let (arn_key, policy) = match kind {
                "SQS" => ("Queue", "AWSLambdaSQSQueueExecutionRole"),
                "DynamoDB" => ("Stream", "AWSLambdaDynamoDBExecutionRole"),
                _ => ("Stream", "AWSLambdaKinesisExecutionRole"),
            };
            let mut known = vec![
                arn_key,
                "BatchSize",
                "Enabled",
                "MaximumBatchingWindowInSeconds",
                "FunctionResponseTypes",
                "FilterCriteria",
            ];
            if kind == "SQS" {
                known.push("ScalingConfig");
            } else {
                known.push("StartingPosition");
                required(id, p, "StartingPosition")?;
            }
            only(id, "event source", p, &known)?;
            let mut mapping = json!({
                "FunctionName": t.name,
                "EventSourceArn": required(id, p, arn_key)?,
            });
            copy(&mut mapping, p, &known[1..]);
            out.add(
                t.source,
                &logical,
                "AWS::Lambda::EventSourceMapping",
                mapping,
            )?;
            return Ok(Some(policy));
        }
        "SNS" => {
            only(
                id,
                "SNS event",
                p,
                &["Topic", "FilterPolicy", "RedrivePolicy"],
            )?;
            let topic = required(id, p, "Topic")?;
            let mut subscription = json!({
                "Protocol": "lambda",
                "TopicArn": topic,
                "Endpoint": t.arn,
            });
            copy(&mut subscription, p, &["FilterPolicy", "RedrivePolicy"]);
            out.add(t.source, &logical, "AWS::SNS::Subscription", subscription)?;
            t.permission(out, &permission, "sns.amazonaws.com", Some(topic.clone()))?;
        }
        "Schedule" | "EventBridgeRule" | "CloudWatchEvent" => {
            let (mut rule, mut target) = rule(id, kind, p)?;
            target.insert("Arn".into(), t.arn.clone());
            target.insert("Id".into(), json!(format!("{logical}LambdaTarget")));
            rule["Targets"] = json!([target]);
            out.add(t.source, &logical, "AWS::Events::Rule", rule)?;
            t.permission(
                out,
                &permission,
                "events.amazonaws.com",
                Some(get_att(&logical, "Arn")),
            )?;
        }
        "S3" => {
            only(id, "S3 event", p, &["Bucket", "Events", "Filter"])?;
            let bucket = required(id, p, "Bucket")?;
            let not_local = || {
                bad(
                    id,
                    "S3 events must reference an AWS::S3::Bucket in the same template.",
                )
            };
            let bucket_id = bucket["Ref"].as_str().ok_or_else(not_local)?;
            let events = match required(id, p, "Events")? {
                Value::Array(a) => a.clone(),
                one => vec![one.clone()],
            };
            let declared = out
                .resources
                .get_mut(bucket_id)
                .filter(|r| r["Type"] == "AWS::S3::Bucket")
                .ok_or_else(not_local)?;
            if !declared["Properties"].is_object() {
                declared["Properties"] = json!({});
            }
            let mut configurations = declared["Properties"]["NotificationConfiguration"]
                ["LambdaConfigurations"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for event in events {
                let mut c = json!({"Event": event, "Function": t.arn});
                copy(&mut c, p, &["Filter"]);
                configurations.push(c);
            }
            declared["Properties"]["NotificationConfiguration"]["LambdaConfigurations"] =
                Value::Array(configurations);
            let mut depends = match declared.get("DependsOn") {
                None => Vec::new(),
                Some(Value::Array(a)) => a.clone(),
                Some(one) => vec![one.clone()],
            };
            depends.push(json!(permission));
            declared["DependsOn"] = Value::Array(depends);
            t.permission(out, &permission, "s3.amazonaws.com", None)?;
        }
        "Api" | "HttpApi" => {
            let permission = apis.route(id, event, kind == "HttpApi", p, &t.arn)?;
            t.permission(
                out,
                &permission.id,
                "apigateway.amazonaws.com",
                Some(permission.source),
            )?;
        }
        other => {
            return Err(bad(
                id,
                format_args!("MCLE does not support the event source type {other}."),
            ))
        }
    }
    Ok(None)
}

pub(super) fn state_machine(
    out: &mut Out,
    _: &mut Apis,
    id: &str,
    source: &Source,
) -> Result<(), StackError> {
    let props = &source.properties;
    only(
        id,
        "StateMachine",
        props,
        &[
            "Definition",
            "DefinitionSubstitutions",
            "Role",
            "RolePath",
            "Policies",
            "PermissionsBoundary",
            "Type",
            "Name",
            "Tags",
            "Events",
        ],
    )?;
    let definition = required(id, props, "Definition")?;
    let mut machine = json!({ "Definition": definition });
    if let Some(v) = props.get("DefinitionSubstitutions") {
        machine["DefinitionSubstitutions"] = v.clone();
    }
    if let Some(v) = props.get("Type") {
        machine["StateMachineType"] = v.clone();
    }
    if let Some(v) = props.get("Name") {
        machine["StateMachineName"] = v.clone();
    }
    let mut tags = vec![json!({"Key": "stateMachine:createdBy", "Value": "SAM"})];
    if let Some(t) = props.get("Tags") {
        tags.extend(
            object(id, "Tags", t)?
                .iter()
                .map(|(k, v)| json!({"Key": k, "Value": v})),
        );
    }
    machine["Tags"] = Value::Array(tags.clone());

    match props.get("Role") {
        Some(role) => {
            if props.contains_key("Policies") || props.contains_key("PermissionsBoundary") {
                return Err(bad(
                    id,
                    "MCLE does not accept Policies or PermissionsBoundary with Role.",
                ));
            }
            machine["RoleArn"] = role.clone();
        }
        None => {
            let role_id = format!("{id}Role");
            let (arns, inline) = policies(id, props.get("Policies"), &role_id)?;
            let mut role = json!({
                "AssumeRolePolicyDocument": assume("states.amazonaws.com"),
                "ManagedPolicyArns": arns,
                "Tags": tags,
            });
            if !inline.is_empty() {
                role["Policies"] = Value::Array(inline);
            }
            if let Some(b) = props.get("PermissionsBoundary") {
                role["PermissionsBoundary"] = b.clone();
            }
            if let Some(path) = props.get("RolePath") {
                role["Path"] = path.clone();
            }
            out.add(source, &role_id, "AWS::IAM::Role", role)?;
            machine["RoleArn"] = get_att(&role_id, "Arn");
        }
    }

    if let Some(events) = props.get("Events") {
        for (event, value) in object(id, "Events", events)? {
            let e = object(id, event, value)?;
            only(id, "event", e, &["Type", "Properties"])?;
            let kind = text(id, "Type", required(id, e, "Type")?)?;
            if !matches!(kind, "Schedule" | "EventBridgeRule" | "CloudWatchEvent") {
                return Err(bad(
                    id,
                    format_args!(
                        "MCLE does not support the state machine event source type {kind}."
                    ),
                ));
            }
            let p = object(id, "Properties", required(id, e, "Properties")?)?;
            let logical = format!("{id}{event}");
            let role_id = format!("{logical}Role");
            out.add(
                source,
                &role_id,
                "AWS::IAM::Role",
                json!({
                    "AssumeRolePolicyDocument": assume("events.amazonaws.com"),
                    "Policies": [{"PolicyName": format!("{role_id}StartExecutionPolicy"), "PolicyDocument": {
                        "Version": "2012-10-17",
                        "Statement": [{"Effect": "Allow", "Action": "states:StartExecution", "Resource": reference(id)}],
                    }}],
                }),
            )?;
            let (mut rule, mut target) = rule(id, kind, p)?;
            target.insert("Arn".into(), reference(id));
            target.insert("Id".into(), json!(format!("{logical}StepFunctionsTarget")));
            target.insert("RoleArn".into(), get_att(&role_id, "Arn"));
            rule["Targets"] = json!([target]);
            out.add(source, &logical, "AWS::Events::Rule", rule)?;
        }
    }

    let mut resource = json!({"Type": "AWS::StepFunctions::StateMachine", "Properties": machine});
    for (k, v) in &source.rest {
        resource[k] = v.clone();
    }
    out.insert(id, resource)
}
