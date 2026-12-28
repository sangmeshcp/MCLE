//! What a Task's resource ARN means, and the internal calls that carry it out.

use crate::map::{self, MapRuns};
use mcle_cloud_aws::sdkops::SERVICES;
use mcle_cloud_aws::targets::{
    self, recase, response_bytes as raw_of, response_json as json_of, Call,
};
use mcle_engine_workflow::{TaskCtx, TaskPoll, TaskRunner, WorkflowError};
use mcle_sdk::{CloudError, Host, OpOutput, Principal, ResourceId};
use serde_json::{json, Map, Value};

/// The task descriptor the engine carries, or why the resource is refused.
pub fn resolve(resource: &str) -> Result<Value, String> {
    let refused = || {
        Err(format!(
            "MCLE: the resource {resource:?} has no integration here"
        ))
    };
    let parts: Vec<&str> = resource.split(':').collect();
    if parts.len() < 6 || parts[0] != "arn" {
        return Err(format!("{resource:?} is not an ARN"));
    }
    match (parts[2], parts[5]) {
        ("lambda", "function") if parts.len() >= 7 => {
            return Ok(json!({
                "family": "lambda", "resource": resource, "action": "invoke",
                "resourceType": "lambda", "api": "direct", "pattern": "",
            }))
        }
        ("states", "activity") if parts.len() == 7 => {
            return Ok(json!({ "family": "activity", "resource": resource, "queued": true }))
        }
        ("states", _) if parts[3].is_empty() && parts[4].is_empty() => {}
        _ => return refused(),
    }
    let rest = &parts[5..];
    let (sdk, rest) = match rest.split_first() {
        Some((&"aws-sdk", rest)) => (true, rest),
        _ => (false, rest),
    };
    let [service, action] = rest else {
        return refused();
    };
    let (name, pattern) = match action.split_once('.') {
        Some((a, "waitForTaskToken")) => (a, "token"),
        Some((a, "sync")) => (a, "sync"),
        // `.sync:2` splits at the ARN's own colon, so it never gets here.
        Some(_) => return refused(),
        None => (*action, ""),
    };
    let api: String = {
        let mut c = name.chars();
        c.next()
            .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
            .unwrap_or_default()
    };
    let resource_type = match sdk {
        true => format!("aws-sdk:{service}"),
        false => (*service).to_string(),
    };
    let ok = if sdk {
        pattern != "sync"
            && SERVICES
                .iter()
                .any(|s| s.sdk == *service && s.ops.contains(&api.as_str()))
    } else {
        match (*service, name) {
            ("lambda", "invoke") | ("sqs", "sendMessage") | ("sns", "publish") => pattern != "sync",
            ("events", "putEvents") => pattern != "sync",
            ("dynamodb", "getItem" | "putItem" | "updateItem" | "deleteItem") => pattern.is_empty(),
            ("states", "startExecution") => true,
            _ => false,
        }
    };
    if !ok {
        return refused();
    }
    Ok(json!({
        "family": "service", "resource": resource, "action": action,
        "resourceType": resource_type, "service": service, "api": api, "pattern": pattern,
        "sdk": sdk,
    }))
}

/// `.sync:2` carries a colon, which [`resolve`] sees as one more ARN part.
pub fn resolve_resource(resource: &str) -> Result<Value, String> {
    match resource.strip_suffix(".sync:2") {
        Some(base) if base == "arn:aws:states:::states:startExecution" => {
            let mut t = resolve(&format!("{base}.sync"))?;
            t["pattern"] = json!("sync2");
            t["resource"] = json!(resource);
            t["action"] = json!("startExecution.sync:2");
            Ok(t)
        }
        _ => resolve(resource),
    }
}

pub struct Runner {
    pub host: Host,
    pub runs: MapRuns,
    /// The engine this runner serves, set once it exists and cleared with the facade.
    pub engine: map::Engine,
}

fn fail(error: impl Into<String>, cause: impl Into<String>) -> WorkflowError {
    WorkflowError::new(error, cause)
}

fn invalid_parameters(cause: impl Into<String>) -> WorkflowError {
    fail("States.Runtime", cause)
}

/// The principal tasks of an execution act as.
pub fn role_principal(role: &str, session: &str, arn: &str) -> Principal {
    targets::role_principal(role, "states", session, arn)
}

