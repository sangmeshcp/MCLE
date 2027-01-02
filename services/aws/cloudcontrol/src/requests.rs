//! Resource requests: what was asked, what became of it, and the work itself.

use crate::call::Api;
use crate::types::{self, Type};
use crate::{invalid, max_results, patch, required};
use mcle_engine_stack::{Impact, Progress, ResourceProvider, StackCx, StackError};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CloudId, Host, RequestContext, Scope, Store};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::task::AbortHandle;

#[derive(Clone)]
struct Requests {
    store: Store<Value>,
    /// The work still running, by request token.
    running: Arc<Mutex<HashMap<String, AbortHandle>>>,
}

pub(crate) struct CloudControl {
    host: Host,
    requests: Requests,
}

fn refused(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub(crate) fn resource_type(body: &Value) -> Result<(&'static str, Type), CloudError> {
    let name = required(body, "TypeName")?;
    types::TYPES
        .iter()
        .find(|(n, _)| *n == name)
        .copied()
        .ok_or_else(|| {
            refused(
                "UnsupportedActionException",
                format!("MCLE's Cloud Control does not support the type {name}"),
            )
        })
}

pub(crate) fn not_found<'a>(
    type_name: &'a str,
    id: &'a str,
) -> impl FnOnce(CloudError) -> CloudError + 'a {
    move |e| match e.kind {
        ErrorKind::NotFound => CloudError::not_found(format!(
            "Resource of type '{type_name}' with identifier '{id}' was not found."
        ))
        .with_code("ResourceNotFoundException"),
        _ => e,
    }
}

fn provider(type_name: &str) -> Result<Arc<dyn ResourceProvider>, CloudError> {
    mcle_engine_stack::published(type_name).ok_or_else(|| {
        refused(
            "UnsupportedActionException",
            format!("{type_name} needs the cloudformation service, which is not running"),
        )
    })
}

/// The `HandlerErrorCode` of a service's own error code.
fn handler_code(code: &str) -> &'static str {
    let has = |parts: &[&str]| parts.iter().any(|p| code.contains(p));
    if has(&[
        "AlreadyExists",
        "AlreadyOwned",
        "ResourceExists",
        "ResourceInUse",
    ]) {
        "AlreadyExists"
    } else if has(&["NotFound", "NoSuch", "NonExistent"]) {
        "NotFound"
    } else if has(&["AccessDenied", "NotAuthorized"]) {
        "AccessDenied"
    } else if has(&["NotEmpty", "Conflict", "InUse", "InvalidState"]) {
        "ResourceConflict"
    } else if has(&["LimitExceeded", "Quota"]) {
        "ServiceLimitExceeded"
    } else if has(&["Validation", "Invalid", "Malformed"]) {
        "InvalidRequest"
    } else {
        "GeneralServiceException"
    }
}

/// Why a request failed.
struct Failure {
    code: &'static str,
    message: String,
    identifier: Option<String>,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Failure {
        Failure {
            code,
            message: message.into(),
            identifier: None,
        }
    }

    fn of(e: CloudError) -> Failure {
        let code = match e.kind {
            ErrorKind::NotFound => "NotFound",
            _ => handler_code(&e.code),
        };
        Failure::new(code, e.message)
    }

    fn handler(e: StackError) -> Failure {
        Failure::new(handler_code(&e.code), e.message)
    }
}

fn key(api: &Api, token: &str) -> String {
    format!("{}/{}/{token}", api.account, api.region)
}

/// The record as a `ProgressEvent`.
fn event(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(o) = out.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    out
}

impl Requests {
    fn running(&self) -> MutexGuard<'_, HashMap<String, AbortHandle>> {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The record, marked failed if the process that was working on it is gone.
    fn record(&self, api: &Api, token: &str) -> Option<Value> {
        let running = self.running();
        let mut record = self.store.get(&api.sandbox, &key(api, token))?;
        if record["OperationStatus"] == "IN_PROGRESS" && !running.contains_key(token) {
            record["OperationStatus"] = json!("FAILED");
            record["ErrorCode"] = json!("InternalFailure");
            record["StatusMessage"] = json!("The request was interrupted");
        }
        Some(record)
    }

    fn all(&self, api: &Api) -> Vec<Value> {
        let prefix = key(api, "");
        self.store
            .list(&api.sandbox, &prefix)
            .into_iter()
            .filter_map(|(k, _)| self.record(api, &k[prefix.len()..]))
            .collect()
    }
}

impl CloudControl {
    pub fn new(host: &Host) -> CloudControl {
        CloudControl {
            host: host.clone(),
            requests: Requests {
                store: Store::new(host.state.clone(), "cloudcontrol-requests"),
                running: Arc::default(),
            },
        }
    }

