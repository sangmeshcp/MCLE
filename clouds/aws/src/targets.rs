//! Calls an AWS service makes to another on a customer's behalf: the request for a target ARN or
//! an `aws-sdk` operation, and the principal of the role it runs as.

use base64::Engine as _;
use bytes::Bytes;
use mcle_sdk::{
    Body, CallTarget, CloudError, CloudId, Host, InternalCall, OpOutput, Principal, RequestContext,
    ResourceId, SandboxId, Scope,
};
use serde_json::{json, Value};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// Claim naming the role ARN a principal was given. A service finds a role by the name the ARN
/// ends in, so the evaluator refuses one whose own ARN differs.
pub const ROLE_ARN_CLAIM: &str = "role_arn";

/// Claim naming the service a role is being handed to, on the internal `iam:PassRole` check.
pub const PASSED_TO_CLAIM: &str = "passed_to";

pub struct Call {
    pub service: &'static str,
    pub op: String,
    pub path: Vec<(String, String)>,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    pub raw: Bytes,
}

impl Call {
    pub fn new(service: &'static str, op: &str, body: Value) -> Self {
        Call {
            service,
            op: op.to_string(),
            path: Vec::new(),
            query: Vec::new(),
            headers: Vec::new(),
            body,
            raw: Bytes::new(),
        }
    }
}

/// Who a call is made as and on whose behalf.
pub struct As<'a> {
    pub sandbox: &'a SandboxId,
    pub principal: Principal,
    /// The schedule, pipe or execution that caused the call.
    pub origin: ResourceId,
    pub depth: u8,
}

/// The region and account of an ARN.
pub fn location(arn: &str) -> (String, String) {
    let mut p = arn.split(':').skip(3);
    let region = p.next().unwrap_or_default().to_string();
    let account = p.next().unwrap_or_default().to_string();
    (region, account)
}

/// An ARN as the resource id of a call's origin.
pub fn resource_id(arn: &str) -> ResourceId {
    let (region, account) = location(arn);
    ResourceId::Arn {
        partition: "aws".into(),
        service: arn.split(':').nth(2).unwrap_or_default().into(),
        region,
        account,
        resource: arn.splitn(6, ':').nth(5).unwrap_or_default().into(),
    }
}

/// The session of `role` that `service` (`states`, `cloudformation`, …) acts as. `arn` supplies
/// the region, and the account if the role's ARN has none.
pub fn role_principal(role: &str, service: &str, session: &str, arn: &str) -> Principal {
    let (region, account) = location(arn);
    let account = role
        .split(':')
        .nth(4)
        .filter(|a| !a.is_empty())
        .map_or(account, str::to_string);
    session_principal(role, service, session, account, region)
}

/// As [`role_principal`], for a service that acts in its own account whatever the ARN names.
pub fn session_principal(
    role: &str,
    service: &str,
    session: &str,
    account: String,
    region: String,
) -> Principal {
    let name = role.rsplit('/').next().unwrap_or(role);
    Principal {
        cloud: Some(CloudId::AWS),
        id: format!("arn:aws:sts::{account}:assumed-role/{name}/{session}"),
        kind: "assumed-role".into(),
        access_key: None,
        account: Some(account),
        region: Some(region),
        claims: json!({ "service": service, (ROLE_ARN_CLAIM): role }),
    }
}

/// Runs a call in the region and account of `arn`.
pub async fn invoke(
    host: &Host,
    who: As<'_>,
    arn: &str,
    call: Call,
) -> Result<OpOutput, CloudError> {
    let (region, account) = location(arn);
    let account = match account.is_empty() {
        true => who.principal.account.clone().unwrap_or_default(),
        false => account,
    };
    let region = match region.is_empty() {
        true => who.principal.region.clone().unwrap_or_default(),
        false => region,
    };
    host.invoker()?
        .call(InternalCall {
            cloud: CloudId::AWS,
            target: CallTarget::Op {
                service: call.service.into(),
                op: call.op,
                path_params: call.path,
            },
            sandbox: who.sandbox.clone(),
            principal: who.principal,
            scope: Scope::Aws { account, region },
            query: call.query,
            headers: call.headers,
            body: call.body,
            raw: call.raw,
            origin: who.origin,
            depth: who.depth,
        })
        .await
}

