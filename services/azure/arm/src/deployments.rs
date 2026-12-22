//! Template deployments at resource group scope. Each deployment is a stack of the shared
//! engine; redeploying a name replaces its history and `PUT`s every resource again.

use crate::expr::invalid;
use crate::template::{unsupported, Bound, Deployment, CLEANUP};
use crate::{gen, param, rg_id, types, Arm, RG};
use mcle_engine_stack::{
    Impact, Loader, NewStack, OnFailure, Physical, Progress, ResourceProvider, Stack, StackCx,
    StackEngine, StackError, StackStatus, Template,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CallTarget, CloudError, CloudId, Host, OpId, OpInput, OpOutput, RequestContext, SandboxId,
    Scope,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

const STACK_TYPE: &str = types::DEPLOYMENT;
/// The version a `Complete` mode deletion names; MCLE's services take any.
const CLEANUP_API_VERSION: &str = "2021-04-01";

struct ArmLoader;

fn bound(source: &Value) -> Result<Bound, StackError> {
    let d = &source["deployment"];
    let field = |k: &str| d[k].as_str().unwrap_or_default().to_string();
    Bound::new(
        source.clone(),
        Deployment {
            name: field("name"),
            subscription: field("subscription"),
            tenant: field("tenant"),
            group: field("group"),
            location: field("location"),
            tags: d["tags"].clone(),
        },
    )
}

impl Loader for ArmLoader {
    fn stack_type(&self) -> &'static str {
        STACK_TYPE
    }

    fn load(&self, _: &SandboxId, stack: &Stack) -> Result<Arc<dyn Template>, StackError> {
        Ok(Arc::new(bound(&stack.source)?))
    }
}

pub fn engine(host: &Host) -> Arc<StackEngine> {
    let engine = StackEngine::new(host, CloudId::AZURE, "arm", Arc::new(ArmLoader));
    for t in types::TYPES {
        engine.register(t.name, Arc::new(Rest));
    }
    engine.register(CLEANUP, Arc::new(Rest));
    engine
}

/// A resource is its own `PUT`, made as the deployment's caller.
struct Rest;

async fn call(
    cx: &StackCx,
    method: &str,
    id: &str,
    api_version: &str,
    body: Value,
) -> Result<OpOutput, CloudError> {
    let target = CallTarget::Rest {
        method: method.into(),
        path: id.into(),
    };
    let headers = vec![("content-type".into(), "application/json".into())];
    let query = vec![("api-version".into(), api_version.into())];
    cx.invoke(target, query, headers, body, Default::default())
        .await
}

fn refused(e: CloudError) -> StackError {
    // The code a client making this call itself would have been given.
    let code = if e.details.get("iamDenied").is_some() {
        "AuthorizationFailed".into()
    } else if e.code.is_empty() {
        format!("{:?}", e.kind)
    } else {
        e.code.clone()
    };
    StackError::new(format!("{code}: {}", e.message)).with_code(code)
}

fn json_of(out: OpOutput) -> Value {
    match out.body {
        mcle_sdk::Body::Json(v) => v,
        mcle_sdk::Body::Text { data, .. } => serde_json::from_str(&data).unwrap_or_default(),
        _ => Value::Null,
    }
}

/// What the resource's own view says about it now.
fn settled(id: &str, api_version: &str, view: Value) -> Result<Progress, StackError> {
    let physical = Physical {
        id: id.to_string(),
        attributes: view.clone(),
        data: Value::Null,
    };
    match view["properties"]["provisioningState"].as_str() {
        None | Some("Succeeded") => Ok(Progress::Done(physical)),
        Some(state @ ("Failed" | "Canceled")) => {
            let why = view["properties"]["error"]["details"][0]["message"]
                .as_str()
                .unwrap_or_default();
            Err(
                StackError::new(format!("the resource ended as {state}. {why}"))
                    .with_physical(physical),
            )
        }
        Some(_) => Ok(Progress::Wait {
            after: Duration::from_millis(100),
            state: json!({"id": id, "apiVersion": api_version}),
            physical: Some(Box::new(physical)),
        }),
    }
}

async fn read(cx: &StackCx, id: &str, api_version: &str) -> Result<Progress, StackError> {
    let out = call(cx, "GET", id, api_version, Value::Null)
        .await
        .map_err(refused)?;
    settled(id, api_version, json_of(out))
}