    pub fn api(&self, ctx: &RequestContext) -> Api {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => Default::default(),
        };
        Api {
            host: self.host.clone(),
            sandbox: ctx.sandbox.clone(),
            principal: ctx.principal.clone(),
            account,
            region,
        }
    }

    fn context(&self, api: &Api, type_name: &str, token: &str) -> StackCx {
        StackCx {
            host: self.host.clone(),
            cloud: CloudId::AWS,
            sandbox: api.sandbox.clone(),
            scope: Scope::Aws {
                account: api.account.clone(),
                region: api.region.clone(),
            },
            principal: api.principal.clone(),
            stack_id: format!(
                "arn:aws:cloudformation:{}:{}:resource-request/{token}",
                api.region, api.account
            ),
            stack_name: "cc".into(),
            logical_id: type_name.rsplit(':').next().unwrap_or_default().into(),
            type_name: type_name.into(),
            generation: 0,
            resumed: false,
            depth: 1,
            extra: Value::Null,
        }
    }

    /// Records the request and starts `work`, which answers with the identifier and the model.
    /// A `ClientToken` seen before answers with the request it made then.
    fn start<F>(
        &self,
        api: &Api,
        body: &Value,
        operation: &str,
        identifier: Option<&str>,
        work: impl FnOnce(String) -> F,
    ) -> Result<Value, CloudError>
    where
        F: Future<Output = Result<(String, Option<Value>), Failure>> + Send + 'static,
    {
        let client = body["ClientToken"].as_str();
        // A digest: the desired state may hold a secret's value.
        let asked = json!([
            operation,
            body["TypeName"],
            identifier,
            body["DesiredState"],
            body["PatchDocument"]
        ]);
        let asked = json!(format!("{:x}", Sha256::digest(asked.to_string())));
        let all = self.requests.all(api);
        if let Some(earlier) = client.and_then(|c| all.iter().find(|r| r["_client"] == c)) {
            if earlier["_asked"] != asked {
                return Err(refused(
                    "ClientTokenConflictException",
                    "The ClientToken was used for a different request",
                ));
            }
            return Ok(json!({"ProgressEvent": event(earlier)}));
        }
        if identifier.is_some()
            && all.iter().any(|r| {
                r["OperationStatus"] == "IN_PROGRESS"
                    && r["TypeName"] == body["TypeName"]
                    && r["Identifier"].as_str() == identifier
            })
        {
            return Err(refused(
                "ConcurrentOperationException",
                "Another operation on the resource is in progress",
            ));
        }
        let token = self.host.ids.uuid().to_string();
        let mut record = json!({
            "TypeName": body["TypeName"],
            "RequestToken": token,
            "Operation": operation,
            "OperationStatus": "IN_PROGRESS",
            "EventTime": self.host.clock.now().unix_timestamp() as f64,
            "_asked": asked,
        });
        if let Some(id) = identifier {
            record["Identifier"] = json!(id);
        }
        if let Some(c) = client {
            record["_client"] = json!(c);
        }
        let stored = key(api, &token);
        let sandbox = api.sandbox.clone();
        let work = work(token.clone());
        let requests = self.requests.clone();
        let mut finished = record.clone();
        let done = token.clone();
        // Held until the handle is in, so the task cannot finish before it is.
        let mut running = self.requests.running();
        self.requests.store.put(&api.sandbox, &stored, &record)?;
        let task = tokio::spawn(async move {
            match work.await {
                Ok((identifier, model)) => {
                    finished["OperationStatus"] = json!("SUCCESS");
                    finished["Identifier"] = json!(identifier);
                    if let Some(m) = model {
                        finished["ResourceModel"] = json!(m.to_string());
                    }
                }
                Err(f) => {
                    finished["OperationStatus"] = json!("FAILED");
                    finished["ErrorCode"] = json!(f.code);
                    finished["StatusMessage"] = json!(f.message);
                    if let Some(id) = f.identifier {
                        finished["Identifier"] = json!(id);
                    }
                }
            }
            let mut running = requests.running();
            if running.remove(&done).is_some() {
                // A sandbox removed meanwhile has nowhere left to keep the answer.
                let _ = requests.store.put(&sandbox, &stored, &finished);
            }
        });
        running.insert(token, task.abort_handle());
        Ok(json!({"ProgressEvent": event(&record)}))
    }

    pub fn create(&self, api: &Api, body: &Value) -> Result<Value, CloudError> {
        let (name, ty) = resource_type(body)?;
        let desired: Value = serde_json::from_str(required(body, "DesiredState")?)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| invalid("DesiredState must be a JSON object"))?;
        let provider = provider(name)?;
        provider
            .validate(&desired)
            .map_err(|e| invalid(e.message))?;
        let api_ = api.clone();
        let cx = |token: &str| self.context(api, name, token);
        self.start(api, body, "CREATE", None, |token| {
            let cx = cx(&token);
            async move {
                let made = match provider.create(&cx, desired).await {
                    Ok(Progress::Done(p)) => p,
                    Ok(Progress::Wait { .. }) => {
                        return Err(Failure::new(
                            "InternalFailure",
                            "the handler did not finish",
                        ))
                    }
                    Err(e) => {
                        let identifier = match &e.physical {
                            Some(p) => Some(types::identifier(&api_, ty, p).await),
                            None => None,
                        };
                        let mut failure = Failure::handler(e);
                        failure.identifier = identifier;
                        return Err(failure);
                    }
                };
                let id = types::identifier(&api_, ty, &made).await;
                let model = types::read(&api_, ty, &id).await.ok().map(|f| f.model());
                Ok((id, model))
            }
        })
    }

    pub fn update(&self, api: &Api, body: &Value) -> Result<Value, CloudError> {
        let (name, ty) = resource_type(body)?;
        let id = required(body, "Identifier")?.to_string();
        let ops = patch::parse(required(body, "PatchDocument")?).map_err(invalid)?;
        let provider = provider(name)?;
        let api_ = api.clone();
        let cx = |token: &str| self.context(api, name, token);
        let identifier = id.clone();
        self.start(api, body, "UPDATE", Some(&identifier), |token| {
            let cx = cx(&token);
            async move {
                let found = types::read(&api_, ty, &id).await.map_err(Failure::of)?;
                if let Some(k) = patch::written(&ops)
                    .into_iter()
                    .find(|k| found.read_only.contains_key(k))
                {
                    return Err(Failure::new(
                        "NotUpdatable",
                        format!("{k} is a read-only property"),
                    ));
                }
                let old = Value::Object(found.properties);
                let mut new = old.clone();
                patch::apply(&mut new, &ops).map_err(|e| Failure::new("InvalidRequest", e))?;
                // What cannot be read back is not asked of an update.
                let mut checked = new.clone();
                if ty == Type::Function && checked.get("Code").is_none() {
                    checked["Code"] = json!({});
                }
                provider.validate(&checked).map_err(Failure::handler)?;
                if provider.impact(&old, &new) == Impact::Replace {
                    return Err(Failure::new(
                        "NotUpdatable",
                        "The change would replace the resource",
                    ));
                }
                provider
                    .update(&cx, &found.physical, old, new)
                    .await
                    .map_err(Failure::handler)?;
                let model = types::read(&api_, ty, &id).await.ok().map(|f| f.model());
                Ok((id, model))
            }
        })
    }

    pub fn delete(&self, api: &Api, body: &Value) -> Result<Value, CloudError> {
        let (name, ty) = resource_type(body)?;
        let id = required(body, "Identifier")?.to_string();
        let provider = provider(name)?;
        let api_ = api.clone();
        let cx = |token: &str| self.context(api, name, token);
        let identifier = id.clone();
        self.start(api, body, "DELETE", Some(&identifier), |token| {
            let cx = cx(&token);
            async move {
                let found = types::read(&api_, ty, &id).await.map_err(Failure::of)?;
                provider
                    .delete(&cx, &found.physical, Value::Object(found.properties))
                    .await
                    .map_err(Failure::handler)?;
                Ok((id, None))
            }
        })
    }

    pub fn status(&self, api: &Api, body: &Value) -> Result<Value, CloudError> {
        let token = required(body, "RequestToken")?;
        let record = self.requests.record(api, token).ok_or_else(|| {
            CloudError::not_found(format!("Request token {token} was not found"))
                .with_code("RequestTokenNotFoundException")
        })?;
        Ok(json!({"ProgressEvent": event(&record)}))
    }

    pub fn history(&self, api: &Api, body: &Value) -> Result<Value, CloudError> {
        let filter = &body["ResourceRequestStatusFilter"];
        let wanted = |r: &Value, member: &str, field: &str| {
            filter[member]
                .as_array()
                .is_none_or(|a| a.is_empty() || a.contains(&r[field]))
        };
        let mut all: Vec<Value> = self
            .requests
            .all(api)
            .iter()
            .filter(|r| {
                wanted(r, "Operations", "Operation")
                    && wanted(r, "OperationStatuses", "OperationStatus")
            })
            .map(event)
            .collect();
        all.sort_by_key(|r| {
            (
                r["EventTime"].as_f64().unwrap_or_default() as i64,
                r["RequestToken"].to_string(),
            )
        });
        if let Some(after) = body["NextToken"].as_str() {
            let seen = all
                .iter()
                .position(|r| r["RequestToken"] == after)
                .ok_or_else(|| invalid("Invalid NextToken"))?;
            all.drain(..=seen);
        }
        let max = max_results(body)?;
        let mut out = json!({});
        if all.len() > max {
            all.truncate(max);
            out["NextToken"] = all[max - 1]["RequestToken"].clone();
        }
        out["ResourceRequestStatusSummaries"] = Value::Array(all);
        Ok(out)
    }

    pub fn cancel(&self, api: &Api, body: &Value) -> Result<Value, CloudError> {
        let answer = self.status(api, body)?;
        let token = required(body, "RequestToken")?;
        let mut running = self.requests.running();
        let Some(task) = running.remove(token) else {
            return Err(refused(
                "ConcurrentModificationException",
                format!(
                    "The request has already finished: {}",
                    answer["ProgressEvent"]["OperationStatus"]
                ),
            ));
        };
        task.abort();
        let stored = key(api, token);
        let mut record = self
            .requests
            .store
            .get(&api.sandbox, &stored)
            .unwrap_or_default();
        record["OperationStatus"] = json!("CANCEL_COMPLETE");
        self.requests.store.put(&api.sandbox, &stored, &record)?;
        Ok(json!({"ProgressEvent": event(&record)}))
    }
}