/// The error code and message a client would have been sent.
pub fn error_text(e: &CloudError) -> (String, String) {
    if e.details.get("iamDenied").is_some() {
        return ("AccessDeniedException".into(), e.message.clone());
    }
    let code = match e.code.is_empty() {
        true => crate::default_code(e.kind).to_string(),
        false => e.code.clone(),
    };
    (code, e.message.clone())
}

pub fn lambda_call(function: &str, payload: &Value) -> Call {
    let mut c = Call::new("lambda", "Invoke", payload.clone());
    c.path.push(("FunctionName".into(), function.into()));
    c.raw = Bytes::from(payload.to_string());
    c
}

pub fn response_bytes(out: &OpOutput) -> Bytes {
    match &out.body {
        Body::Json(v) => Bytes::from(v.to_string()),
        Body::Bytes { data, .. } => data.clone(),
        Body::Text { data, .. } => Bytes::from(data.clone()),
        Body::Empty => Bytes::new(),
    }
}

pub fn response_json(out: &OpOutput) -> Value {
    match &out.body {
        Body::Json(v) => v.clone(),
        Body::Bytes { data, .. } => serde_json::from_slice(data).unwrap_or(Value::Null),
        Body::Text { data, .. } => serde_json::from_str(data).unwrap_or(Value::Null),
        Body::Empty => json!({}),
    }
}

/// Asks IAM whether the caller of `ctx` may hand `role` to `service`
/// (`scheduler.amazonaws.com`), for a request that names the role where no manifest can see it.
pub async fn pass_role(
    host: &Host,
    ctx: &RequestContext,
    role: &str,
    service: &str,
) -> Result<(), CloudError> {
    let valid = role.split(':').count() == 6
        && role.split(':').nth(2) == Some("iam")
        && role
            .split(':')
            .nth(5)
            .is_some_and(|r| r.starts_with("role/"));
    if !valid {
        return Err(CloudError::invalid(format!("Invalid role ARN: {role}"))
            .with_code("ValidationException"));
    }
    let mut call = Call::new("iam", "PassRole", Value::Null);
    call.body = json!({
        "RoleArn": role,
        "RoleName": role.rsplit('/').next().unwrap_or_default(),
        "PassedToService": service,
    });
    let mut principal = ctx.principal.clone();
    if !principal.claims.is_object() {
        principal.claims = json!({});
    }
    principal.claims[PASSED_TO_CLAIM] = json!(service);
    let who = As {
        sandbox: &ctx.sandbox,
        principal,
        origin: resource_id(role),
        depth: 1,
    };
    let (region, account) = match &ctx.scope {
        Scope::Aws { region, account } => (region.clone(), account.clone()),
        _ => Default::default(),
    };
    let arn = format!("arn:aws:iam:{region}:{account}:pass-role");
    match invoke(host, who, &arn, call).await {
        Err(e) if e.code == "ValidationError" => Err(e.with_code("ValidationException")),
        other => other.map(|_| ()),
    }
}

/// What a target needs besides its ARN and payload.
#[derive(Default)]
pub struct TargetParams {
    pub message_group_id: Option<String>,
    pub message_dedup_id: Option<String>,
    pub partition_key: Option<String>,
    /// For an event bus.
    pub detail_type: Option<String>,
    pub event_source: Option<String>,
    pub resources: Vec<String>,
    /// Invoke a function without waiting for it.
    pub asynchronous: bool,
    /// Run an express state machine and wait for its result.
    pub synchronous: bool,
    /// `HttpParameters` for an API destination.
    pub http: Value,
}

/// Whether [`target_call`] knows how to deliver to `arn`.
pub fn target_kind(arn: &str) -> Option<&'static str> {
    let p: Vec<&str> = arn.split(':').collect();
    if p.len() < 6 || p[0] != "arn" {
        return None;
    }
    let resource = p[5];
    Some(match p[2] {
        "lambda" if resource == "function" && p.len() >= 7 => "lambda",
        "sqs" => "sqs",
        "sns" => "sns",
        "states" if resource == "stateMachine" && p.len() >= 7 => "states",
        "kinesis" if resource.starts_with("stream/") => "kinesis",
        "firehose" if resource.starts_with("deliverystream/") => "firehose",
        "events" if resource.starts_with("event-bus/") => "events",
        "events" if resource.starts_with("api-destination/") => "apidestination",
        _ => return None,
    })
}

