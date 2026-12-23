//! Custom resources: a Lambda function or an SNS topic is told what to do and answers by
//! writing to a one-time URL on MCLE's own endpoint.

use super::*;
use mcle_sdk::{Host, SandboxId};
use std::time::Duration;

pub const TYPE: &str = "AWS::CloudFormation::CustomResource";
pub const PREFIXED: &str = "Custom::*";
/// State namespace of the pending responses, keyed by the secret in their URL.
pub const RESPONSES: &str = "cfn-responses";
/// Path the response URLs live under.
pub const RESPONSE_PATH: &str = "/_aws-cfn-response/";
const DEFAULT_TIMEOUT: i64 = 3600;

pub struct Custom;

/// Takes the answer for `secret`. Only the first one counts, and only for a pending request.
pub fn respond(host: &Host, sandbox: &SandboxId, secret: &str, body: &[u8]) -> bool {
    let Some(mut pending) = host.state.get(RESPONSES, sandbox, secret) else {
        return false;
    };
    let Ok(answer) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let matches = ["StackId", "RequestId", "LogicalResourceId"]
        .iter()
        .all(|k| answer[*k] == pending["request"][*k]);
    if !matches || !pending["response"].is_null() {
        return false;
    }
    pending["response"] = answer;
    host.state.put(RESPONSES, sandbox, secret, pending);
    true
}

/// The `ServiceToken`'s service and resource, if it is a function or topic of this account.
fn service_token(cx: &StackCx, props: &Value) -> Result<(&'static str, String), StackError> {
    let token = text(&props["ServiceToken"]);
    let api = Api(cx);
    let lambda = format!(
        "arn:aws:lambda:{}:{}:function:",
        api.region(),
        api.account()
    );
    let sns = format!("arn:aws:sns:{}:{}:", api.region(), api.account());
    if token.starts_with(&lambda) {
        Ok(("lambda", token))
    } else if token.starts_with(&sns) {
        Ok(("sns", token))
    } else {
        Err(StackError::new(format!(
            "ServiceToken {token} must be the ARN of a Lambda function or SNS topic in this account and region"
        )))
    }
}

fn secret() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

/// What the resource is once its handler said it succeeded.
fn accepted(pending: &Value) -> Result<Physical, StackError> {
    let answer = &pending["response"];
    if answer["Status"] != "SUCCESS" {
        let reason = text(&answer["Reason"]);
        return Err(StackError::new(format!(
            "Received response status [FAILED] from custom resource. Message returned: {reason}"
        )));
    }
    let id = match &answer["PhysicalResourceId"] {
        Value::String(s) if !s.is_empty() => s.clone(),
        _ => return Err(StackError::new("Invalid PhysicalResourceId")),
    };
    if pending["request"]["RequestType"] == "Delete"
        && answer["PhysicalResourceId"] != pending["request"]["PhysicalResourceId"]
    {
        return Err(StackError::new(
            "DELETE attempted to change the PhysicalResourceId",
        ));
    }
    Ok(Physical {
        id,
        attributes: answer["Data"].clone(),
        data: Value::Null,
    })
}

/// The finished progress, or a wait until the handler answers or the time is up.
fn poll(cx: &StackCx, state: Value) -> Result<Progress, StackError> {
    let token = text(&state["secret"]);
    let pending = cx.host.state.get(RESPONSES, &cx.sandbox, &token);
    let Some(pending) = pending else {
        return Err(StackError::new("the custom resource request was lost"));
    };
    if !pending["response"].is_null() {
        cx.host.state.delete(RESPONSES, &cx.sandbox, &token);
        return accepted(&pending).map(Progress::Done);
    }
    let now = cx.host.clock.now().unix_timestamp();
    if now >= state["deadline"].as_i64().unwrap_or(0) {
        cx.host.state.delete(RESPONSES, &cx.sandbox, &token);
        return Err(StackError::new(
            "CloudFormation did not receive a response from your Custom Resource.",
        ));
    }
    Ok(Progress::Wait {
        after: Duration::from_millis(500),
        state,
        physical: None,
    })
}

