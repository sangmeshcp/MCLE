//! `TestFunction`, and the checks made on function code and configuration.

use crate::{err, jsfn, rules, CloudFront};
use base64::Engine as _;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const MAX_CODE: usize = 10 * 1024;
const RUNTIMES: [&str; 2] = ["cloudfront-js-1.0", "cloudfront-js-2.0"];

fn invalid(msg: impl Into<String>) -> CloudError {
    err(400, "InvalidArgument", msg)
}

/// The code of a function stage.
pub(crate) fn decoded(stage: &Value) -> Option<String> {
    base64::engine::general_purpose::STANDARD
        .decode(crate::str_of(stage, "Code"))
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
}

/// The ARN of the key value store a function configuration names.
pub(crate) fn associated_store(config: &Value) -> Option<String> {
    crate::items(
        &config["KeyValueStoreAssociations"],
        "KeyValueStoreAssociation",
    )
    .first()
    .and_then(|a| a["KeyValueStoreARN"].as_str().map(String::from))
}

impl CloudFront {
    pub(crate) fn check_function(
        &self,
        ctx: &RequestContext,
        config: &Value,
        code: &Value,
    ) -> Result<(), CloudError> {
        let runtime = crate::str_of(config, "Runtime");
        if !RUNTIMES.contains(&runtime) {
            return Err(invalid(format!(
                "Runtime must be {} or {}.",
                RUNTIMES[0], RUNTIMES[1]
            )));
        }
        let code = base64::engine::general_purpose::STANDARD
            .decode(code.as_str().unwrap_or_default())
            .map_err(|_| invalid("FunctionCode is not base64."))?;
        if code.len() > MAX_CODE {
            return Err(err(
                413,
                "FunctionSizeLimitExceeded",
                "The function is larger than 10 KB.",
            ));
        }
        let stores = crate::items(
            &config["KeyValueStoreAssociations"],
            "KeyValueStoreAssociation",
        );
        if stores.is_empty() {
            return Ok(());
        }
        if runtime != RUNTIMES[1] {
            return Err(invalid(
                "Key value stores can only be associated with cloudfront-js-2.0 functions.",
            ));
        }
        let arn = associated_store(config).unwrap_or_default();
        if stores.len() > 1 {
            return Err(invalid("A function takes one key value store."));
        }
        if jsfn::key_value_store(&self.host, ctx, &arn).is_null() {
            return Err(err(
                404,
                "EntityNotFound",
                "The key value store entity was not found.",
            ));
        }
        Ok(())
    }

    pub(crate) async fn test_function(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let name = input.param("Name").unwrap_or_default();
        let req = &input.body["TestFunctionRequest"];
        let stage = req["Stage"].as_str().unwrap_or("DEVELOPMENT");
        if !["DEVELOPMENT", "LIVE"].contains(&stage) {
            return Err(invalid("Stage must be DEVELOPMENT or LIVE."));
        }
        let rec = self.function_record(ctx, name)?;
        let current = Self::stage(&rec, stage)?;
        if crate::if_match(input) != current["ETag"].as_str() {
            return Err(err(
                400,
                "InvalidIfMatchVersion",
                "The If-Match version is missing or not valid for the resource.",
            ));
        }
        let event: Value = base64::engine::general_purpose::STANDARD
            .decode(req["EventObject"].as_str().unwrap_or_default())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(|| invalid("EventObject is not a JSON event object."))?;
        let event_type = event["context"]["eventType"].as_str().unwrap_or_default();
        let shaped = event["version"] == "1.0"
            && match event_type {
                "viewer-request" => event["request"].is_object(),
                "viewer-response" => event["request"].is_object() && event["response"].is_object(),
                _ => false,
            };
        if !shaped {
            return Err(invalid(
                "EventObject needs version \"1.0\", context.eventType viewer-request or viewer-response, and the request (and response) of that event.",
            ));
        }
        let code = decoded(current)
            .ok_or_else(|| err(500, "TestFunctionFailed", "The function code is not UTF-8."))?;
        let config = &current["Config"];
        let kvs = associated_store(config).map_or(Value::Null, |arn| {
            jsfn::key_value_store(&self.host, ctx, &arn)
        });
        let ran = jsfn::run(
            &self.host,
            jsfn::Run {
                code: &code,
                runtime: crate::str_of(config, "Runtime"),
                event: &event,
                kvs,
                origins: None,
            },
        )
        .await?;
        let checked = ran
            .result
            .and_then(|v| rules::check_returned(&event, v))
            .map(|returned| {
                let mut out = match returned {
                    rules::Returned::Request(r) => json!({ "request": r }),
                    rules::Returned::Response(r) => json!({ "response": r }),
                };
                if !ran.origin.is_null() {
                    out["origin"] = ran.origin.clone();
                }
                out.to_string()
            });
        // Percent of the millisecond a function may use at the edge, as measured here.
        let utilization = if ran.timed_out {
            100
        } else {
            (ran.micros / 10).clamp(1, 100)
        };
        let mut result = json!({
            "FunctionSummary": Self::function_summary(ctx, &rec, stage)?,
            "ComputeUtilization": utilization.to_string(),
            "FunctionExecutionLogs": { "member": ran.logs },
            "FunctionErrorMessage": "",
            "FunctionOutput": "",
        });
        match checked {
            Ok(output) => result["FunctionOutput"] = json!(output),
            Err(message) => {
                result["FunctionErrorMessage"] = json!(format!(
                    "The CloudFront function associated with the CloudFront distribution is invalid or could not run. {message}"
                ));
            }
        }
        Ok(crate::document(200, "TestResult", &result))
    }
}