/// The call that delivers `payload` to the resource `arn`.
pub fn target_call(
    public_base: &str,
    arn: &str,
    payload: &str,
    p: &TargetParams,
) -> Result<Call, String> {
    let kind = target_kind(arn).ok_or_else(|| format!("MCLE cannot deliver to {arn}"))?;
    let name = arn.rsplit([':', '/']).next().unwrap_or_default();
    let data = || B64.encode(payload.as_bytes());
    Ok(match kind {
        "lambda" => {
            let mut c = Call::new("lambda", "Invoke", Value::Null);
            c.body = serde_json::from_str(payload).unwrap_or(Value::Null);
            c.raw = Bytes::from(payload.to_string());
            c.path.push(("FunctionName".into(), arn.into()));
            if p.asynchronous {
                c.headers
                    .push(("x-amz-invocation-type".into(), "Event".into()));
            }
            c
        }
        "sqs" => {
            let (_, account) = location(arn);
            let mut body = json!({
                "QueueUrl": format!("{}/{account}/{name}", public_base.trim_end_matches('/')),
                "MessageBody": payload,
            });
            if let Some(g) = &p.message_group_id {
                body["MessageGroupId"] = json!(g);
            }
            if let Some(d) = &p.message_dedup_id {
                body["MessageDeduplicationId"] = json!(d);
            }
            Call::new("sqs", "SendMessage", body)
        }
        "sns" => {
            let mut body = json!({"TopicArn": arn, "Message": payload});
            if let Some(g) = &p.message_group_id {
                body["MessageGroupId"] = json!(g);
            }
            if let Some(d) = &p.message_dedup_id {
                body["MessageDeduplicationId"] = json!(d);
            }
            Call::new("sns", "Publish", body)
        }
        "states" => Call::new(
            "sfn",
            match p.synchronous {
                true => "StartSyncExecution",
                false => "StartExecution",
            },
            json!({"stateMachineArn": arn, "input": payload}),
        ),
        "kinesis" => {
            let key = p
                .partition_key
                .as_deref()
                .ok_or("a partition key is required for a stream target")?;
            Call::new(
                "kinesis",
                "PutRecord",
                json!({"StreamName": name, "PartitionKey": key, "Data": data()}),
            )
        }
        "firehose" => Call::new(
            "firehose",
            "PutRecord",
            json!({"DeliveryStreamName": name, "Record": {"Data": data()}}),
        ),
        "apidestination" => Call::new(
            "events",
            "InvokeApiDestination",
            json!({"ApiDestinationArn": arn, "Payload": payload, "HttpParameters": p.http}),
        ),
        _ => {
            let bus = arn.split_once(":event-bus/").map_or(name, |(_, b)| b);
            let detail: Value = serde_json::from_str(payload).unwrap_or(Value::Null);
            if !detail.is_object() {
                return Err("the detail of an event must be a JSON object".into());
            }
            Call::new(
                "events",
                "PutEvents",
                json!({"Entries": [{
                    "EventBusName": bus,
                    "Source": p.event_source,
                    "DetailType": p.detail_type,
                    "Resources": p.resources,
                    "Detail": payload,
                }]}),
            )
        }
    })
}

/// Why a delivered call did not do its work, for an answer that was not an error.
pub fn undelivered(out: &OpOutput) -> Option<String> {
    if let Some((_, kind)) = out
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-amz-function-error"))
    {
        return Some(format!("the function failed ({kind})"));
    }
    let body = response_json(out);
    ["FailedEntryCount", "FailedPutCount", "FailedRecordCount"]
        .iter()
        .any(|k| body[*k].as_u64().is_some_and(|n| n > 0))
        .then(|| "some entries were not accepted".to_string())
}

/// Changes the case of the first letter of every member name.
pub fn recase(v: &Value, upper: bool) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| {
                    let mut c = k.chars();
                    let k = c.next().map_or_else(String::new, |f| {
                        let f = match upper {
                            true => f.to_ascii_uppercase(),
                            false => f.to_ascii_lowercase(),
                        };
                        format!("{f}{}", c.as_str())
                    });
                    (k, v.clone())
                })
                .collect(),
        ),
        v => v.clone(),
    }
}