async fn request(
    cx: &StackCx,
    kind: &str,
    current: Option<&Physical>,
    old: Option<&Value>,
    props: &Value,
) -> Result<Progress, StackError> {
    let (service, target) = service_token(cx, props)?;
    let token = secret();
    let base = cx.host.config().public_base_url;
    let url = format!(
        "{}{RESPONSE_PATH}{}/{token}",
        base.trim_end_matches('/'),
        hex(&cx.sandbox.0)
    );
    let mut event = json!({
        "RequestType": kind,
        "ServiceToken": target,
        "ResponseURL": url,
        "StackId": cx.stack_id,
        "RequestId": uuid::Uuid::new_v4().to_string(),
        "LogicalResourceId": cx.logical_id,
        "ResourceType": cx.type_name,
        "ResourceProperties": props,
    });
    if let Some(p) = current {
        event["PhysicalResourceId"] = json!(p.id);
    }
    if let Some(old) = old {
        event["OldResourceProperties"] = old.clone();
    }
    let timeout = match &props["ServiceTimeout"] {
        Value::Null => DEFAULT_TIMEOUT,
        v => number(v).as_i64().unwrap_or(0).clamp(1, DEFAULT_TIMEOUT),
    };
    let state = json!({
        "secret": token,
        "deadline": cx.host.clock.now().unix_timestamp() + timeout,
    });
    cx.host.state.put(
        RESPONSES,
        &cx.sandbox,
        &token,
        json!({"request": event, "response": null}),
    );
    let api = Api(cx);
    let payload = event.to_string();
    let sent = if service == "lambda" {
        api.raw(
            "lambda",
            "Invoke",
            vec![("FunctionName".into(), target.clone())],
            Vec::new(),
            vec![("X-Amz-Invocation-Type".into(), "RequestResponse".into())],
            event.clone(),
            payload.into_bytes(),
        )
        .await
        .map_err(|e| failed("Lambda", e))
    } else {
        api.raw(
            "sns",
            "Publish",
            Vec::new(),
            Vec::new(),
            Vec::new(),
            json!({"TopicArn": target, "Message": payload}),
            Vec::new(),
        )
        .await
        .map_err(|e| failed("SNS", e))
    };
    let out = match sent {
        Ok(out) => out,
        Err(e) => {
            cx.host.state.delete(RESPONSES, &cx.sandbox, &token);
            return Err(e);
        }
    };
    // A function that failed without answering never will.
    let answered = cx
        .host
        .state
        .get(RESPONSES, &cx.sandbox, &token)
        .is_some_and(|p| !p["response"].is_null());
    let error = out
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("x-amz-function-error"));
    if error && !answered {
        cx.host.state.delete(RESPONSES, &cx.sandbox, &token);
        let body = parsed("Invoke", out.body);
        return Err(StackError::new(format!(
            "Custom resource handler failed without sending a response: {}",
            text(&body["errorMessage"])
        )));
    }
    poll(cx, state)
}

#[async_trait::async_trait]
impl ResourceProvider for Custom {
    fn validate(&self, properties: &Value) -> Result<(), StackError> {
        match properties.get("ServiceToken") {
            Some(_) => Ok(()),
            None => Err(invalid("/ServiceToken", "is required")),
        }
    }

    fn impact(&self, old: &Value, new: &Value) -> Impact {
        if old == new {
            Impact::NoChange
        } else if old["ServiceToken"] != new["ServiceToken"] {
            Impact::Replace
        } else {
            // The handler replaces by answering with another physical id.
            Impact::InPlace
        }
    }

    async fn create(&self, cx: &StackCx, props: Value) -> Result<Progress, StackError> {
        request(cx, "Create", None, None, &props).await
    }

    async fn update(
        &self,
        cx: &StackCx,
        current: &Physical,
        old: Value,
        props: Value,
    ) -> Result<Progress, StackError> {
        request(cx, "Update", Some(current), Some(&old), &props).await
    }

    async fn delete(
        &self,
        cx: &StackCx,
        current: &Physical,
        props: Value,
    ) -> Result<Progress, StackError> {
        request(cx, "Delete", Some(current), None, &props).await
    }

    async fn resume(&self, cx: &StackCx, state: Value) -> Result<Progress, StackError> {
        poll(cx, state)
    }
}