async fn put(cx: &StackCx, props: &Value) -> Result<Progress, StackError> {
    let id = props["id"].as_str().unwrap_or_default();
    let version = props["apiVersion"].as_str().unwrap_or_default();
    if id == CLEANUP {
        for id in props["delete"].as_array().into_iter().flatten() {
            let id = id.as_str().unwrap_or_default();
            match call(cx, "DELETE", id, CLEANUP_API_VERSION, Value::Null).await {
                Err(e) if e.kind != ErrorKind::NotFound => return Err(refused(e)),
                _ => {}
            }
        }
        return Ok(Progress::Done(Physical {
            id: CLEANUP.into(),
            ..Default::default()
        }));
    }
    let out = call(cx, "PUT", id, version, props["body"].clone())
        .await
        .map_err(refused)?;
    // A long-running PUT answers with the state so far; otherwise the resource is read back,
    // as `reference` shows it.
    match settled(id, version, json_of(out))? {
        Progress::Done(_) => read(cx, id, version).await,
        wait => Ok(wait),
    }
}

#[async_trait::async_trait]
impl ResourceProvider for Rest {
    /// The template checked every member against the type before this.
    fn validate(&self, _: &Value) -> Result<(), StackError> {
        Ok(())
    }

    fn impact(&self, _: &Value, _: &Value) -> Impact {
        Impact::InPlace
    }

    async fn create(&self, cx: &StackCx, props: Value) -> Result<Progress, StackError> {
        put(cx, &props).await
    }

    async fn update(
        &self,
        cx: &StackCx,
        _: &Physical,
        _: Value,
        props: Value,
    ) -> Result<Progress, StackError> {
        put(cx, &props).await
    }

    /// Deployment history is deleted without touching what it made.
    async fn delete(
        &self,
        _: &StackCx,
        current: &Physical,
        _: Value,
    ) -> Result<Progress, StackError> {
        Ok(Progress::Done(current.clone()))
    }

    async fn resume(&self, cx: &StackCx, state: Value) -> Result<Progress, StackError> {
        let id = state["id"].as_str().unwrap_or_default();
        read(cx, id, state["apiVersion"].as_str().unwrap_or_default()).await
    }
}

/// An unsupported feature is a gap in the emulator, which `--strict` must see.
fn refuse(e: StackError) -> CloudError {
    let kind = if e.code == "InvalidTemplateDeployment" {
        ErrorKind::NotImplemented
    } else {
        ErrorKind::InvalidArgument
    };
    let mut out = CloudError::new(kind, e.message).with_code(e.code);
    out.http_status = 400;
    out
}

fn missing(name: &str) -> CloudError {
    CloudError::not_found(format!("Deployment '{name}' could not be found."))
        .with_code("DeploymentNotFound")
}

fn active(name: &str) -> CloudError {
    CloudError::conflict(format!(
        "The deployment with resource name '{name}' is still active and can not be changed."
    ))
    .with_code("DeploymentActive")
}

fn state_of(s: &Stack) -> &'static str {
    match s.status {
        StackStatus::CreateComplete => "Succeeded",
        x if x.in_progress() => "Running",
        _ if s.settings["cancelled"] == true => "Canceled",
        _ => "Failed",
    }
}