/// The name of an error a service answered, and its cause.
fn task_error(prefix: &str, e: &CloudError) -> WorkflowError {
    let mut code = if e.code.is_empty() {
        mcle_cloud_aws::default_code(e.kind).to_string()
    } else {
        e.code.clone()
    };
    let mut message = e.message.clone();
    if let Some(d) = e.details.get("iamDenied") {
        let s = |k: &str| d[k].as_str().unwrap_or_default();
        code = "AccessDeniedException".into();
        message = format!(
            "User: {} is not authorized to perform: {} on resource: {}",
            s("principal"),
            s("action"),
            s("resource")
        );
    }
    let code = code.rsplit('.').next().unwrap_or_default();
    let suffix = if code.ends_with("Exception") {
        ""
    } else {
        "Exception"
    };
    fail(
        format!("{prefix}.{code}{suffix}"),
        format!(
            "{message} (Service: {prefix}, Status Code: {})",
            e.http_status
        ),
    )
}

fn required_params(c: Result<Call, String>) -> Result<Call, WorkflowError> {
    c.map_err(invalid_parameters)
}

impl Runner {
    fn map(&self) -> Option<map::Runner<'_>> {
        let engine = self.engine.lock().ok()?.clone()?;
        Some(map::Runner {
            host: &self.host,
            runs: &self.runs,
            engine,
        })
    }

    async fn call(
        &self,
        x: &TaskCtx,
        c: Call,
    ) -> Result<Result<OpOutput, CloudError>, WorkflowError> {
        let who = targets::As {
            sandbox: &x.sandbox,
            principal: role_principal(&x.exec.role, &x.exec.name, &x.exec.id),
            origin: origin(&x.exec.id),
            depth: x.exec.depth.saturating_add(1),
        };
        Ok(targets::invoke(&self.host, who, &x.exec.id, c).await)
    }

    async fn invoke_lambda(
        &self,
        x: &TaskCtx,
        call: Call,
    ) -> Result<(Value, OpOutput), WorkflowError> {
        let out = match self.call(x, call).await? {
            Ok(o) => o,
            Err(e) => return Err(task_error("Lambda", &e)),
        };
        let bytes = raw_of(&out);
        let payload: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) if bytes.is_empty() => Value::Null,
            Err(_) => Value::String(String::from_utf8_lossy(&bytes).into_owned()),
        };
        if out
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-amz-function-error"))
        {
            return Err(fail(
                payload["errorType"].as_str().unwrap_or("Lambda.Unknown"),
                String::from_utf8_lossy(&bytes).into_owned(),
            ));
        }
        Ok((payload, out))
    }

    async fn integrate(
        &self,
        x: &TaskCtx,
        task: &Value,
        input: Value,
    ) -> Result<TaskPoll, WorkflowError> {
        let text = |k: &str| task[k].as_str().unwrap_or_default();
        let pattern = text("pattern");
        let api = text("api");
        let token = pattern == "token";
        if task["family"] == "lambda" {
            let (payload, _) = self
                .invoke_lambda(x, targets::lambda_call(text("resource"), &input))
                .await?;
            return Ok(TaskPoll::Done(Ok(payload)));
        }
        if !input.is_object() {
            return Err(invalid_parameters("Parameters must be a JSON object"));
        }
        let params = input;
        let sdk = task["sdk"] == true;
        let service = text("service");
        let entry = SERVICES.iter().find(|s| match sdk {
            true => s.sdk == service,
            false => {
                s.sdk
                    == match service {
                        "events" => "eventbridge",
                        "states" => "sfn",
                        s => s,
                    }
            }
        });
        let Some(entry) = entry else {
            return Err(invalid_parameters("MCLE: unknown integration"));
        };
        let prefix = match (sdk, entry.service) {
            (true, _) => entry.prefix,
            (false, "sqs") => "SQS",
            (false, "sns") => "SNS",
            (false, "dynamodb") => "DynamoDB",
            (false, "sfn") => "StepFunctions",
            (false, _) => entry.prefix,
        };

        if entry.service == "lambda" {
            // The optimized integration answers with the invocation's metadata.
            let call = required_params(mcle_cloud_aws::sdkops::call(entry, "Invoke", params))?;
            let (payload, out) = self.invoke_lambda(x, call).await?;
            let version = out
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-amz-executed-version"))
                .map(|(_, v)| v.clone());
            let result = json!({
                "ExecutedVersion": version, "Payload": payload, "StatusCode": out.status,
            });
            return Ok(self.answered(token, sdk, result));
        }

        let call = required_params(mcle_cloud_aws::sdkops::call(entry, api, params))?;
        let out = match self.call(x, call).await? {
            Ok(o) => o,
            Err(e) => return Err(task_error(prefix, &e)),
        };
        let result = match (entry.service, api) {
            ("s3", "GetObject") => {
                let mut o = Map::new();
                o.insert(
                    "Body".into(),
                    Value::String(String::from_utf8_lossy(&raw_of(&out)).into_owned()),
                );
                for (k, v) in &out.headers {
                    let name = match k.to_ascii_lowercase().as_str() {
                        "etag" => "ETag",
                        "content-type" => "ContentType",
                        _ => continue,
                    };
                    o.insert(name.into(), Value::String(v.clone()));
                }
                Value::Object(o)
            }
            ("s3", _) => {
                let etag = out
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("etag"));
                etag.map_or_else(|| json!({}), |(_, v)| json!({ "ETag": v }))
            }
            ("sfn", _) => recase(&json_of(&out), true),
            _ => json_of(&out),
        };
        if api == "PutEvents" && result["FailedEntryCount"].as_u64().unwrap_or(0) > 0 {
            return Err(fail("EventBridge.FailedEntry", result.to_string()));
        }
        if !sdk && entry.service == "sfn" && pattern.starts_with("sync") {
            return Ok(TaskPoll::Again {
                after_ms: 0,
                state: result,
            });
        }
        Ok(self.answered(token, sdk, result))
    }

    /// The optimized integrations add the response's metadata to the result.
    fn answered(&self, token: bool, sdk: bool, mut result: Value) -> TaskPoll {
        if !sdk && result.is_object() {
            let status = result["StatusCode"].as_u64().unwrap_or(200);
            result["SdkHttpMetadata"] = json!({ "HttpStatusCode": status });
            result["SdkResponseMetadata"] = json!({ "RequestId": self.host.ids.uuid() });
        }
        match token {
            true => TaskPoll::Await {
                submitted: Some(result),
            },
            false => TaskPoll::Done(Ok(result)),
        }
    }

    async fn nested(
        &self,
        x: &TaskCtx,
        task: &Value,
        state: Value,
    ) -> Result<TaskPoll, WorkflowError> {
        // Real time, so a fixed clock does not turn the wait into a busy loop.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let call = Call::new(
            "sfn",
            "DescribeExecution",
            json!({ "executionArn": state["ExecutionArn"] }),
        );
        let out = match self.call(x, call).await? {
            Ok(o) => o,
            Err(e) => return Err(task_error("StepFunctions", &e)),
        };
        let described = json_of(&out);
        if described["status"] == "RUNNING" {
            return Ok(TaskPoll::Again { after_ms: 0, state });
        }
        let mut result = recase(&described, true);
        if described["status"] != "SUCCEEDED" {
            return Err(fail("States.TaskFailed", result.to_string()));
        }
        if task["pattern"] == "sync2" {
            for key in ["Input", "Output"] {
                if let Some(v) = result[key]
                    .as_str()
                    .and_then(|s| serde_json::from_str(s).ok())
                {
                    result[key] = v;
                }
            }
        }
        Ok(TaskPoll::Done(Ok(result)))
    }
}

pub fn origin(execution_arn: &str) -> ResourceId {
    targets::resource_id(execution_arn)
}

#[async_trait::async_trait]
impl TaskRunner for Runner {
    async fn start(&self, x: &TaskCtx, task: &Value, input: Value) -> TaskPoll {
        if task["family"] == "map" {
            return match self.map() {
                Some(m) => m.run(x, task, input).await,
                None => TaskPoll::Done(Err(invalid_parameters("MCLE: the server is stopping"))),
            };
        }
        self.integrate(x, task, input)
            .await
            .unwrap_or_else(|e| TaskPoll::Done(Err(e)))
    }

    async fn poll(&self, x: &TaskCtx, task: &Value, state: Value) -> TaskPoll {
        self.nested(x, task, state)
            .await
            .unwrap_or_else(|e| TaskPoll::Done(Err(e)))
    }
}
