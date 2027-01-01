//! Runs CloudFront Functions in Node.js, through the functions runtime. `runner.js` gives the
//! code the CloudFront environment.

use bytes::Bytes;
use mcle_engine_crud::CrudEngine;
use mcle_runtime::{Flavor, Functions, FunctionsMode, Invocation};
use mcle_sdk::{error::ErrorKind, CloudError, Host, RequestContext};
use serde_json::{json, Map, Value};
use std::time::Duration;

const RUNNER: &str = include_str!("runner.js");
/// Record types shared with the key value store data plane.
pub(crate) const KVS: &str = "key-value-store";
pub(crate) const KVS_DATA: &str = "key-value-store-data";

pub(crate) struct Run<'a> {
    pub code: &'a str,
    pub runtime: &'a str,
    pub event: &'a Value,
    pub kvs: Value,
    /// The origin ids of the distribution; `None` when there is no distribution to check.
    pub origins: Option<&'a [String]>,
}

pub(crate) struct Ran {
    pub logs: Vec<String>,
    pub micros: u64,
    /// The origin change a helper of the `cloudfront` module asked for.
    pub origin: Value,
    /// What the handler returned, or why it failed.
    pub result: Result<Value, String>,
    pub timed_out: bool,
}

fn unavailable(why: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Internal, why)
        .with_code("TestFunctionFailed")
        .with_status(500)
}

/// The key value store `arn` names, as the runner takes it; null when there is none.
pub(crate) fn key_value_store(host: &Host, ctx: &RequestContext, arn: &str) -> Value {
    let crud = CrudEngine::new(host);
    let account = arn.split(':').nth(4).unwrap_or_default();
    let Some(store) = crud
        .list(&ctx.sandbox, KVS, account)
        .into_iter()
        .find(|r| r.body["ARN"] == arn)
    else {
        return Value::Null;
    };
    let id = store.body["Id"].as_str().unwrap_or_default();
    let data = crud.get(&ctx.sandbox, KVS_DATA, &format!("{account}/{id}"));
    let items = data
        .as_ref()
        .map_or_else(|| Value::Object(Map::new()), |d| d.body["Items"].clone());
    let updated = data
        .as_ref()
        .map_or(store.created, |d| d.updated)
        .unix_timestamp();
    json!({
        "id": id,
        "items": items,
        "created": store.created.unix_timestamp(),
        "updated": updated,
    })
}

pub(crate) async fn run(host: &Host, run: Run<'_>) -> Result<Ran, CloudError> {
    let functions = Functions::of(host);
    if functions.mode == FunctionsMode::Mock {
        return Err(unavailable(
            "MCLE: CloudFront Functions do not run with --functions mock.",
        ));
    }
    let payload = json!({
        "code": run.code,
        "runtime": run.runtime,
        "event": run.event,
        "eventType": run.event["context"]["eventType"],
        "kvs": run.kvs,
        "origins": run.origins,
    });
    let invocation = Invocation {
        function: "cloudfront-functions".into(),
        request_id: host.ids.uuid().to_string(),
        runtime: "nodejs22.x".into(),
        handler: "main".into(),
        // Takes the payload and returns the value, and always runs as a process.
        flavor: Flavor::OpenWhisk,
        files: vec![("main.js".into(), Bytes::from_static(RUNNER.as_bytes()))],
        timeout: Duration::from_secs(5),
        payload: Bytes::from(payload.to_string()),
        ..Default::default()
    };
    let out = functions.invoke(&invocation).await;
    if let Some(kind) = &out.error {
        let detail = String::from_utf8_lossy(&out.payload);
        if kind == "Runtime.InvalidRuntime" {
            return Err(unavailable(format!(
                "MCLE: CloudFront Functions run in Node.js, which could not be started. Install it or set MCLE_NODE. {detail}"
            )));
        }
        return Err(unavailable(format!(
            "MCLE: the function could not be run ({kind}): {detail}"
        )));
    }
    let v: Value = serde_json::from_slice(&out.payload)
        .map_err(|e| unavailable(format!("MCLE: unreadable runner answer: {e}")))?;
    let result = match v["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => v["output"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .ok_or_else(|| "Error: the function did not return an object".to_string()),
    };
    Ok(Ran {
        logs: v["logs"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        micros: v["micros"].as_u64().unwrap_or(0),
        origin: v["origin"].clone(),
        result,
        timed_out: v["timedOut"] == true,
    })
}