fn view(s: &Stack) -> Value {
    let state = state_of(s);
    let mut properties = json!({
        "provisioningState": state,
        "mode": s.extra["mode"],
        "parameters": s.extra["parameters"],
        "timestamp": s.updated.clone().unwrap_or_else(|| s.created.clone()),
        "correlationId": s.extra["correlationId"],
    });
    if state == "Succeeded" {
        properties["outputs"] = Value::Object(
            s.outputs
                .iter()
                .map(|o| {
                    let mut out = json!({"type": o.description});
                    if !o.value.is_null() {
                        out["value"] = o.value.clone();
                    }
                    (o.key.clone(), out)
                })
                .collect(),
        );
    }
    let made: Vec<Value> = s
        .resources
        .values()
        .filter(|r| r.decl.type_name != CLEANUP)
        .filter_map(|r| r.physical.as_ref().map(|p| json!({"id": p.id})))
        .collect();
    properties["outputResources"] = json!(made);
    let mut providers: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for r in s.resources.values() {
        if let Some((namespace, rest)) = r.decl.type_name.split_once('/') {
            if r.decl.type_name != CLEANUP {
                providers.entry(namespace).or_default().insert(rest);
            }
        }
    }
    properties["providers"] = providers
        .into_iter()
        .map(|(namespace, types)| {
            let types: Vec<Value> = types.iter().map(|t| json!({"resourceType": t})).collect();
            json!({"namespace": namespace, "resourceTypes": types})
        })
        .collect();
    if state == "Failed" {
        let details: Vec<Value> = s
            .resources
            .values()
            .filter(|r| r.status.ends_with("_FAILED"))
            .map(|r| json!({"code": "ResourceDeploymentFailure", "target": r.decl.logical_id, "message": r.reason}))
            .collect();
        let message = if details.is_empty() {
            s.reason.clone()
        } else {
            "At least one resource deployment operation failed. Please list deployment \
             operations for details."
                .into()
        };
        properties["error"] =
            json!({"code": "DeploymentFailed", "message": message, "details": details});
    }
    let mut out = json!({
        "id": s.extra["id"],
        "name": s.name,
        "type": STACK_TYPE,
        "properties": properties,
    });
    if !s.extra["tags"].is_null() {
        out["tags"] = s.extra["tags"].clone();
    }
    out
}

fn operations(s: &Stack) -> Vec<Value> {
    let id = s.extra["id"].as_str().unwrap_or_default();
    s.resources
        .values()
        .filter(|r| !r.status.is_empty() && r.decl.type_name != CLEANUP)
        .map(|r| {
            let operation = crate::template::operation_id(id, &r.decl.logical_id);
            let state = if r.status.ends_with("_COMPLETE") {
                "Succeeded"
            } else if r.status.ends_with("_FAILED") {
                "Failed"
            } else {
                "Running"
            };
            let mut properties = json!({
                "provisioningOperation": "Create",
                "provisioningState": state,
                "timestamp": r.updated,
                "targetResource": {
                    "id": r.decl.logical_id,
                    "resourceType": r.decl.type_name,
                    "resourceName": r.decl.logical_id.rsplit('/').next(),
                },
            });
            if state == "Failed" {
                properties["statusCode"] = json!("BadRequest");
                properties["statusMessage"] = json!({"error": {"message": r.reason}});
            } else if state == "Succeeded" {
                properties["statusCode"] = json!("OK");
            }
            json!({
                "id": format!("{id}/operations/{operation}"),
                "operationId": operation,
                "properties": properties,
            })
        })
        .collect()
}

/// A deployment request, checked in full.
struct Submission {
    source: Value,
    extra: Value,
    bound: Bound,
}

impl Arm {
    pub(crate) fn forget_deployments(&self, sb: &SandboxId, group: &str) {
        let prefix = format!("{group}/providers/");
        for s in self.deployments.list(sb) {
            if s.id.starts_with(&prefix) {
                self.deployments.forget(sb, &s.id);
            }
        }
    }

