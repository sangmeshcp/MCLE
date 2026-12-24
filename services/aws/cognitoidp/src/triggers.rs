//! Lambda triggers, invoked through the gateway's internal calls (RFC 0012).

use crate::{aws_scope, fail, Cognito, Result};
use bytes::Bytes;
use mcle_engine_directory::{Pool, User};
use mcle_sdk::{Body, CallTarget, CloudId, InternalCall, Principal, RequestContext, Scope};
use serde_json::{json, Value};

impl Cognito {
    /// Runs the pool's `name` trigger and returns its `response`, or null when the pool has none.
    pub(crate) async fn trigger(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        (name, source): (&str, &str),
        client_id: &str,
        user: &User,
        request: Value,
    ) -> Result<Value> {
        let Some(arn) = pool.settings["LambdaConfig"][name].as_str() else {
            return Ok(Value::Null);
        };
        let region = pool.settings["_region"].as_str().unwrap_or_default();
        let account = pool.settings["_account"].as_str().unwrap_or_default();
        let mut request = request;
        let mut attributes = user.attributes.clone();
        attributes.insert("sub".into(), user.id.clone());
        request["userAttributes"] = json!(attributes);
        let event = json!({
            "version": "1",
            "region": region,
            "userPoolId": pool.id,
            "userName": user.username,
            "callerContext": {"awsSdkVersion": "aws-sdk-unknown-unknown", "clientId": client_id},
            "triggerSource": source,
            "request": request,
            "response": {},
        });
        let lambda_failed = |why: &str| {
            fail(
                "UserLambdaValidationException",
                format!("{name} failed with error {why}."),
            )
        };
        let (caller_account, _) = aws_scope(ctx);
        let out = self
            .host
            .invoker()?
            .call(InternalCall {
                cloud: CloudId::AWS,
                target: CallTarget::Op {
                    service: "lambda".into(),
                    op: "Invoke".into(),
                    path_params: vec![("FunctionName".into(), arn.into())],
                },
                sandbox: ctx.sandbox.clone(),
                principal: Principal {
                    cloud: Some(CloudId::AWS),
                    id: format!("arn:aws:iam::{account}:root"),
                    kind: "user".into(),
                    access_key: None,
                    account: Some(account.to_string()),
                    region: Some(region.to_string()),
                    claims: json!({"service": "cognito-idp"}),
                },
                scope: Scope::Aws {
                    account: if account.is_empty() {
                        caller_account
                    } else {
                        account.to_string()
                    },
                    region: region.to_string(),
                },
                query: vec![],
                headers: vec![],
                raw: Bytes::from(event.to_string()),
                body: event,
                origin: crate::arn(ctx, &format!("userpool/{}", pool.id)),
                depth: 1,
            })
            .await
            .map_err(|e| lambda_failed(&e.message))?;
        let body = match out.body {
            Body::Json(v) => v,
            Body::Text { data, .. } => serde_json::from_str(&data).unwrap_or(Value::Null),
            Body::Bytes { data, .. } => serde_json::from_slice(&data).unwrap_or(Value::Null),
            Body::Empty => Value::Null,
        };
        if out
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-amz-function-error"))
        {
            return Err(lambda_failed(
                body["errorMessage"].as_str().unwrap_or("Unhandled"),
            ));
        }
        match &body["response"] {
            Value::Object(o) => Ok(Value::Object(o.clone())),
            _ => Err(fail(
                "InvalidLambdaResponseException",
                format!("{name} returned an invalid response"),
            )),
        }
    }
}