    fn submission(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        name: &str,
        id: &str,
    ) -> Result<Submission, CloudError> {
        let sub = param(input, "subscriptionId")?;
        let rg = param(input, "resourceGroupName")?;
        let key = rg_id(sub, rg).to_ascii_lowercase();
        let group = self
            .engine
            .get(&ctx.sandbox, RG, &key)
            .ok_or_else(|| Self::rg_not_found(rg))?;
        let properties = input.body["properties"]
            .as_object()
            .ok_or_else(|| refuse(invalid("the request has no properties")))?;
        for k in properties.keys() {
            let ok = match k.as_str() {
                "mode" | "template" | "parameters" | "expressionEvaluationOptions" => true,
                "debugSetting" => properties[k]["detailLevel"]
                    .as_str()
                    .is_none_or(|l| l.eq_ignore_ascii_case("none")),
                _ => properties[k].is_null(),
            };
            if !ok {
                return Err(refuse(unsupported(format_args!("'{k}'"))));
            }
        }
        let template = match properties.get("template") {
            Some(Value::String(s)) => {
                serde_json::from_str(s).map_err(|_| refuse(invalid("the template is not JSON")))?
            }
            Some(t) if t.is_object() => t.clone(),
            _ => return Err(refuse(invalid("an inline template is required"))),
        };
        let mode = match properties.get("mode").and_then(Value::as_str) {
            Some(m) if m.eq_ignore_ascii_case("Incremental") => "Incremental",
            Some(m) if m.eq_ignore_ascii_case("Complete") => "Complete",
            _ => return Err(refuse(invalid("mode must be Incremental or Complete"))),
        };
        let Scope::Azure { tenant, .. } = &ctx.scope else {
            return Err(CloudError::internal("not an Azure request"));
        };
        let mut source = json!({
            "template": template,
            "parameters": properties.get("parameters").cloned().unwrap_or(json!({})),
            "delete": [],
            "deployment": {
                "name": name,
                "subscription": sub,
                "tenant": tenant.to_string(),
                "group": rg,
                "location": group.body["location"],
                "tags": group.body["tags"],
            },
        });
        let mut checked = bound(&source).map_err(refuse)?;
        self.deployments.check(&checked).map_err(refuse)?;
        if mode == "Complete" {
            let declared = checked.declared();
            let delete: Vec<Value> = self
                .resources(ctx, &format!("{key}/"))
                .iter()
                .filter(|r| {
                    !declared
                        .iter()
                        .any(|d| d.logical_id.eq_ignore_ascii_case(&r.id))
                })
                .map(|r| r.body["id"].clone())
                .collect();
            source["delete"] = json!(delete);
            checked = bound(&source).map_err(refuse)?;
        }
        let extra = json!({
            "id": id,
            "mode": mode,
            "parameters": checked.parameters().map_err(refuse)?,
            "tags": input.body["tags"],
            "correlationId": ctx.request_id,
        });
        Ok(Submission {
            source,
            extra,
            bound: checked,
        })
    }

    fn what_if(&self, ctx: &RequestContext, submitted: &Submission) -> Value {
        let cleared = submitted.source["delete"].clone();
        let mut changes: Vec<Value> = Vec::new();
        for d in submitted.bound.declared() {
            if d.type_name == CLEANUP {
                continue;
            }
            let key = d.logical_id.to_ascii_lowercase();
            let exists = self
                .engine
                .list_all_with_id_prefix(&ctx.sandbox, &key)
                .iter()
                .any(|r| r.id == key);
            // MCLE does not compare properties: an existing resource is redeployed.
            let change = if exists { "Deploy" } else { "Create" };
            changes.push(json!({"resourceId": d.logical_id, "changeType": change}));
        }
        for id in cleared.as_array().into_iter().flatten() {
            changes.push(json!({"resourceId": id, "changeType": "Delete"}));
        }
        json!({"status": "Succeeded", "properties": {"changes": changes}})
    }

    /// Deployments named through the generic resource operations, as a client joining an empty
    /// parent path does (`Microsoft.Resources//deployments/{name}`). The generic handler must
    /// never store one: it would look deployed.
    pub(crate) fn generic_deployment(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        use gen::op::*;
        let path: Vec<&str> = input
            .param("resourcePath")?
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let [namespace, kind, rest @ ..] = path.as_slice() else {
            return None;
        };
        if !format!("{namespace}/{kind}").eq_ignore_ascii_case(STACK_TYPE) {
            return None;
        }
        let op = match (op, rest) {
            (RESOURCES_CREATE_OR_UPDATE, [_]) => DEPLOYMENTS_CREATE_OR_UPDATE,
            (RESOURCES_GET, [_]) => DEPLOYMENTS_GET,
            (RESOURCES_GET, []) => DEPLOYMENTS_LIST_BY_RESOURCE_GROUP,
            (RESOURCES_CHECK_EXISTENCE, [_]) => DEPLOYMENTS_CHECK_EXISTENCE,
            (RESOURCES_DELETE, [_]) => DEPLOYMENTS_DELETE,
            _ => return Some(Err(CloudError::not_implemented(&ctx.service, &ctx.op))),
        };
        let mut input = input.clone();
        if let [name] = rest {
            input
                .path_params
                .push(("deploymentName".into(), name.to_string()));
        }
        Some(self.deployment(ctx, op, &input))
    }

    pub(crate) fn deployment(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        use gen::op::*;
        let sb = &ctx.sandbox;
        let engine = &self.deployments;
        // Deployments left unfinished by a state import carry on.
        engine.resume_pending(sb);
        let sub = param(input, "subscriptionId")?;
        let rg = param(input, "resourceGroupName")?;
        let group = rg_id(sub, rg);
        let prefix = format!("{group}/providers/{STACK_TYPE}/").to_ascii_lowercase();
        if op == DEPLOYMENTS_LIST_BY_RESOURCE_GROUP {
            if self
                .engine
                .get(sb, RG, &group.to_ascii_lowercase())
                .is_none()
            {
                return Err(Self::rg_not_found(rg));
            }
            let value: Vec<Value> = engine
                .list(sb)
                .iter()
                .filter(|s| s.id.starts_with(&prefix))
                .map(view)
                .collect();
            return Ok(OpOutput::json(json!({ "value": value })));
        }
        let name = param(input, "deploymentName")?;
        let key = format!("{prefix}{}", name.to_ascii_lowercase());
        let id = format!("{group}/providers/{STACK_TYPE}/{name}");
        let existing = engine.get(sb, &key);
        let found = || existing.clone().ok_or_else(|| missing(name));
        Ok(match op {
            DEPLOYMENTS_CREATE_OR_UPDATE => {
                if existing.as_ref().is_some_and(|s| s.status.in_progress()) {
                    return Err(active(name));
                }
                let submitted = self.submission(ctx, input, name, &id)?;
                engine.forget(sb, &key);
                let made = engine
                    .create(
                        sb,
                        NewStack {
                            id: key,
                            name: name.to_string(),
                            scope: ctx.scope.clone(),
                            source: submitted.source,
                            extra: submitted.extra,
                            settings: json!({}),
                            principal: ctx.principal.clone(),
                            depth: input
                                .headers
                                .iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case(mcle_sdk::DEPTH_HEADER))
                                .and_then(|(_, v)| v.parse().ok())
                                .unwrap_or(0),
                        },
                        OnFailure::Keep,
                    )
                    .map_err(refuse)?;
                let status = if existing.is_some() { 200 } else { 201 };
                OpOutput::json_status(status, view(&made))
            }
            DEPLOYMENTS_VALIDATE => {
                let submitted = self.submission(ctx, input, name, &id)?;
                let resources: Vec<Value> = submitted
                    .bound
                    .declared()
                    .iter()
                    .filter(|d| d.type_name != CLEANUP)
                    .map(|d| json!({"id": d.logical_id}))
                    .collect();
                OpOutput::json(json!({
                    "id": id,
                    "name": name,
                    "type": STACK_TYPE,
                    "properties": {
                        "provisioningState": "Succeeded",
                        "mode": submitted.extra["mode"],
                        "parameters": submitted.extra["parameters"],
                        "validatedResources": resources,
                    },
                }))
            }
            DEPLOYMENTS_WHAT_IF => {
                let submitted = self.submission(ctx, input, name, &id)?;
                OpOutput::json(self.what_if(ctx, &submitted))
            }
            DEPLOYMENTS_GET => OpOutput::json(view(&found()?)),
            DEPLOYMENTS_CHECK_EXISTENCE => {
                OpOutput::empty(if existing.is_some() { 204 } else { 404 })
            }
            DEPLOYMENTS_DELETE => {
                if existing.as_ref().is_some_and(|s| s.status.in_progress()) {
                    return Err(active(name));
                }
                engine.forget(sb, &key);
                OpOutput::empty(204)
            }
            DEPLOYMENTS_CANCEL => {
                let s = found()?;
                if !s.status.in_progress() {
                    return Err(CloudError::conflict(format!(
                        "The deployment '{name}' is not running and cannot be cancelled."
                    ))
                    .with_code("DeploymentCannotBeCancelled"));
                }
                engine.set_settings(sb, &key, json!({"cancelled": true}));
                engine.abort(sb, &key).map_err(refuse)?;
                OpOutput::empty(204)
            }
            DEPLOYMENTS_EXPORT_TEMPLATE => {
                OpOutput::json(json!({"template": found()?.source["template"]}))
            }
            DEPLOYMENT_OPERATIONS_LIST => OpOutput::json(json!({"value": operations(&found()?)})),
            DEPLOYMENT_OPERATIONS_GET => {
                let wanted = param(input, "operationId")?;
                let one = operations(&found()?)
                    .into_iter()
                    .find(|o| o["operationId"] == wanted)
                    .ok_or_else(|| {
                        CloudError::not_found(format!("Operation '{wanted}' could not be found."))
                            .with_code("DeploymentOperationNotFound")
                    })?;
                OpOutput::json(one)
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
